//! Run loops that deliver display-link ticks (macOS).
//!
//! `NSView.displayLink` fires on the run loop it is added to.
//! [`LinkRunLoop::global`] is a dedicated `kui-link-rl` thread running a
//! CFRunLoop at user-interactive QoS (ADR-047 rule 6).
//! [`LinkRunLoop::main`] is the main run loop, the delivery the spike falls
//! back to (the display-link spike notes). Both run jobs posted
//! with [`LinkRunLoop::perform`] on their own thread, in posting order. A
//! job that panics aborts the process: `run_jobs` is an `extern "C"`
//! callout, which cannot unwind, and every window depends on these loops
//! (the same policy as the `kui-link` thread, see the `link_thread` module
//! doc).
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::sync::{Mutex, OnceLock, PoisonError, mpsc};

type Job = Box<dyn FnOnce() + Send>;
type JobQueue = Mutex<Vec<Job>>;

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
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopGetMain() -> *mut c_void;
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut CFRunLoopSourceContext,
    ) -> *mut c_void;
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const c_void);
    #[cfg(test)]
    fn CFRunLoopContainsSource(
        run_loop: *mut c_void,
        source: *mut c_void,
        mode: *const c_void,
    ) -> u8;
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    fn CFRunLoopRun();
}

#[derive(Clone, Copy)]
struct CfRef(*mut c_void);

// SAFETY: CFRunLoopRef and CFRunLoopSourceRef are thread-safe CF objects.
// This module passes them only to CFRunLoopAddSource, CFRunLoopSourceSignal
// and CFRunLoopWakeUp, which may be called from any thread.
unsafe impl Send for CfRef {}
// SAFETY: as above.
unsafe impl Sync for CfRef {}

/// A CF run loop that runs posted jobs in order.
pub struct LinkRunLoop {
    run_loop: CfRef,
    source: CfRef,
    jobs: &'static JobQueue,
}

impl std::fmt::Debug for LinkRunLoop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkRunLoop").finish_non_exhaustive()
    }
}

impl LinkRunLoop {
    /// The process-wide `kui-link-rl` run loop, spawned on first use.
    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<LinkRunLoop> = OnceLock::new();
        GLOBAL.get_or_init(Self::spawn_thread)
    }

    /// The main thread's run loop, which winit runs.
    pub fn main() -> &'static Self {
        static MAIN: OnceLock<LinkRunLoop> = OnceLock::new();
        // SAFETY: CFRunLoopGetMain has no preconditions; the main run loop
        // lives for the process.
        MAIN.get_or_init(|| Self::attach(CfRef(unsafe { CFRunLoopGetMain() })))
    }

    /// Run `job` on this run loop's thread, after every earlier job.
    ///
    /// A `job` that panics aborts the process: it runs inside an
    /// `extern "C"` run-loop callout, which cannot unwind.
    pub fn perform(&self, job: impl FnOnce() + Send + 'static) {
        self.jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Box::new(job));
        // SAFETY: the source's +1 is kept for the process (`attach`), and
        // the run loop is the main run loop or belongs to the `kui-link-rl`
        // thread, which never exits (`spawn_thread`); both calls are
        // thread-safe.
        unsafe {
            CFRunLoopSourceSignal(self.source.0);
            CFRunLoopWakeUp(self.run_loop.0);
        }
    }

    fn spawn_thread() -> Self {
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("kui-link-rl".to_owned())
            .spawn(move || {
                // ADR-047 rule 6; a failure keeps the default QoS, which the
                // QoS test catches.
                let _ = crate::qos::set_current_thread_user_interactive();
                // SAFETY: returns this thread's run loop.
                let run_loop = CfRef(unsafe { CFRunLoopGetCurrent() });
                let _ = ready_tx.send(Self::attach(run_loop));
                loop {
                    // SAFETY: runs this thread's run loop; the job source
                    // keeps it from returning early.
                    unsafe { CFRunLoopRun() };
                }
            })
            .expect("spawn the kui-link-rl thread");
        ready_rx.recv().expect("kui-link-rl reports its run loop")
    }

    fn attach(run_loop: CfRef) -> Self {
        let jobs: &'static JobQueue = Box::leak(Box::new(Mutex::new(Vec::new())));
        let mut context = CFRunLoopSourceContext {
            version: 0,
            info: std::ptr::from_ref(jobs).cast_mut().cast(),
            retain: None,
            release: None,
            copy_description: None,
            equal: None,
            hash: None,
            schedule: None,
            cancel: None,
            perform: Some(run_jobs),
        };
        // SAFETY: `context` is valid for the call (CF copies it), and `info`
        // points at a queue leaked for the process.
        let source = unsafe { CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut context) };
        assert!(!source.is_null(), "CFRunLoopSourceCreate failed");
        // SAFETY: a valid run loop and source; the common-modes constant is
        // a valid mode. The source's +1 is kept for the process.
        unsafe { CFRunLoopAddSource(run_loop.0, source, kCFRunLoopCommonModes) };
        Self {
            run_loop,
            source: CfRef(source),
            jobs,
        }
    }
}

unsafe extern "C" fn run_jobs(info: *mut c_void) {
    // SAFETY: `info` is the leaked `JobQueue` that `attach` installed.
    let jobs = unsafe { &*info.cast::<JobQueue>() };
    let batch = std::mem::take(&mut *jobs.lock().unwrap_or_else(PoisonError::into_inner));
    for job in batch {
        objc2_06::rc::autoreleasepool(|_| job());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use super::{CFRunLoopContainsSource, CFRunLoopGetMain, LinkRunLoop, kCFRunLoopCommonModes};

    /// It posts no job: nothing runs the main run loop in a test binary.
    #[test]
    fn the_main_run_loop_holds_the_job_source_in_the_common_modes() {
        let main = LinkRunLoop::main();
        // SAFETY: CFRunLoopGetMain has no preconditions.
        assert_eq!(main.run_loop.0, unsafe { CFRunLoopGetMain() });
        // SAFETY: a live run loop and source (both kept for the process),
        // and the common-modes constant is a valid mode.
        let held = unsafe {
            CFRunLoopContainsSource(main.run_loop.0, main.source.0, kCFRunLoopCommonModes)
        };
        assert_ne!(held, 0, "the job source is on the main run loop");
    }

    #[test]
    fn jobs_run_in_posting_order_on_the_link_thread() {
        let (tx, rx) = mpsc::channel();
        for n in 0..100_u32 {
            let tx = tx.clone();
            LinkRunLoop::global().perform(move || {
                let name = std::thread::current().name().map(str::to_owned);
                let _ = tx.send((n, name));
            });
        }
        for expected in 0..100_u32 {
            let (n, name) = rx
                .recv_timeout(Duration::from_mins(2))
                .expect("the job ran: only a failing run waits the 2 min out");
            assert_eq!(n, expected);
            assert_eq!(name.as_deref(), Some("kui-link-rl"));
        }
    }

    #[test]
    fn the_link_thread_runs_at_user_interactive_qos() {
        let (tx, rx) = mpsc::channel();
        LinkRunLoop::global().perform(move || {
            let _ = tx.send(crate::qos::current_thread_is_user_interactive());
        });
        assert!(
            rx.recv_timeout(Duration::from_mins(2))
                .expect("the job ran")
        );
    }
}
