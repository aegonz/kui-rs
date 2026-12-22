//! A one-shot timer on the wall clock (macOS), for what happens at a time
//! of day rather than after a while.
//!
//! It is a libdispatch timer source whose start comes from
//! `dispatch_walltime`, so libdispatch keeps it on `gettimeofday`'s clock
//! and not on the up time a parked thread or a timed wait counts, which
//! stops while the machine sleeps: a deadline the machine slept through, or
//! that a clock set forward passed, goes off once the machine runs. It
//! costs no wake before that. A clock set back moves the deadline later
//! with it; who set the deadline sets it again.
//!
//! **Not tested on hardware:** a real sleep across a deadline, and a real
//! change of the clock. The manual says that such a timer is based on
//! `gettimeofday(3)` (`dispatch_source_create(3)`, "Timer"); that it counts
//! through a sleep and is armed again when the clock is set is what
//! libdispatch's published source does (`event_kevent.c`). The tests here
//! read deadlines ahead of the clock and behind it, and the locale route's
//! use a fake clock.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{SystemTime, UNIX_EPOCH};

/// A libdispatch object, by its address alone.
#[repr(C)]
struct Opaque([u8; 0]);

/// macOS's `struct timespec` on a 64-bit machine.
#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

/// `QOS_CLASS_UTILITY`, the global queue's class: the event only wakes
/// another thread.
const QOS_CLASS_UTILITY: isize = 0x11;
/// `DISPATCH_TIME_FOREVER`: a start that never comes, an interval that
/// never repeats.
const FOREVER: u64 = u64::MAX;
/// How late the system may let it go off to join another wake, in
/// nanoseconds: a wish, not a limit, as an app with no window in sight may
/// be served later still. A window that shows again reads today anew.
const LEEWAY_NS: u64 = 10_000_000;

// SAFETY: libSystem's own declarations (libdispatch's), which every process
// links: the source type is a static whose address alone is used; the
// functions take and return the pointer-sized and 64-bit values declared
// here.
unsafe extern "C" {
    static _dispatch_source_type_timer: Opaque;
    fn dispatch_get_global_queue(identifier: isize, flags: usize) -> *mut Opaque;
    fn dispatch_source_create(
        kind: *const Opaque,
        handle: usize,
        mask: usize,
        queue: *mut Opaque,
    ) -> *mut Opaque;
    fn dispatch_set_context(object: *mut Opaque, context: *mut c_void);
    fn dispatch_source_set_event_handler_f(
        source: *mut Opaque,
        handler: Option<unsafe extern "C" fn(*mut c_void)>,
    );
    fn dispatch_source_set_cancel_handler_f(
        source: *mut Opaque,
        handler: Option<unsafe extern "C" fn(*mut c_void)>,
    );
    fn dispatch_source_set_timer(source: *mut Opaque, start: u64, interval: u64, leeway: u64);
    fn dispatch_walltime(base: *const Timespec, offset: i64) -> u64;
    fn dispatch_resume(object: *mut Opaque);
    fn dispatch_source_cancel(source: *mut Opaque);
    fn dispatch_release(object: *mut Opaque);
}

/// What the source calls, freed by its cancel handler.
type OnFire = Box<dyn Fn() + Send + Sync>;

/// A one-shot wall-clock timer (module doc). Dropping it stops it.
pub(super) struct WallTimer {
    source: *mut Opaque,
}

// SAFETY: a libdispatch source may be used and released from any thread,
// and what it calls is `Send + Sync`.
unsafe impl Send for WallTimer {}

impl WallTimer {
    /// A timer that calls `on_fire`, on a thread of libdispatch's, each time
    /// a deadline [`Self::set`] gave it passes. It has none yet. `None` if
    /// libdispatch makes no source.
    pub(super) fn new(on_fire: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        // SAFETY: a global queue of a valid class, and a timer source on it.
        let source = unsafe {
            let queue = dispatch_get_global_queue(QOS_CLASS_UTILITY, 0);
            dispatch_source_create(&raw const _dispatch_source_type_timer, 0, 0, queue)
        };
        if source.is_null() {
            return None;
        }
        let on_fire: OnFire = Box::new(on_fire);
        let context = Box::into_raw(Box::new(on_fire));
        // SAFETY: `source` is a new, suspended source; the context lives
        // until its cancel handler frees it, which libdispatch runs after
        // the source's last event handler has returned.
        unsafe {
            dispatch_set_context(source, context.cast());
            dispatch_source_set_event_handler_f(source, Some(fired));
            dispatch_source_set_cancel_handler_f(source, Some(cancelled));
            dispatch_source_set_timer(source, FOREVER, FOREVER, 0);
            dispatch_resume(source);
        }
        Some(Self { source })
    }

    /// Go off once, when the wall clock reads `at` or later, in place of
    /// any deadline before it. One already past goes off now.
    pub(super) fn set(&self, at: SystemTime) {
        let since = at.duration_since(UNIX_EPOCH).unwrap_or_default();
        let base = Timespec {
            tv_sec: i64::try_from(since.as_secs()).unwrap_or(i64::MAX),
            tv_nsec: i64::from(since.subsec_nanos()),
        };
        // SAFETY: a live source, and a `timespec` `dispatch_walltime` only
        // reads.
        unsafe {
            let start = dispatch_walltime(&raw const base, 0);
            dispatch_source_set_timer(self.source, start, FOREVER, LEEWAY_NS);
        }
    }
}

impl Drop for WallTimer {
    fn drop(&mut self) {
        // SAFETY: the source `new` made, which nothing else releases: no
        // event handler starts after the cancel, and its cancel handler
        // frees its context.
        unsafe {
            dispatch_source_cancel(self.source);
            dispatch_release(self.source);
        }
    }
}

/// The source's event. A panic may not unwind into libdispatch.
unsafe extern "C" fn fired(context: *mut c_void) {
    // SAFETY: the context `new` set, alive until the cancel handler.
    let on_fire = unsafe { &*context.cast::<OnFire>() };
    if let Err(payload) = catch_unwind(AssertUnwindSafe(on_fire)) {
        std::mem::forget(payload);
        std::process::abort();
    }
}

/// The source's cancel: free its context.
unsafe extern "C" fn cancelled(context: *mut c_void) {
    // SAFETY: the context `new` boxed; no event handler runs after the
    // cancel handler.
    drop(unsafe { Box::from_raw(context.cast::<OnFire>()) });
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError, channel};
    use std::time::Duration;

    use kui_frame::counted;

    use super::*;

    /// What comes within two minutes of counted time, well past any event
    /// below: a stop of the test run uses none of it up.
    fn wait(got: &Receiver<SystemTime>) -> Result<SystemTime, TryRecvError> {
        let mut read = Err(TryRecvError::Empty);
        counted::until(Duration::from_mins(2), || {
            read = got.try_recv();
            read != Err(TryRecvError::Empty)
        });
        read
    }

    fn timer() -> (WallTimer, Receiver<SystemTime>) {
        let (sent, got) = channel();
        let timer = WallTimer::new(move || {
            let _ = sent.send(SystemTime::now());
        });
        (timer.expect("a timer source"), got)
    }

    /// It goes off once, at its deadline by the wall clock and not before.
    #[test]
    fn it_goes_off_once_at_its_deadline() {
        let (timer, got) = timer();
        let at = SystemTime::now() + Duration::from_millis(200);
        timer.set(at);
        let when = wait(&got).expect("it went off");
        assert!(when >= at, "{:?} early", at.duration_since(when));
        assert_eq!(
            got.recv_timeout(Duration::from_millis(300)),
            Err(RecvTimeoutError::Timeout),
            "it went off again"
        );
    }

    /// A deadline the clock is already past, as after a sleep through it,
    /// goes off now, and a new deadline replaces one not reached.
    #[test]
    fn a_past_deadline_goes_off_now_and_replaces_a_later_one() {
        let (timer, got) = timer();
        timer.set(SystemTime::now() + Duration::from_hours(9));
        timer.set(SystemTime::now() - Duration::from_hours(9));
        assert!(wait(&got).is_ok());
        timer.set(SystemTime::now() - Duration::from_secs(1));
        assert!(wait(&got).is_ok(), "set again after it went off");
    }

    /// Dropping it frees what it calls, so nothing calls it any more.
    #[test]
    fn dropping_it_frees_what_it_calls() {
        let (timer, got) = timer();
        timer.set(SystemTime::now() + Duration::from_hours(9));
        drop(timer);
        assert_eq!(
            wait(&got),
            Err(TryRecvError::Disconnected),
            "its closure is dropped by the source's cancel"
        );
    }
}
