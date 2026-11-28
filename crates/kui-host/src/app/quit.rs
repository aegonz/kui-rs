//! The OS's requests to quit, sent to the app.
//!
//! AppKit ends a process inside `-[NSApplication terminate:]`. The app
//! menu's Quit (⌘Q) calls it, and so does AppKit's handler for the quit
//! Apple Event, which the Dock's Quit, the app switcher's ⌘Q, a logout, a
//! restart and a shutdown send. An app that quits there never returns from
//! its event loop, so it cannot save what it holds (ADR-057 §1:
//! `kui-persist` flushes at exit). [`QuitRequests`] sends both to a
//! callback instead, and the runner ends its own loop and returns.
//! - **The menu's Quit.** Every item of the main menu, and of its submenus,
//!   whose action is `terminate:` sends `kuiQuit:` to the requests' target
//!   instead.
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
//! **Cost.** Main thread only: one walk of the menu and one handler
//! registration at install, one callback per request, and the reverse at
//! drop. None on the frame path.

/// Routes the OS's quit requests to a callback while it lives.
///
/// Made on the main thread ([`Self::install`]); dropping it, on the main
/// thread, puts the menu items back on `terminate:` and removes the event
/// handler, leaving the quit event with none: drop it when the run has
/// ended and the process is about to exit.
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
    /// request; a panic in it aborts the process (it runs inside an
    /// Objective-C method). It may drop these requests.
    ///
    /// Install it once the app has finished launching: AppKit sets its own
    /// quit-event handler then, over any set before, and winit makes its
    /// menu; the first `resumed` comes after both. A menu item added later
    /// keeps AppKit's `terminate:`.
    ///
    /// `None` off the main thread, off macOS, and while other requests are
    /// installed: the menu and the quit event are the process's, so one
    /// `QuitRequests` holds them at a time.
    #[cfg(target_os = "macos")]
    pub fn install(on_quit: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        mac::Installed::new(Box::new(on_quit)).map(|mac| Self { mac })
    }

    /// Off macOS the OS sends no such requests here.
    #[cfg(not(target_os = "macos"))]
    pub fn install(on_quit: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let _ = on_quit;
        None
    }

    /// The menu items that send their Quit here.
    pub fn menu_items(&self) -> usize {
        #[cfg(target_os = "macos")]
        {
            self.mac.items.len()
        }
        #[cfg(not(target_os = "macos"))]
        0
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering};

    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyObject, NSObjectProtocol, Sel};
    use objc2_06::{
        AnyThread, DefinedClass, MainThreadMarker, Message, define_class, msg_send, sel,
    };
    use objc2_app_kit_03::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation_03::{NSAppleEventManager, NSObject};

    /// `kCoreEventClass`, `'aevt'`.
    pub(super) const CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
    /// `kAEQuitApplication`, `'quit'`.
    pub(super) const QUIT_APPLICATION: u32 = u32::from_be_bytes(*b"quit");

    /// Whether an [`Installed`] holds the menu and the quit event. Read
    /// and written on the main thread only.
    static LIVE: AtomicBool = AtomicBool::new(false);

    /// What the target calls: `Send` and `Sync`, so a call or the target's
    /// release on another thread (the manager can dispatch from any) is
    /// sound.
    pub(super) struct Ivars {
        on_quit: Box<dyn Fn() + Send + Sync>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. The target's
        // two methods take objects they do not keep and only call its
        // callback, keeping the target alive while it runs; its ivars are
        // dropped with it.
        #[unsafe(super(NSObject))]
        #[name = "KuiQuitTarget"]
        #[ivars = Ivars]
        pub(super) struct QuitTarget;

        unsafe impl NSObjectProtocol for QuitTarget {}

        impl QuitTarget {
            /// The menu's Quit.
            #[unsafe(method(kuiQuit:))]
            fn menu_quit(&self, _sender: Option<&AnyObject>) {
                self.call_back();
            }

            /// The quit Apple Event. The reply is left as it is: no error.
            #[unsafe(method(handleQuitEvent:withReplyEvent:))]
            fn quit_event(&self, _event: Option<&AnyObject>, _reply: Option<&AnyObject>) {
                self.call_back();
            }
        }
    );

    impl QuitTarget {
        /// Call the callback. A panic in it aborts the process: unwinding
        /// on through AppKit's and winit's frames, which the method's
        /// `C-unwind` ABI would allow, leaves them half run.
        ///
        /// The target is retained until the autorelease pool around the
        /// event drains: the callback may drop the requests that hold the
        /// target's only strong reference (the menu and the manager keep it
        /// unretained), and the target's ivars hold the running callback.
        fn call_back(&self) {
            let _ = Retained::autorelease_ptr(self.retain());
            let on_quit = &self.ivars().on_quit;
            if catch_unwind(AssertUnwindSafe(on_quit)).is_err() {
                std::process::abort();
            }
        }

        /// The menu items' action.
        pub(super) fn menu_action() -> Sel {
            sel!(kuiQuit:)
        }

        pub(super) fn new(on_quit: Box<dyn Fn() + Send + Sync>) -> Retained<Self> {
            let this = Self::alloc().set_ivars(Ivars { on_quit });
            // SAFETY: NSObject's initializer on a fresh allocation.
            unsafe { msg_send![super(this), init] }
        }

        /// Handle the quit Apple Event in AppKit's place.
        pub(super) fn register(&self) {
            let manager = NSAppleEventManager::sharedAppleEventManager();
            // SAFETY: the handler is this object, which implements the
            // selector with the handler signature (two descriptors, no
            // return); the class and id are `AEEventClass` and `AEEventID`
            // (`FourCharCode`, a `u32`). The manager does not retain the
            // handler: `Installed` keeps it until it removes the handler.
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
        pub(super) fn unregister() {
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

    /// Point every item of `menu` (and of its submenus) whose action is
    /// `terminate:` at `target`'s `kuiQuit:`, and push it to `items`.
    pub(super) fn retarget(
        menu: &NSMenu,
        target: &QuitTarget,
        items: &mut Vec<Retained<NSMenuItem>>,
    ) {
        for index in 0..menu.numberOfItems() {
            let Some(item) = menu.itemAtIndex(index) else {
                continue;
            };
            if item.action() == Some(sel!(terminate:)) {
                // SAFETY: the target implements the action; the item keeps
                // it weakly, and `Installed` keeps it alive until it puts
                // the item back.
                let target: &AnyObject = target;
                unsafe {
                    item.setTarget(Some(target));
                    item.setAction(Some(QuitTarget::menu_action()));
                }
                items.push(item.clone());
            }
            if let Some(submenu) = item.submenu() {
                retarget(&submenu, target, items);
            }
        }
    }

    /// Put back the items [`retarget`] pointed at `target`: `terminate:` on
    /// the responder chain. An item whose action or target changed since is
    /// left.
    pub(super) fn restore(items: &[Retained<NSMenuItem>], target: &QuitTarget) {
        let ours: &AnyObject = target;
        for item in items {
            let aimed = item
                .target()
                .is_some_and(|aimed| std::ptr::eq(Retained::as_ptr(&aimed), ours));
            if aimed && item.action() == Some(QuitTarget::menu_action()) {
                // SAFETY: a nil target sends the action up the responder
                // chain, to the application, which implements `terminate:`.
                unsafe {
                    item.setAction(Some(sel!(terminate:)));
                    item.setTarget(None);
                }
            }
        }
    }

    /// The target, registered, and the items it took. The target drops
    /// after `Drop::drop` has put the items back and removed the handler,
    /// so neither the menu nor the manager is ever left pointing at it.
    pub(super) struct Installed {
        /// The items and the manager keep it unretained: this is its strong
        /// reference.
        target: Retained<QuitTarget>,
        pub(super) items: Vec<Retained<NSMenuItem>>,
    }

    impl Installed {
        pub(super) fn new(on_quit: Box<dyn Fn() + Send + Sync>) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            if LIVE.swap(true, Ordering::Relaxed) {
                return None;
            }
            let target = QuitTarget::new(on_quit);
            // At most a handful of items (winit's menu has one): one
            // allocation, at install.
            let mut items = Vec::new();
            if let Some(menu) = NSApplication::sharedApplication(mtm).mainMenu() {
                retarget(&menu, &target, &mut items);
            }
            target.register();
            Some(Self { target, items })
        }
    }

    impl Drop for Installed {
        fn drop(&mut self) {
            restore(&self.items, &self.target);
            QuitTarget::unregister();
            LIVE.store(false, Ordering::Relaxed);
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use objc2_06::rc::autoreleasepool;
    use objc2_06::runtime::{AnyObject, NSObjectProtocol};
    use objc2_06::{msg_send, sel};

    use super::QuitRequests;
    use super::mac::{CORE_EVENT_CLASS, QUIT_APPLICATION, QuitTarget};

    /// A target counting its callbacks.
    fn counting() -> (objc2_06::rc::Retained<QuitTarget>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let target = QuitTarget::new(Box::new(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        }));
        (target, calls)
    }

    /// The menu's Quit and the quit Apple Event each call the callback
    /// once, through the selectors the menu and the manager send.
    #[test]
    fn the_menu_s_quit_and_the_quit_event_each_call_back_once() {
        let (target, calls) = counting();
        assert!(target.respondsToSelector(QuitTarget::menu_action()));
        assert!(target.respondsToSelector(sel!(handleQuitEvent:withReplyEvent:)));
        // The control: the target answers nothing else of AppKit's.
        assert!(!target.respondsToSelector(sel!(terminate:)));
        // A pool, as AppKit has around each event: each call keeps the
        // target until it drains.
        autoreleasepool(|_| {
            // SAFETY: both are the target's own methods, sent with their
            // signatures: an object (nil here) for the sender, and two
            // descriptors (nil here) for the event and its reply.
            unsafe {
                let _: () = msg_send![&*target, kuiQuit: None::<&AnyObject>];
            }
            assert_eq!(calls.load(Ordering::Relaxed), 1, "the menu's Quit");
            unsafe {
                let _: () = msg_send![
                    &*target,
                    handleQuitEvent: None::<&AnyObject>,
                    withReplyEvent: None::<&AnyObject>
                ];
            }
            assert_eq!(calls.load(Ordering::Relaxed), 2, "the quit event");
        });
        drop(target);
        assert_eq!(Arc::strong_count(&calls), 1, "the target was freed");
    }

    /// Off the main thread there is no menu to take: no requests. (A
    /// thread of its own: libtest runs a test on the main thread when it
    /// runs one at a time.)
    #[test]
    fn requests_are_installed_on_the_main_thread_only() {
        let off_main = std::thread::spawn(|| QuitRequests::install(|| {}).is_none());
        assert!(off_main.join().expect("the thread ran"));
    }

    /// The event codes are AppKit's four-character codes, big-endian.
    #[test]
    fn the_event_codes_are_aevt_and_quit() {
        assert_eq!(CORE_EVENT_CLASS, 0x6165_7674);
        assert_eq!(QUIT_APPLICATION, 0x7175_6974);
    }
}
