//! A wake for the main thread (macOS).
//!
//! An atomic latch ([`WakeLatch`]) and a `CFRunLoopSource` on the run loop
//! of the thread that makes it, in its common modes: the main thread's, for
//! the text view. Any thread signals it ([`ImeWake::wake`]); that run loop
//! then runs the source's callback once, however many signals came before
//! it ran, in every common mode (a live resize and a menu's tracking
//! included).
//!
//! The UI thread signals the text view's wake after it stores a snapshot
//! the view must act on, and after it writes a cursor or background change
//! into the window's host-call cell (the view's callback makes the owed
//! calls, then takes the snapshot). It replaces winit's `EventLoopProxy`
//! for both, whose `mpsc` send allocates a block every few dozen messages:
//! a signal allocates nothing, and one that finds the latch set costs one
//! atomic swap.
//!
//! **Order.** The signal arms the latch after the store it announces; the
//! callback clears it before it reads, so a store made after the read
//! signals again, and one made before is seen.
//!
//! **Threads.** The callback runs on the thread that made the source, and
//! [`MainWakeSource`], which owns the callback, is neither `Send` nor
//! `Sync`: the callback, which need not be `Send`, stays on that thread,
//! and the source leaves the run loop on it. Only [`MainWake`] crosses.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;

use objc2_core_foundation_03::{
    CFRetained, CFRunLoop, CFRunLoopSource, CFRunLoopSourceContext, kCFRunLoopCommonModes,
};

use crate::app::ime_slot::{ImeWake, WakeLatch};

/// The signalling side: shared with any thread.
pub struct MainWake {
    latch: Arc<WakeLatch>,
    source: CFRetained<CFRunLoopSource>,
    /// The run loop the source is on, retained.
    run_loop: CFRetained<CFRunLoop>,
}

// SAFETY: CFRunLoopSourceSignal and CFRunLoopWakeUp may be called from any
// thread, and CoreFoundation's retain counts are atomic; the latch is
// atomic.
#[allow(
    clippy::non_send_fields_in_send_ty,
    reason = "the binding marks neither CF type Send; the two calls made through them are thread-safe"
)]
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
            self.source.signal();
            self.run_loop.wake_up();
        }
    }
}

/// What the source's callback reaches through its `info`.
struct Callout {
    latch: Arc<WakeLatch>,
    run: Box<dyn Fn()>,
}

/// The making thread's side: owns the callback. Dropping it takes the
/// source off the run loop; a signal after that does nothing.
pub struct MainWakeSource {
    /// The callout the source's `info` points at, held for that pointer
    /// and never read here. The callback holds a count of its own while it
    /// runs, so the callback may drop this.
    _callout: Rc<Callout>,
    wake: Arc<MainWake>,
}

impl std::fmt::Debug for MainWakeSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainWakeSource").finish_non_exhaustive()
    }
}

impl MainWakeSource {
    /// A source on this thread's run loop, in its common modes, that runs
    /// `run` on this thread once per batch of signals. The text view makes
    /// it on the main thread.
    pub fn new(run: impl Fn() + 'static) -> Self {
        let run_loop = CFRunLoop::current().expect("every thread has a run loop");
        let latch = Arc::new(WakeLatch::default());
        let callout = Rc::new(Callout {
            latch: Arc::clone(&latch),
            run: Box::new(run),
        });
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: Rc::as_ptr(&callout).cast_mut().cast(),
            retain: None,
            release: None,
            copyDescription: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(perform),
        };
        // SAFETY: `context` is valid for the call (CoreFoundation copies
        // it), with the default allocator; `info` stays valid while the
        // source is on a run loop, since `Drop` invalidates the source
        // before it gives up its count of the callout.
        let source = unsafe { CFRunLoopSource::new(None, 0, &raw mut context) }
            .expect("CFRunLoopSourceCreate failed");
        // SAFETY: CoreFoundation's constant, set before any code runs.
        run_loop.add_source(Some(&source), unsafe { kCFRunLoopCommonModes });
        Self {
            _callout: callout,
            wake: Arc::new(MainWake {
                latch,
                source,
                run_loop,
            }),
        }
    }

    /// The signalling side, for another thread.
    pub fn wake(&self) -> Arc<MainWake> {
        Arc::clone(&self.wake)
    }
}

impl Drop for MainWakeSource {
    /// Take the source off the run loop; the callout goes with the last
    /// count, after a callback still running on this thread returns.
    fn drop(&mut self) {
        self.wake.source.invalidate();
    }
}

unsafe extern "C-unwind" fn perform(info: *mut c_void) {
    let info = info.cast_const().cast::<Callout>();
    // SAFETY: `info` is the callout `MainWakeSource::new` installed, from
    // `Rc::as_ptr`, alive while the source is on the run loop, which runs
    // this on the thread that owns the `Rc`. The count taken here keeps it
    // alive if the callback drops its source.
    let callout = unsafe {
        Rc::increment_strong_count(info);
        Rc::from_raw(info)
    };
    // A panic must not unwind into CoreFoundation: the callback, and the
    // callout's last drop when the callback dropped its source, run inside
    // the barrier.
    let run = AssertUnwindSafe(move || {
        callout.latch.woken(|| (callout.run)());
        drop(callout);
    });
    if catch_unwind(run).is_err() {
        std::process::abort();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use objc2_core_foundation_03::{CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode};

    use super::{ImeWake, MainWakeSource};

    /// Run this thread's run loop once, handling what is signalled.
    fn turn() {
        // SAFETY: CoreFoundation's constant, set before any code runs.
        CFRunLoop::run_in_mode(unsafe { kCFRunLoopDefaultMode }, 0.0, true);
    }

    /// The source sits on this thread's run loop in its common modes, and
    /// dropping its owner takes it off.
    #[test]
    fn the_source_sits_on_the_run_loop_until_dropped() {
        let source = MainWakeSource::new(|| {});
        let wake = source.wake();
        let run_loop = CFRunLoop::current().expect("a run loop");
        // SAFETY: CoreFoundation's constant, set before any code runs.
        let held =
            || run_loop.contains_source(Some(&wake.source), unsafe { kCFRunLoopCommonModes });
        assert!(held());
        drop(source);
        assert!(!held(), "invalidated");
        wake.wake();
    }

    /// Signals before the run loop turns run the callback once, on the
    /// making thread, whichever thread signals; a signal after the source
    /// is dropped runs nothing.
    #[test]
    fn signals_run_the_callback_once_per_turn() {
        let runs = Rc::new(Cell::new(0));
        let count = Rc::clone(&runs);
        let source = MainWakeSource::new(move || count.set(count.get() + 1));
        let wake = source.wake();
        wake.wake();
        wake.wake();
        turn();
        assert_eq!(runs.get(), 1, "coalesced");
        turn();
        assert_eq!(runs.get(), 1, "nothing signalled");
        let other = source.wake();
        std::thread::spawn(move || other.wake())
            .join()
            .expect("signalled");
        turn();
        assert_eq!(runs.get(), 2, "from another thread");
        drop(source);
        wake.wake();
        turn();
        assert_eq!(runs.get(), 2, "dropped");
    }

    /// The callback may drop its own source: the callout, and what the
    /// callback holds, outlive the call.
    #[test]
    fn the_callback_may_drop_its_source() {
        /// Sets its flag when dropped.
        struct Guard(Rc<Cell<bool>>);
        impl Drop for Guard {
            fn drop(&mut self) {
                self.0.set(true);
            }
        }
        let gone = Rc::new(Cell::new(false));
        let slot: Rc<RefCell<Option<MainWakeSource>>> = Rc::default();
        let (guard, held, seen) = (Guard(Rc::clone(&gone)), Rc::clone(&slot), Rc::clone(&gone));
        let source = MainWakeSource::new(move || {
            drop(held.borrow_mut().take());
            assert!(!seen.get(), "the callout was freed while it ran");
            let _ = &guard;
        });
        let wake = source.wake();
        *slot.borrow_mut() = Some(source);
        wake.wake();
        turn();
        assert!(slot.borrow().is_none(), "dropped by the callback");
        assert!(gone.get(), "and freed after it");
    }

    /// What a wake costs the thread that signals it, against winit's
    /// proxy, which it replaces: a channel send, then the same signal and
    /// run-loop wake. Run by hand (`--ignored --nocapture`); it prints the
    /// nanoseconds per wake and checks the latch is not the dearer.
    /// Each latch wake is cleared again, as the main thread's turn does.
    #[test]
    #[ignore = "a timing, run by hand"]
    fn a_wake_costs_no_more_than_the_proxys_send() {
        use std::time::Instant;
        const N: u32 = 20_000;
        let source = MainWakeSource::new(|| {});
        let wake = source.wake();
        let (tx, rx) = std::sync::mpsc::channel::<u8>();
        let mut best = (f64::MAX, f64::MAX);
        for _ in 0..5 {
            let start = Instant::now();
            for _ in 0..N {
                wake.wake();
                wake.latch.woken(|| ());
            }
            let latch = start.elapsed().as_nanos() as f64 / f64::from(N);
            let start = Instant::now();
            for _ in 0..N {
                tx.send(0).unwrap();
                wake.source.signal();
                wake.run_loop.wake_up();
            }
            let proxy = start.elapsed().as_nanos() as f64 / f64::from(N);
            while rx.try_recv().is_ok() {}
            best = (best.0.min(latch), best.1.min(proxy));
        }
        println!("ns per wake: latch {:.1}, proxy {:.1}", best.0, best.1);
        assert!(best.0 <= best.1 * 1.1, "latch {best:?}");
    }
}
