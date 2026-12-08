//! The OS's requests to quit, sent to the app.
//!
//! AppKit ends a process inside `-[NSApplication terminate:]`. The app
//! menu's Quit (⌘Q) calls it, and so does AppKit's handler for the quit
//! Apple Event, which the Dock's Quit, the app switcher's ⌘Q, a logout, a
//! restart and a shutdown send. An app that quits there never returns from
//! its event loop, so it cannot save what it holds (ADR-057 §1:
//! `kui-persist` flushes at exit). [`QuitRequests`] sends both to a
//! callback instead, and the runner ends its own loop and returns.
//! - **The menu's Quit.** The menu bar ([`super::menu::MenuBar`]), which
//!   holds the requests, points its Quit item at their target's
//!   `kuiQuit:`.
//! - **The quit Apple Event** (`'aevt'`/`'quit'`). The target handles it in
//!   AppKit's place and replies with no error, so a logout or a shutdown
//!   goes on: the system waits for the process to exit, which it does once
//!   the runner has returned and the app's `main` has ended. AppKit's own
//!   handler calls `terminate:`, and a `terminate:` the app answered with a
//!   cancel would cancel the logout too, which is why the event is
//!   handled here and `applicationShouldTerminate:` is not.
//!
//! winit's application delegate is not touched. Code that calls
//! `terminate:` itself (no KUI code does) still ends the process there,
//! after winit's `applicationWillTerminate:` has ended the loop.
//!
//! **Why it quits** ([`QuitKind`]). The quit event names a logout, a
//! restart or a shutdown in its quit-reason attribute (`'why?'`); the
//! callback is told [`QuitKind::System`] for those, so an app's exit may
//! save less while the OS waits, and [`QuitKind::Quit`] for the menu's
//! Quit and for a quit event with no such reason (the Dock's Quit, the app
//! switcher's ⌘Q).
//!
//! **Cost.** One handler registration at install and its removal at drop,
//! on the main thread; per request, one lock to clone the callback, for
//! the event one attribute read, and the callback. None on the frame path.

/// Why the app is asked to quit ([`QuitRequests`]).
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuitKind {
    /// The user asked: the menu's Quit, the Dock's Quit, the app
    /// switcher's ⌘Q, or a quit event from another app.
    Quit,
    /// A logout, a restart or a shutdown: the OS waits for the exit, but
    /// not for ever.
    System,
}

impl QuitKind {
    /// The kind for a quit event whose quit-reason attribute holds `reason`
    /// (a four-character code), or none: a logout, restart or shutdown
    /// code, shown with its dialog or not, is [`Self::System`].
    #[must_use]
    pub const fn of_reason(reason: Option<u32>) -> Self {
        const SYSTEM: [&[u8; 4]; 6] = [b"logo", b"rlgo", b"rrst", b"rest", b"rsdn", b"shut"];
        let Some(reason) = reason else {
            return Self::Quit;
        };
        let mut at = 0;
        while at < SYSTEM.len() {
            if reason == u32::from_be_bytes(*SYSTEM[at]) {
                return Self::System;
            }
            at += 1;
        }
        Self::Quit
    }
}

/// Routes the OS's quit requests to a callback while it lives.
///
/// Made on the main thread ([`Self::install`]); dropping it, on the main
/// thread, removes the event handler, leaving the quit event with none:
/// drop it when the run has ended and the process is about to exit. A menu
/// item aimed at its target sends nothing once it is gone.
pub struct QuitRequests {
    #[cfg(target_os = "macos")]
    mac: mac::Installed,
}

impl std::fmt::Debug for QuitRequests {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("QuitRequests").finish_non_exhaustive()
    }
}

impl QuitRequests {
    /// Send the menu's Quit and the quit Apple Event to `on_quit`, once per
    /// request, with why it came ([`QuitKind`]); a panic in it aborts the
    /// process (it runs inside an Objective-C method). It may drop these
    /// requests, unless a [`MenuBar`](super::menu::MenuBar) holds them:
    /// the bar's Quit item is running the callback, so drop the bar once
    /// it has returned (the runner does, after the run). It runs on the
    /// main thread for the menu and for an event from another process (the
    /// Dock, a logout), and on the sending thread for an event this process
    /// dispatches to itself, so it is `Send` and `Sync`.
    ///
    /// Install it once the app has finished launching: AppKit sets its own
    /// quit-event handler then, over any set before; the first `resumed`
    /// comes after.
    ///
    /// `None` off the main thread, off macOS, and while other requests are
    /// installed: the quit event is the process's, so one `QuitRequests`
    /// holds it at a time.
    #[cfg(target_os = "macos")]
    pub fn install(on_quit: impl Fn(QuitKind) + Send + Sync + 'static) -> Option<Self> {
        mac::Installed::new(std::sync::Arc::new(on_quit)).map(|mac| Self { mac })
    }

    /// Off macOS the OS sends no such requests here.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on_quit: impl Fn(QuitKind) + Send + Sync + 'static) -> Option<Self> {
        let _ = on_quit;
        None
    }
}

#[cfg(target_os = "macos")]
impl QuitRequests {
    /// The target and action a menu's Quit item sends, while these
    /// requests live. The target is never released, so an item may keep it
    /// unretained.
    pub(crate) fn quit_item(
        &self,
    ) -> (
        &'static objc2_06::runtime::AnyObject,
        objc2_06::runtime::Sel,
    ) {
        let target: &'static objc2_06::runtime::AnyObject = mac::QuitTarget::shared();
        (target, mac::QuitTarget::menu_action())
    }

    /// The main thread, which the requests were made on.
    pub(crate) fn main_thread(&self) -> objc2_06::MainThreadMarker {
        self.mac.main
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};

    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyObject, NSObjectProtocol, Sel};
    use objc2_06::{AnyThread, MainThreadMarker, define_class, msg_send, sel};
    use objc2_foundation_03::{NSAppleEventManager, NSObject};

    /// `kCoreEventClass`, `'aevt'`.
    pub(super) const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
    /// `kAEQuitApplication`, `'quit'`.
    pub(super) const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");
    /// `kAEQuitReason`, `'why?'`: the quit event's attribute that names a
    /// logout, a restart or a shutdown.
    pub(super) const QUIT_REASON: u32 = u32::from_be_bytes(*b"why?");

    /// What a quit request calls.
    pub(super) type Callback = Arc<dyn Fn(super::QuitKind) + Send + Sync>;

    /// The callback of the live [`Installed`], if one is: set by its
    /// install, taken by its drop. A request clones it under the lock and
    /// runs it after, so the lock is never held while it runs, and a
    /// callback that drops its own requests runs to its end on its clone.
    pub(super) static ACTIVE: Mutex<Option<Callback>> = Mutex::new(None);

    /// The live callback, if any: a clone, taken under the lock.
    fn active() -> Option<Callback> {
        ACTIVE
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. The target has
        // no state: its two methods take objects they do not keep and only
        // run the live callback.
        #[unsafe(super(NSObject))]
        #[name = "KuiQuitTarget"]
        pub(super) struct QuitTarget;

        unsafe impl NSObjectProtocol for QuitTarget {}

        impl QuitTarget {
            /// The menu's Quit.
            #[unsafe(method(kuiQuit:))]
            fn menu_quit(&self, _sender: Option<&AnyObject>) {
                call_back(super::QuitKind::Quit);
            }

            /// The quit Apple Event, its kind read from its quit reason.
            /// The reply is left as it is: no error.
            #[unsafe(method(handleQuitEvent:withReplyEvent:))]
            fn quit_event(&self, event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                call_back(super::QuitKind::of_reason(event.and_then(quit_reason)));
            }
        }
    );

    /// Run the live callback, if any, on the calling thread: the main
    /// thread for the menu and for an event from another process, the
    /// sending thread for an event this process dispatches itself. A panic
    /// in it aborts the process: unwinding on through AppKit's and winit's
    /// frames, which the method's `C-unwind` ABI would allow, leaves them
    /// half run. The clone drops inside the guard too, and the panic's
    /// payload is never dropped, so no destructor unwinds past it.
    fn call_back(kind: super::QuitKind) {
        let Some(on_quit) = active() else {
            return;
        };
        if let Err(payload) = catch_unwind(AssertUnwindSafe(move || on_quit(kind))) {
            std::mem::forget(payload);
            std::process::abort();
        }
    }

    /// The four-character code in `event`'s quit-reason attribute, if it
    /// has one: read as a type code (`typeCodeValue`), the shape the
    /// system's quit event is commonly read with, else as an enumerated
    /// one (`enumCodeValue`); each coerces, and gives 0 when it cannot.
    fn quit_reason(event: &AnyObject) -> Option<u32> {
        // SAFETY: AppKit passes the quit event as an
        // `NSAppleEventDescriptor`, which answers these selectors: the
        // attribute lookup takes an `AEKeyword` (a `u32`) and returns a
        // descriptor or nil; `typeCodeValue` and `enumCodeValue` return an
        // `OSType` (a `u32`).
        unsafe {
            let responds: bool =
                msg_send![event, respondsToSelector: sel!(attributeDescriptorForKeyword:)];
            if !responds {
                return None;
            }
            let reason: Option<Retained<AnyObject>> =
                msg_send![event, attributeDescriptorForKeyword: QUIT_REASON];
            let reason = reason?;
            let code: u32 = msg_send![&*reason, typeCodeValue];
            let code = if code == 0 {
                msg_send![&*reason, enumCodeValue]
            } else {
                code
            };
            (code != 0).then_some(code)
        }
    }

    /// The process's one target, made on the first install and never
    /// released.
    struct Immortal(Retained<QuitTarget>);

    // SAFETY: the target has no state, and its methods read only `ACTIVE`,
    // under its lock; NSObject's reference count is atomic. It is never
    // released, so the menu's and the manager's unretained references to
    // it hold on every thread for the process's life.
    unsafe impl Send for Immortal {}
    // SAFETY: as above.
    unsafe impl Sync for Immortal {}

    static TARGET: OnceLock<Immortal> = OnceLock::new();

    impl QuitTarget {
        /// The process's target.
        pub(super) fn shared() -> &'static Self {
            &TARGET
                .get_or_init(|| {
                    let this = Self::alloc().set_ivars(());
                    // SAFETY: NSObject's initializer on a fresh allocation.
                    Immortal(unsafe { msg_send![super(this), init] })
                })
                .0
        }

        /// The menu items' action.
        pub(super) fn menu_action() -> Sel {
            sel!(kuiQuit:)
        }

        /// Handle the quit Apple Event in AppKit's place.
        fn register(&self) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY: the handler is this object, which implements the
            // selector with the handler signature (two descriptors, no
            // return); the class and id are `AEEventClass` and `AEEventID`
            // (`FourCharCode`, a `u32`). The manager does not retain the
            // handler, which is never released.
            unsafe {
                let _: () = msg_send![
                    &*manager,
                    setEventHandler: self,
                    andSelector: sel!(handleQuitEvent:withReplyEvent:),
                    forEventClass: CORE_EVENT_CLASS,
                    andEventID: QUIT_APPLICATION
                ];
            }
        }

        /// Remove the handler [`Self::register`] set.
        fn unregister() {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY: the class and id are `FourCharCode`s, as above.
            unsafe {
                let _: () = msg_send![
                    &*manager,
                    removeEventHandlerForEventClass: CORE_EVENT_CLASS,
                    andEventID: QUIT_APPLICATION
                ];
            }
        }
    }

    /// The live callback's hold on the quit event. Its drop removes the
    /// handler and drops the callback (once no request is running it).
    pub(super) struct Installed {
        /// The thread it was made on, which also keeps it there.
        pub(super) main: MainThreadMarker,
    }

    impl Installed {
        pub(super) fn new(on_quit: Callback) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            {
                let mut active = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner);
                if active.is_some() {
                    return None;
                }
                *active = Some(on_quit);
            }
            // Made as soon as the slot is claimed, so an unwind from here on
            // frees it again.
            let this = Self { main: mtm };
            QuitTarget::shared().register();
            Some(this)
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            QuitTarget::unregister();
            // Taken under the lock and dropped after it.
            let on_quit = ACTIVE.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(on_quit);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2_06::runtime::{AnyObject, NSObjectProtocol};
    use objc2_06::{msg_send, sel};

    use super::QuitRequests;
    use super::mac::{ACTIVE, CORE_EVENT_CLASS, QUIT_APPLICATION, QUIT_REASON, QuitTarget};

    /// The menu's Quit and the quit Apple Event each run the live callback
    /// once, through the selectors the menu and the manager send, and with
    /// none live they do nothing. (No other test of this crate sets one:
    /// installing needs the main thread, which these tests do not run on.)
    #[test]
    fn the_menu_s_quit_and_the_quit_event_each_call_back_once() {
        let target = QuitTarget::shared();
        assert!(target.respondsToSelector(QuitTarget::menu_action()));
        assert!(target.respondsToSelector(sel!(handleQuitEvent:withReplyEvent:)));
        // The control: the target answers nothing else of AppKit's.
        assert!(!target.respondsToSelector(sel!(terminate:)));
        assert!(std::ptr::eq(target, QuitTarget::shared()), "one target");
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        *ACTIVE.lock().expect("not poisoned") = Some(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        let menu_quit = || {
            // SAFETY: the target's own method, sent with its signature: an
            // object (nil here) for the sender.
            unsafe {
                let _: () = msg_send![target, kuiQuit: None::<&AnyObject>];
            }
        };
        menu_quit();
        assert_eq!(calls.load(Ordering::Relaxed), 1, "the menu's Quit");
        // SAFETY: as above: two descriptors (nil here) for the event and
        // its reply.
        unsafe {
            let _: () = msg_send![
                target,
                handleQuitEvent: None::<&AnyObject>,
                withReplyEvent: None::<&AnyObject>
            ];
        }
        assert_eq!(calls.load(Ordering::Relaxed), 2, "the quit event");
        drop(ACTIVE.lock().expect("not poisoned").take());
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        menu_quit();
        assert_eq!(calls.load(Ordering::Relaxed), 2, "none live: nothing runs");
    }

    /// Off the main thread there is no menu to take: no requests. (A
    /// thread of its own: libtest runs a test on the main thread when it
    /// runs one at a time.)
    #[test]
    fn requests_are_installed_on_the_main_thread_only() {
        let off_main = std::thread::spawn(|| QuitRequests::install(|_| {}).is_none());
        assert!(off_main.join().expect("the thread ran"));
    }

    /// The event codes are AppKit's four-character codes, big-endian.
    #[test]
    fn the_event_codes_are_aevt_and_quit() {
        assert_eq!(CORE_EVENT_CLASS, 0x6165_7674);
        assert_eq!(QUIT_APPLICATION, 0x7175_6974);
        assert_eq!(QUIT_REASON, 0x7768_793f);
    }
}

#[cfg(test)]
mod kind_tests {
    use super::QuitKind;

    /// AppKit's logout, restart and shutdown codes (`kAELogOut`,
    /// `kAEReallyLogOut`, `kAEShowRestartDialog`, `kAERestart`,
    /// `kAEShowShutdownDialog`, `kAEShutDown`) are the system's; no reason,
    /// or any other code, is the user's.
    #[test]
    fn a_logout_restart_or_shutdown_is_the_system_s() {
        for code in [b"logo", b"rlgo", b"rrst", b"rest", b"rsdn", b"shut"] {
            let reason = Some(u32::from_be_bytes(*code));
            assert_eq!(QuitKind::of_reason(reason), QuitKind::System, "{code:?}");
        }
        assert_eq!(QuitKind::of_reason(None), QuitKind::Quit);
        let other = Some(u32::from_be_bytes(*b"quit"));
        assert_eq!(QuitKind::of_reason(other), QuitKind::Quit);
    }
}
