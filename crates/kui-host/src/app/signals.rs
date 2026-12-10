//! Ctrl-C and `kill` take the app's quit route (host-seam note §3.3,
//! decision 14).
//!
//! By default `SIGINT` (Ctrl-C in a terminal, the commonest end of a
//! `cargo run`) and `SIGTERM` (`kill`) end the process where it is, so an
//! app's exit hook never runs. [`SignalQuit`] watches each one still at its
//! default action with a dispatch signal source on a global queue, and
//! catches it with a handler that does nothing, so it no longer ends the
//! process: the first signal calls the callback on a dispatch thread,
//! which starts the normal quit. A second signal (of either kind, or two
//! that arrive before the first is handled, or a first `SIGINT` once the
//! exit is under way: [`SignalQuit::arm`]) restores the default action and
//! raises it again, so an exit that hangs still dies at once, even with
//! the main thread blocked. A first `SIGTERM` during the exit is absorbed:
//! it is a polite request, and a supervisor that sends it waits a grace
//! period before it kills.
//!
//! - **Caught, not ignored.** A child process the app starts resets a
//!   caught signal to its default action as it executes; an ignored one it
//!   would inherit, and Ctrl-C would leave it running.
//! - **Only signals at their default.** A signal the process already
//!   handles (another library's handler) or ignores (`nohup`, a background
//!   job) is left alone and not watched.
//! - **Taken back.** A signal whose handler the app replaced during the
//!   watch (its own handler, `SIG_IGN`, or a library's: `tokio::signal`
//!   and `signal-hook` install one for the rest of the process, chained to
//!   the watch's handler, which does nothing) is the app's from then on:
//!   the watch no longer counts it or calls back, and the app ends the run
//!   itself.
//! - **The drop** puts each action back, whole (handler, mask and flags),
//!   unless something replaced the handler since, then stops the sources.
//! - The sources see the signals sent to the process (Ctrl-C, `kill`); one
//!   sent to a single thread (`raise`, `pthread_kill`) reaches only the
//!   handler, which does nothing.
//!
//! libdispatch and the C library are declared here by hand: libSystem
//! holds them, so no package and no framework is added.
//!
//! **Cost.** Nothing while no signal comes: a dispatch source is a kernel
//! event its queue receives only when it fires. Per signal, one action
//! read and one callback on a dispatch thread. None on the frame path or
//! the main thread.
//!
//! **Interrupted calls.** A caught signal, unlike an ignored one, runs the
//! handler on whichever thread the kernel picks, and a call there that
//! `SA_RESTART` does not restart (`poll`, `select`, `kevent`, `nanosleep`)
//! returns early with `EINTR`. The standard library's waits and tokio
//! retry; it happens at most once per signal, and the app is quitting by
//! then.

/// Routes `SIGINT` and `SIGTERM` to a callback while it lives
/// ([`Self::install`]). Its drop stops watching and puts back the actions
/// the signals had before.
pub struct SignalQuit {
    #[cfg(target_os = "macos")]
    mac: mac::Installed,
}

impl std::fmt::Debug for SignalQuit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalQuit").finish_non_exhaustive()
    }
}

impl SignalQuit {
    /// Catch `SIGINT` and `SIGTERM` (those still at their default action)
    /// and call `on_signal` on a dispatch thread for the first one that
    /// comes; a second restores the signal's default action and raises
    /// it, ending the process. A panic in `on_signal` aborts the process:
    /// it runs inside a dispatch callback. A signal the app takes back
    /// while it lives (a handler of its own, or `SIG_IGN`) is no longer
    /// counted.
    ///
    /// `None` off macOS, while another is installed (a signal's action is
    /// the process's, so one `SignalQuit` holds both at a time), and when
    /// neither signal is at its default action.
    #[cfg(target_os = "macos")]
    pub fn install(on_signal: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        mac::Installed::new(Box::new(on_signal)).map(|mac| Self { mac })
    }

    /// Off macOS signals keep their default actions.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on_signal: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let _ = on_signal;
        None
    }

    /// The exit is under way and a quit can no longer be asked for: from
    /// now on a first `SIGINT` ends the process at once, so one Ctrl-C
    /// ends an exit that hangs. A first `SIGTERM` is absorbed, with no
    /// call back (a supervisor's polite request keeps its grace period); a
    /// second signal of either kind ends the process.
    pub fn arm(&self) {
        #[cfg(target_os = "macos")]
        self.mac.arm();
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_int, c_void};
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    /// An opaque libdispatch object.
    #[repr(C)]
    pub(super) struct Opaque {
        _private: [u8; 0],
    }

    pub(super) const SIGINT: c_int = 2;
    pub(super) const SIGTERM: c_int = 15;
    /// `SIG_DFL`, as a handler.
    pub(super) const SIG_DFL: usize = 0;
    /// `SA_RESTART`: a call the handler interrupts restarts.
    pub(super) const SA_RESTART: c_int = 0x0002;
    /// `SIG_UNBLOCK`, for `pthread_sigmask`.
    pub(super) const SIG_UNBLOCK: c_int = 2;
    /// `QOS_CLASS_USER_INITIATED`, the global queue's class.
    const QOS_CLASS_USER_INITIATED: isize = 0x19;

    /// The C library's `struct sigaction` on macOS: the handler (a
    /// function pointer, or `SIG_DFL`/`SIG_IGN`), the mask (`sigset_t`, 32
    /// bits) and the flags.
    #[repr(C)]
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct SigAction {
        pub(super) handler: usize,
        pub(super) mask: u32,
        pub(super) flags: c_int,
    }

    // SAFETY: libSystem's own declarations (libdispatch's and the C
    // library's), which every process links: the source type is a static
    // whose address alone is used; the functions take and return the
    // pointer-sized values declared here, and `SigAction` is the C
    // library's `struct sigaction`.
    unsafe extern "C" {
        static _dispatch_source_type_signal: Opaque;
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
        fn dispatch_source_get_data(source: *mut Opaque) -> usize;
        fn dispatch_resume(object: *mut Opaque);
        fn dispatch_source_cancel(source: *mut Opaque);
        fn dispatch_release(object: *mut Opaque);
        pub(super) fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
        fn pthread_sigmask(how: c_int, set: *const u32, old: *mut u32) -> c_int;
        fn raise(sig: c_int) -> c_int;
        fn kill(pid: c_int, sig: c_int) -> c_int;
        fn getpid() -> c_int;
    }

    /// One `SignalQuit` at a time.
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// What the sources share: the signals seen, whether the exit is under
    /// way, and the callback.
    struct Shared {
        seen: AtomicUsize,
        /// Stored with `Release` by `arm`, read with `Acquire` by each
        /// event. The pair publishes nothing here (`arm` writes only this
        /// flag, and an event reads nothing written before `arm`): an event
        /// after `arm` sees it through the signal path's own ordering (its
        /// system calls), under which `Relaxed` would read it too.
        armed: AtomicBool,
        on_signal: Box<dyn Fn() + Send + Sync>,
    }

    /// A source's context: freed by its cancel handler.
    struct Context {
        shared: Arc<Shared>,
        source: *mut Opaque,
        signal: c_int,
    }

    /// One watched signal: its source and the action it had before.
    struct Watch {
        signal: c_int,
        source: *mut Opaque,
        before: SigAction,
    }

    /// The watched signals.
    pub(super) struct Installed {
        shared: Arc<Shared>,
        watches: Vec<Watch>,
    }

    const SIGNALS: [c_int; 2] = [SIGINT, SIGTERM];

    /// The handler that catches a watched signal: it does nothing (the
    /// source sees the signal). Caught, not ignored, so a child process
    /// gets the default action back as it executes.
    #[inline(never)]
    extern "C" fn caught(_signal: c_int) {}

    /// The address `sigaction` reports for [`caught`].
    pub(super) fn caught_handler() -> usize {
        caught as extern "C" fn(c_int) as usize
    }

    /// `signal_number`'s action now; `None` if the C library refused.
    pub(super) fn action(signal_number: c_int) -> Option<SigAction> {
        let mut now = SigAction {
            handler: 0,
            mask: 0,
            flags: 0,
        };
        // SAFETY: `sigaction` reads the action into `now`, sets nothing.
        let read = unsafe { sigaction(signal_number, std::ptr::null(), &raw mut now) };
        (read == 0).then_some(now)
    }

    impl Installed {
        pub(super) fn new(on_signal: Box<dyn Fn() + Send + Sync>) -> Option<Self> {
            if INSTALLED.swap(true, Ordering::AcqRel) {
                return None;
            }
            let shared = Arc::new(Shared {
                seen: AtomicUsize::new(0),
                armed: AtomicBool::new(false),
                on_signal,
            });
            let mut watches = Vec::with_capacity(SIGNALS.len());
            for signal_number in SIGNALS {
                let Some(before) = action(signal_number) else {
                    continue;
                };
                if before.handler != SIG_DFL {
                    tracing::debug!(
                        signal = signal_number,
                        "a signal the process already handles or ignores is not watched"
                    );
                    continue;
                }
                let Some(source) = watch(&shared, signal_number) else {
                    continue;
                };
                // Caught once watched: a signal between the two either is
                // the source's or ends the process as it did before.
                let catch = SigAction {
                    handler: caught_handler(),
                    mask: 0,
                    flags: SA_RESTART,
                };
                // SAFETY: `sigaction` with a valid signal number and a
                // handler that touches nothing.
                let status =
                    unsafe { sigaction(signal_number, &raw const catch, std::ptr::null_mut()) };
                if status != 0 {
                    // Still at its default: nothing to watch for.
                    stop(source);
                    continue;
                }
                watches.push(Watch {
                    signal: signal_number,
                    source,
                    before,
                });
            }
            if watches.is_empty() {
                INSTALLED.store(false, Ordering::Release);
                return None;
            }
            Some(Self { shared, watches })
        }

        pub(super) fn arm(&self) {
            self.shared.armed.store(true, Ordering::Release);
        }
    }

    impl Drop for Installed {
        /// Each action back first (so a signal from here on acts as it did
        /// before, never lost), unless something replaced the handler since;
        /// then the source stops.
        fn drop(&mut self) {
            for watch in &self.watches {
                if action(watch.signal).is_some_and(|now| now.handler == caught_handler()) {
                    // SAFETY: `sigaction` with a signal number and the
                    // action it had at install.
                    unsafe {
                        sigaction(watch.signal, &raw const watch.before, std::ptr::null_mut());
                    }
                }
                stop(watch.source);
            }
            INSTALLED.store(false, Ordering::Release);
        }
    }

    /// A running signal source for `signal_number` on a global queue, its
    /// context holding `shared`; `None` if libdispatch made none.
    fn watch(shared: &Arc<Shared>, signal_number: c_int) -> Option<*mut Opaque> {
        let handle = usize::try_from(signal_number).ok()?;
        // SAFETY: a global queue of a valid class, and a signal source for
        // a valid signal number on it.
        let source = unsafe {
            let queue = dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0);
            dispatch_source_create(&raw const _dispatch_source_type_signal, handle, 0, queue)
        };
        if source.is_null() {
            return None;
        }
        let context = Box::into_raw(Box::new(Context {
            shared: Arc::clone(shared),
            source,
            signal: signal_number,
        }));
        // SAFETY: `source` is a new, suspended source; the context lives
        // until its cancel handler frees it, which libdispatch runs after
        // the source's last event handler has returned.
        unsafe {
            dispatch_set_context(source, context.cast());
            dispatch_source_set_event_handler_f(source, Some(on_event));
            dispatch_source_set_cancel_handler_f(source, Some(on_cancel));
            dispatch_resume(source);
        }
        Some(source)
    }

    /// Cancel `source` and let go of it: no event handler starts after the
    /// cancel, and its cancel handler frees its context.
    fn stop(source: *mut Opaque) {
        // SAFETY: a source `watch` made and nothing else has released.
        unsafe {
            dispatch_source_cancel(source);
            dispatch_release(source);
        }
    }

    /// A source's event: the first signal calls back; any after it (two
    /// coalesced into this event count as two), or a `SIGINT` once armed,
    /// ends the process with the signal's default action. Once armed a
    /// first `SIGTERM` only counts. A signal the app took back (its own
    /// handler or `SIG_IGN`, installed since the watch) is the app's: not
    /// counted.
    unsafe extern "C" fn on_event(context: *mut c_void) {
        // SAFETY: the context `watch` set, alive until the cancel handler.
        let context = unsafe { &*context.cast::<Context>() };
        if action(context.signal).is_some_and(|now| now.handler != caught_handler()) {
            return;
        }
        // SAFETY: the source whose handler this is.
        let count = unsafe { dispatch_source_get_data(context.source) }.max(1);
        let shared = &context.shared;
        let before = shared.seen.fetch_add(count, Ordering::Relaxed);
        let armed = shared.armed.load(Ordering::Acquire);
        if before + count > 1 || (armed && context.signal == SIGINT) {
            die(context.signal);
        }
        if armed {
            return;
        }
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| (shared.on_signal)())) {
            std::mem::forget(payload);
            std::process::abort();
        }
    }

    /// A source's cancel: free its context.
    unsafe extern "C" fn on_cancel(context: *mut c_void) {
        // SAFETY: the context `watch` boxed; no event handler runs after
        // the cancel handler.
        drop(unsafe { Box::from_raw(context.cast::<Context>()) });
    }

    /// End the process with `signal_number`'s default action: set it, let
    /// this thread take it (a dispatch thread blocks signals) and raise
    /// it, which ends the process before it returns. Should it return,
    /// send it to the process, give that a moment, then abort.
    fn die(signal_number: c_int) -> ! {
        let default = SigAction {
            handler: SIG_DFL,
            mask: 0,
            flags: 0,
        };
        let only: u32 = 1 << (signal_number - 1);
        // SAFETY: `sigaction` with a signal number and the default action;
        // `pthread_sigmask` unblocks that one signal on this thread;
        // `raise` and `kill` send it.
        unsafe {
            sigaction(signal_number, &raw const default, std::ptr::null_mut());
            pthread_sigmask(SIG_UNBLOCK, &raw const only, std::ptr::null_mut());
            raise(signal_number);
            kill(getpid(), signal_number);
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        std::process::abort()
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::SignalQuit;
    use super::mac::{SA_RESTART, SIG_DFL, SIG_UNBLOCK, SIGINT, SIGTERM, SigAction};

    /// The signal numbers, flags and `struct sigaction` are the C
    /// library's on macOS.
    #[test]
    fn the_c_library_s_numbers_and_layout() {
        assert_eq!((SIGINT, SIGTERM, SIG_DFL), (2, 15, 0));
        assert_eq!((SA_RESTART, SIG_UNBLOCK), (2, 2));
        assert_eq!(std::mem::size_of::<SigAction>(), 16);
    }

    /// One at a time: a second install while one lives is refused; after
    /// the drop another can be installed, and the actions are back as they
    /// were. (The signals themselves are `tests/signals.rs`'s, in a
    /// process of their own.)
    #[test]
    fn one_at_a_time_and_the_drop_restores() {
        // The test process may have started with the signals ignored.
        for signal_number in [SIGINT, SIGTERM] {
            let default = SigAction {
                handler: SIG_DFL,
                mask: 0,
                flags: 0,
            };
            // SAFETY: `sigaction` with a valid signal number and the
            // default action.
            unsafe {
                super::mac::sigaction(signal_number, &raw const default, std::ptr::null_mut());
            }
        }
        let before = [SIGINT, SIGTERM].map(super::mac::action);
        let first = SignalQuit::install(|| {}).expect("installed");
        assert!(
            SignalQuit::install(|| {}).is_none(),
            "a second while one lives"
        );
        drop(first);
        assert_eq!([SIGINT, SIGTERM].map(super::mac::action), before);
        let again = SignalQuit::install(|| {});
        assert!(again.is_some(), "installed again after the drop");
    }
}
