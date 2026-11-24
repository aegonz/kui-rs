//! A wake for the main thread (macOS).
//!
//! An atomic latch and a `CFRunLoopSource` on the main run loop. Any
//! thread signals it ([`ImeWake::wake`]); the main run loop then runs the
//! source's callback once, however many signals came before it ran, in
//! every common run-loop mode (a live resize and a menu's tracking
//! included).
//!
//! The UI thread signals the text view's wake after it stores a snapshot
//! the view must act on. It replaces winit's `EventLoopProxy`
//! for this, whose `mpsc` send allocates a block every few dozen messages:
//! a signal allocates nothing, and one that finds the latch set costs one
//! atomic swap.
//!
//! **Order.** The signal sets the latch (`AcqRel`) after the store it
//! announces; the callback clears it (`AcqRel`) before it reads, so a
//! store made after the read signals again, and one made before is seen.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::app::ime_slot::ImeWake;

#[repr(C)]
struct CFRunLoopSourceContext {
    version: isize,
    info: *mut c_void,
    retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    release: Option<unsafe extern "C" fn(*const c_void)>,
    copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    equal: Option<unsafe extern "C" fn(*const c_void, *const c_void) -> u8>,
    hash: Option<unsafe extern "C" fn(*const c_void) -> usize>,
    schedule: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    cancel: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void)>,
    perform: Option<unsafe extern "C" fn(*mut c_void)>,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    #[allow(non_upper_case_globals)]
    static kCFRunLoopCommonModes: *const c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut CFRunLoopSourceContext,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    fn CFRunLoopSourceInvalidate(source: *mut c_void);
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    fn CFRelease(object: *const c_void);
    #[cfg(test)]
    fn CFRunLoopContainsSource(
        run_loop: *mut c_void,
        source: *mut c_void,
        mode: *const c_void,
    ) -> u8;
}

/// The latch: set by a signal, cleared by the callback; a signal that
/// finds it set has nothing to do.
#[derive(Debug, Default)]
pub struct WakeLatch(AtomicBool);

impl WakeLatch {
    /// Set it; whether it was clear, so the caller signals the source.
    pub fn arm(&self) -> bool {
        !self.0.swap(true, Ordering::AcqRel)
    }

    /// Clear it, before the callback reads what the signals announced.
    pub fn clear(&self) {
        self.0.swap(false, Ordering::AcqRel);
    }
}

/// The signalling side: shared with any thread.
pub struct MainWake {
    latch: WakeLatch,
    /// The source, retained until this drops.
    source: *mut c_void,
    /// The main run loop, which lives for the process.
    run_loop: *mut c_void,
}

// SAFETY: CFRunLoopSourceSignal and CFRunLoopWakeUp may be called from any
// thread, and the source stays retained until this drops; the latch is
// atomic.
unsafe impl Send for MainWake {}
// SAFETY: as above.
unsafe impl Sync for MainWake {}

impl std::fmt::Debug for MainWake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainWake")
            .field("latch", &self.latch)
            .finish_non_exhaustive()
    }
}

impl ImeWake for MainWake {
    /// Signal the source, unless a signal is already pending.
    fn wake(&self) {
        if self.latch.arm() {
            // SAFETY: a retained source on the main run loop, which lives
            // for the process; both calls are thread-safe.
            unsafe {
                CFRunLoopSourceSignal(self.source);
                CFRunLoopWakeUp(self.run_loop);
            }
        }
    }
}

impl Drop for MainWake {
    fn drop(&mut self) {
        // SAFETY: the +1 from CFRunLoopSourceCreate, released once.
        unsafe { CFRelease(self.source.cast_const()) };
    }
}

/// What the source's callback reaches through its `info`.
struct Callout {
    wake: Arc<MainWake>,
    run: Box<dyn Fn()>,
}

/// The main thread's side: owns the callback. Dropping it takes the source
/// off the run loop; a signal after that does nothing.
pub struct MainWakeSource {
    callout: Box<Callout>,
}

impl std::fmt::Debug for MainWakeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainWakeSource").finish_non_exhaustive()
    }
}

impl MainWakeSource {
    /// A source on the main run loop, in its common modes, that runs `run`
    /// once per batch of signals. Make it on the main thread.
    pub fn new(run: impl Fn() + 'static) -> Self {
        // SAFETY: CFRunLoopGetMain has no preconditions; the main run loop
        // lives for the process.
        let run_loop = unsafe { CFRunLoopGetMain() };
        let mut callout = Box::new(Callout {
            wake: Arc::new(MainWake {
                latch: WakeLatch::default(),
                source: std::ptr::null_mut(),
                run_loop,
            }),
            run: Box::new(run),
        });
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::from_mut::<Callout>(&mut callout).cast(),
            retain: None,
            release: None,
            copy_description: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(perform),
        };
        // SAFETY: `context` is valid for the call (CF copies it), and
        // `info` points at the boxed callout, which outlives the source's
        // place on the run loop (`Drop` invalidates it first).
        let source = unsafe { CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut context) };
        assert!(!source.is_null(), "CFRunLoopSourceCreate failed");
        // SAFETY: a valid run loop and source, and a valid mode.
        unsafe { CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes) };
        Arc::get_mut(&mut callout.wake)
            .expect("the wake is not shared yet")
            .source = source;
        Self { callout }
    }

    /// The signalling side, for another thread.
    pub fn wake(&self) -> Arc<MainWake> {
        Arc::clone(&self.callout.wake)
    }
}

impl Drop for MainWakeSource {
    fn drop(&mut self) {
        // SAFETY: a retained source; invalidating it takes it off every
        // run loop, so `perform` never runs with the callout freed.
        unsafe { CFRunLoopSourceInvalidate(self.callout.wake.source) };
    }
}

unsafe extern "C" fn perform(info: *mut c_void) {
    // SAFETY: `info` is the boxed callout `MainWakeSource::new` installed,
    // alive while the source is on the run loop.
    let callout = unsafe { &*info.cast::<Callout>() };
    callout.wake.latch.clear();
    // A panic must not unwind into CoreFoundation.
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (callout.run)())).is_err() {
        std::process::abort();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CFRunLoopContainsSource, CFRunLoopGetMain, ImeWake, MainWakeSource, WakeLatch,
        kCFRunLoopCommonModes,
    };

    /// Signals before the callback runs coalesce: only the first signals
    /// the source, and the callback's clear lets the next one through.
    #[test]
    fn the_latch_coalesces_signals_until_the_callback_clears_it() {
        let latch = WakeLatch::default();
        assert!(latch.arm(), "the first signals");
        assert!(!latch.arm(), "a second waits on the first");
        latch.clear();
        assert!(latch.arm(), "after the callback, one signals again");
    }

    /// The source sits on the main run loop in its common modes, and
    /// dropping its owner takes it off. Nothing runs the main run loop in a
    /// test binary, so the callback never runs here.
    #[test]
    fn the_source_sits_on_the_main_run_loop_until_dropped() {
        let source = MainWakeSource::new(|| {});
        let wake = source.wake();
        wake.wake();
        let held = || {
            // SAFETY: the main run loop and a source the wake retains, and
            // a valid mode.
            unsafe {
                CFRunLoopContainsSource(CFRunLoopGetMain(), wake.source, kCFRunLoopCommonModes)
            }
        };
        assert_ne!(held(), 0);
        drop(source);
        assert_eq!(held(), 0, "invalidated");
        wake.wake();
    }
}
