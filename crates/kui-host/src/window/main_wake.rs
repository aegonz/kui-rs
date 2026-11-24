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
//! **Order.** The signal arms the latch ([`WakeLatch`]) after the store it
//! announces; the callback clears it before it reads, so a store made
//! after the read signals again, and one made before is seen.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::Arc;

use crate::app::ime_slot::{ImeWake, WakeLatch};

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
    /// The callout the source's `info` points at: made by `Box::leak`, read
    /// through this pointer alone, and freed after the source is
    /// invalidated.
    callout: NonNull<Callout>,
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
        let mut callout = NonNull::from(Box::leak(Box::new(Callout {
            wake: Arc::new(MainWake {
                latch: WakeLatch::default(),
                source: std::ptr::null_mut(),
                run_loop,
            }),
            run: Box::new(run),
        })));
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: callout.as_ptr().cast(),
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
        // `info` points at the leaked callout, which outlives the source's
        // place on the run loop (`Drop` invalidates it first).
        let source = unsafe { CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut context) };
        assert!(!source.is_null(), "CFRunLoopSourceCreate failed");
        // SAFETY: the callout was just made and nothing reads it yet: the
        // source is on no run loop, so `perform` cannot run.
        let wake = &mut unsafe { callout.as_mut() }.wake;
        Arc::get_mut(wake)
            .expect("the wake is not shared yet")
            .source = source;
        // SAFETY: a valid run loop and source, and a valid mode.
        unsafe { CFRunLoopAddSource(run_loop, source, kCFRunLoopCommonModes) };
        Self { callout }
    }

    /// The signalling side, for another thread.
    pub fn wake(&self) -> Arc<MainWake> {
        // SAFETY: the callout lives until this drops, and is only read.
        Arc::clone(&unsafe { self.callout.as_ref() }.wake)
    }
}

impl Drop for MainWakeSource {
    fn drop(&mut self) {
        // SAFETY: invalidating the retained source takes it off every run
        // loop, so `perform` never runs again; then the callout, leaked
        // from its box in `new`, is freed once.
        unsafe {
            CFRunLoopSourceInvalidate(self.callout.as_ref().wake.source);
            drop(Box::from_raw(self.callout.as_ptr()));
        }
    }
}

unsafe extern "C" fn perform(info: *mut c_void) {
    // SAFETY: `info` is the callout `MainWakeSource::new` installed, alive
    // while the source is on the run loop, and only read.
    let callout = unsafe { &*info.cast::<Callout>() };
    let run = std::panic::AssertUnwindSafe(|| (callout.run)());
    // A panic must not unwind into CoreFoundation.
    if callout
        .wake
        .latch
        .woken(|| std::panic::catch_unwind(run))
        .is_err()
    {
        std::process::abort();
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CFRunLoopContainsSource, CFRunLoopGetMain, ImeWake, MainWakeSource, kCFRunLoopCommonModes,
    };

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
