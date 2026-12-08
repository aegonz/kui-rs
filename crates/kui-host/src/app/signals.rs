//! Ctrl-C and `kill` take the app's quit route (host-seam note §3.3,
//! decision 14).
//!
//! By default `SIGINT` (Ctrl-C in a terminal, the commonest end of a
//! `cargo run`) and `SIGTERM` (`kill`) end the process where it is, so an
//! app's exit hook never runs. [`SignalQuit`] sets both to ignored and
//! watches each with a dispatch signal source on the main queue, which the
//! main thread's run loop drains: the first signal calls the callback
//! there, which starts the normal quit. A second signal (of either kind,
//! or two that arrive before the first is handled) restores the default
//! action and raises it again, so an exit that hangs still dies at once.
//!
//! The sources are libdispatch's, declared here by hand: libSystem holds
//! them, so no package and no framework is added. They see the signals
//! sent to the process (Ctrl-C, `kill`); one sent to a single thread
//! (`raise`, `pthread_kill`) never reaches them, and while watched it is
//! ignored.
//!
//! **Cost.** Nothing while no signal comes: a dispatch source is a kernel
//! event the main queue receives only when it fires. Per signal, one
//! callback on the main thread. None on the frame path.

/// Routes `SIGINT` and `SIGTERM` to a callback on the main thread while it
/// lives ([`Self::install`]). Its drop stops watching and puts back the
/// actions the signals had before.
pub struct SignalQuit {
    /// Held for its drop.
    #[cfg(target_os = "macos")]
    _mac: mac::Installed,
}

impl std::fmt::Debug for SignalQuit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SignalQuit").finish_non_exhaustive()
    }
}

impl SignalQuit {
    /// Ignore `SIGINT` and `SIGTERM`, and call `on_signal` on the main
    /// thread (from the main queue, as its run loop turns) for the first
    /// one that comes; a second restores the signal's default action and
    /// raises it, ending the process. A panic in `on_signal` aborts the
    /// process: it runs inside a dispatch callback.
    ///
    /// `None` off macOS, and while another is installed: a signal's action
    /// is the process's, so one `SignalQuit` holds both at a time.
    #[cfg(target_os = "macos")]
    pub fn install(on_signal: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        mac::Installed::new(Box::new(on_signal)).map(|mac| Self { _mac: mac })
    }

    /// Off macOS signals keep their default actions.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on_signal: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let _ = on_signal;
        None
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
    /// `SIG_DFL` and `SIG_IGN`, as `signal` takes and returns them.
    pub(super) const SIG_DFL: usize = 0;
    pub(super) const SIG_IGN: usize = 1;

    // SAFETY: libSystem's own declarations (libdispatch's and the C
    // library's), which every process links: the queue and source type are
    // statics whose address alone is used; the functions take and return
    // the pointer-sized values declared here (`sighandler_t` is a pointer,
    // passed as a `usize`).
    unsafe extern "C" {
        static _dispatch_source_type_signal: Opaque;
        static _dispatch_main_q: Opaque;
        fn dispatch_source_create(
            kind: *const Opaque,
            handle: usize,
            mask: usize,
            queue: *const Opaque,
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
        fn signal(sig: c_int, handler: usize) -> usize;
        fn raise(sig: c_int) -> c_int;
    }

    /// One `SignalQuit` at a time.
    static INSTALLED: AtomicBool = AtomicBool::new(false);

    /// What both sources share: the signals seen and the callback.
    struct Shared {
        seen: AtomicUsize,
        on_signal: Box<dyn Fn() + Send + Sync>,
    }

    /// A source's context: freed by its cancel handler.
    struct Context {
        shared: Arc<Shared>,
        source: *mut Opaque,
        signal: c_int,
    }

    /// The two sources and the actions the signals had before.
    pub(super) struct Installed {
        sources: [*mut Opaque; 2],
        before: [usize; 2],
    }

    const SIGNALS: [c_int; 2] = [SIGINT, SIGTERM];

    impl Installed {
        pub(super) fn new(on_signal: Box<dyn Fn() + Send + Sync>) -> Option<Self> {
            if INSTALLED.swap(true, Ordering::AcqRel) {
                return None;
            }
            let shared = Arc::new(Shared {
                seen: AtomicUsize::new(0),
                on_signal,
            });
            let mut sources = [std::ptr::null_mut(); 2];
            for (at, &signal_number) in SIGNALS.iter().enumerate() {
                let Some(source) = watch(&shared, signal_number) else {
                    for source in sources.into_iter().take(at) {
                        stop(source);
                    }
                    INSTALLED.store(false, Ordering::Release);
                    return None;
                };
                sources[at] = source;
            }
            // Ignored once watched: a signal between the two is either the
            // source's or ends the process as it did before.
            // SAFETY: `signal` with a signal number and `SIG_IGN`.
            let before = SIGNALS.map(|signal_number| unsafe { signal(signal_number, SIG_IGN) });
            Some(Self { sources, before })
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            for source in self.sources {
                stop(source);
            }
            for (&signal_number, &before) in SIGNALS.iter().zip(&self.before) {
                // SAFETY: `signal` with a signal number and the action it
                // returned at install.
                unsafe {
                    signal(signal_number, before);
                }
            }
            INSTALLED.store(false, Ordering::Release);
        }
    }

    /// A running signal source for `signal_number` on the main queue, its
    /// context holding `shared`; `None` if libdispatch made none.
    fn watch(shared: &Arc<Shared>, signal_number: c_int) -> Option<*mut Opaque> {
        let handle = usize::try_from(signal_number).ok()?;
        // SAFETY: a signal source for a valid signal number, on the main
        // queue (`dispatch_get_main_queue()` is the static's address).
        let source = unsafe {
            dispatch_source_create(
                &raw const _dispatch_source_type_signal,
                handle,
                0,
                &raw const _dispatch_main_q,
            )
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
        // until its cancel handler frees it, after the last event handler
        // (both run on the main queue, one at a time).
        unsafe {
            dispatch_set_context(source, context.cast());
            dispatch_source_set_event_handler_f(source, Some(on_event));
            dispatch_source_set_cancel_handler_f(source, Some(on_cancel));
            dispatch_resume(source);
        }
        Some(source)
    }

    /// Cancel `source` and let go of it: no event handler runs after the
    /// cancel, and its cancel handler frees its context.
    fn stop(source: *mut Opaque) {
        // SAFETY: a source `watch` made and nothing else has released.
        unsafe {
            dispatch_source_cancel(source);
            dispatch_release(source);
        }
    }

    /// A source's event: the first signal calls back; any after it (two
    /// coalesced into this event count as two) ends the process with the
    /// signal's default action.
    unsafe extern "C" fn on_event(context: *mut c_void) {
        // SAFETY: the context `watch` set, alive until the cancel handler.
        let context = unsafe { &*context.cast::<Context>() };
        // SAFETY: the source whose handler this is.
        let count = unsafe { dispatch_source_get_data(context.source) }.max(1);
        let before = context.shared.seen.fetch_add(count, Ordering::Relaxed);
        if before + count > 1 {
            die(context.signal);
        }
        let shared = &context.shared;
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

    /// End the process with `signal_number`'s default action.
    fn die(signal_number: c_int) -> ! {
        // SAFETY: `signal` with a signal number and `SIG_DFL`, then
        // `raise`, whose default action for these signals ends the process
        // before it returns.
        unsafe {
            signal(signal_number, SIG_DFL);
            raise(signal_number);
        }
        std::process::abort()
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::SignalQuit;
    use super::mac::{SIG_DFL, SIG_IGN, SIGINT, SIGTERM};

    /// The signal numbers and actions are the C library's.
    #[test]
    fn the_signal_numbers_are_the_c_library_s() {
        assert_eq!((SIGINT, SIGTERM), (2, 15));
        assert_eq!((SIG_DFL, SIG_IGN), (0, 1));
    }

    /// One at a time: a second install while one lives is refused; after
    /// the drop another can be installed. (The signals themselves are
    /// `tests/signals.rs`'s, in a process of their own.)
    #[test]
    fn one_at_a_time() {
        let first = SignalQuit::install(|| {}).expect("installed");
        assert!(
            SignalQuit::install(|| {}).is_none(),
            "a second while one lives"
        );
        drop(first);
        let again = SignalQuit::install(|| {});
        assert!(again.is_some(), "installed again after the drop");
    }
}
