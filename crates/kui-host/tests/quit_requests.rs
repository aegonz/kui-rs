//! The OS's quit requests reach the app's callback, on the main thread.
//!
//! AppKit's menus are main-thread objects, so this test runs without the
//! test harness (`harness = false`): `main` is the process's main thread.
//! It makes the shared application but never runs it and opens no window.
//! It checks, through `QuitRequests`' public API:
//! - with no main menu, the quit event is still handled, and a second
//!   install while one is live is refused and leaves the first working;
//! - the menu's Quit items (every item that sends `terminate:` to the
//!   application, in a submenu too) are enabled and send their action to
//!   the requests' target, and other items, one sending `terminate:` to
//!   another object among them, keep theirs;
//! - a quit Apple Event dispatched through Foundation's manager reaches the
//!   callback and leaves no error in the reply, and an event of another id
//!   does not reach it;
//! - dropping the requests puts the items back on `terminate:` (not an item
//!   whose action or target changed since) and removes the handler
//!   (AppKit's is not put back: the process is about to exit);
//! - a callback that drops its own requests runs to its end, and is
//!   dropped as its call returns, inside an autorelease pool or not.

#[cfg(target_os = "macos")]
fn main() {
    mac::run();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("test result: ok. 0 passed; 0 failed; 0 ignored (macOS only)");
}

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use kui_host::app::quit::QuitRequests;
    use objc2_06::rc::Retained;
    use objc2_06::rc::autoreleasepool;
    use objc2_06::runtime::{AnyClass, AnyObject, Sel};
    use objc2_06::{ClassType, MainThreadMarker, class, define_class, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation_03::{NSAppleEventManager, NSObject, NSString};

    /// `errAEEventNotHandled`: no handler took the event.
    const NOT_HANDLED: i16 = -1708;

    /// A menu item titled `title` sending `action`.
    fn item(mtm: MainThreadMarker, title: &str, action: Sel) -> Retained<NSMenuItem> {
        // SAFETY: AppKit's initializer, with a selector the application
        // or the requests' target implements.
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                Some(action),
                &NSString::from_str(""),
            )
        }
    }

    /// A menu holding `items`.
    fn menu(mtm: MainThreadMarker, items: &[&NSMenuItem]) -> Retained<NSMenu> {
        let menu = NSMenu::new(mtm);
        for item in items {
            menu.addItem(item);
        }
        menu
    }

    /// An item opening `submenu`.
    fn opening(mtm: MainThreadMarker, submenu: &NSMenu) -> Retained<NSMenuItem> {
        let item = NSMenuItem::new(mtm);
        item.setSubmenu(Some(submenu));
        item
    }

    /// An `'aevt'` event of `id` to this process.
    fn apple_event(id: &[u8; 4]) -> Retained<AnyObject> {
        let descriptor: &AnyClass = class!(NSAppleEventDescriptor);
        // SAFETY: Foundation's class methods, with their signatures:
        // `AEEventClass` and `AEEventID` are `u32` codes, `AEReturnID` an
        // `i16` (-1, kAutoGenerateReturnID) and `AETransactionID` an `i32`
        // (0, kAnyTransactionID).
        unsafe {
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            msg_send![
                descriptor,
                appleEventWithEventClass: u32::from_be_bytes(*b"aevt"),
                eventID: u32::from_be_bytes(*id),
                targetDescriptor: &*target,
                returnID: -1_i16,
                transactionID: 0_i32
            ]
        }
    }

    /// Whether `reply` carries an error (`'errn'`), which a logout reads as
    /// the app refusing to quit.
    fn has_error(reply: &AnyObject) -> bool {
        // SAFETY: the descriptor's method, with its signature: a keyword
        // (`AEKeyword`, a `u32` code) in, a descriptor or nil out.
        let errn: Option<Retained<AnyObject>> =
            unsafe { msg_send![reply, paramDescriptorForKeyword: u32::from_be_bytes(*b"errn")] };
        errn.is_some()
    }

    /// Dispatch an `'aevt'` event of `id` to this process's handlers, as
    /// AppKit does for an event it receives, with a fresh reply event
    /// (`'aevt'`/`'ansr'`, as the Apple Event Manager makes one). The
    /// manager's error, and whether a handler wrote one into the reply.
    fn dispatch(id: &[u8; 4]) -> (i16, bool) {
        let (event, reply) = (apple_event(id), apple_event(b"ansr"));
        let manager = NSAppleEventManager::sharedAppleEventManager();
        // `aeDesc` returns a `const AEDesc *`, and the dispatch takes two
        // of them and a reference constant: sent through `objc_msgSend`
        // itself, so no struct encoding is checked.
        type AeDesc = unsafe extern "C" fn(*const AnyObject, Sel) -> *const c_void;
        type Dispatch = unsafe extern "C" fn(
            *const AnyObject,
            Sel,
            *const c_void,
            *mut c_void,
            *mut c_void,
        ) -> i16;
        let send = objc2_06::ffi::objc_msgSend as *const ();
        // SAFETY: `objc_msgSend` called with each method's own signature;
        // the descriptors outlive the call, and the reply is this call's
        // own, as a reply the manager makes is its handler's to write.
        let error = unsafe {
            let ae_desc: AeDesc = std::mem::transmute(send);
            let dispatch: Dispatch = std::mem::transmute(send);
            let event = ae_desc(&raw const *event, sel!(aeDesc));
            let raw_reply = ae_desc(&raw const *reply, sel!(aeDesc)).cast_mut();
            let manager: &AnyObject = &manager;
            dispatch(
                manager,
                sel!(dispatchRawAppleEvent:withRawReply:handlerRefCon:),
                event,
                raw_reply,
                std::ptr::null_mut(),
            )
        };
        (error, has_error(&reply))
    }

    /// Write an error into `reply`, as a handler that refuses its event
    /// does.
    fn refuse(reply: &AnyObject) {
        // SAFETY: the descriptor's methods, with their signatures: an
        // `i32` in and a descriptor out; a descriptor and a keyword (a
        // `u32` code) in, nothing out.
        unsafe {
            let code: Retained<AnyObject> =
                msg_send![class!(NSAppleEventDescriptor), descriptorWithInt32: -128_i32];
            let () = msg_send![
                reply,
                setParamDescriptor: &*code,
                forKeyword: u32::from_be_bytes(*b"errn")
            ];
        }
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; the one method
        // writes into the reply it is given and keeps nothing.
        #[unsafe(super(NSObject))]
        #[name = "KuiTestRefuser"]
        struct Refuser;

        impl Refuser {
            /// An event handler that refuses its event.
            #[unsafe(method(refuseEvent:withReplyEvent:))]
            fn refuse_event(&self, _event: Option<&AnyObject>, reply: Option<&AnyObject>) {
                if let Some(reply) = reply {
                    refuse(reply);
                }
            }
        }
    );

    /// Dispatch `'aevt'`/`'kuiy'` to a handler that refuses it, as
    /// [`dispatch`] does the others.
    fn dispatch_refused() -> (i16, bool) {
        // SAFETY: `new` on an NSObject subclass with no ivars.
        let refuser: Retained<AnyObject> = unsafe { msg_send![Refuser::class(), new] };
        let manager = NSAppleEventManager::sharedAppleEventManager();
        let (class, id) = (u32::from_be_bytes(*b"aevt"), u32::from_be_bytes(*b"kuiy"));
        // SAFETY: the manager's methods with their signatures (a handler
        // whose method takes the event and the reply, `u32` codes); the
        // handler is removed before it drops.
        unsafe {
            let () = msg_send![
                &*manager,
                setEventHandler: &*refuser,
                andSelector: sel!(refuseEvent:withReplyEvent:),
                forEventClass: class,
                andEventID: id
            ];
        }
        let got = dispatch(b"kuiy");
        // SAFETY: as above.
        unsafe {
            let () = msg_send![&*manager, removeEventHandlerForEventClass: class, andEventID: id];
        }
        got
    }

    /// Whether `item` sends `action` up the responder chain (no target).
    fn sends(item: &NSMenuItem, action: Sel) -> bool {
        item.action() == Some(action) && item.target().is_none()
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        autoreleasepool(|_| one_at_a_time_and_no_menu(&app));
        println!("test quit_requests::one_at_a_time_and_no_menu ... ok");
        // winit's menu: an app menu whose last item quits; here with a
        // second Quit one submenu further down, and items that must stay:
        // Hide, and one sending `terminate:` to an object of its own (it
        // outlives the menus, which keep it unretained).
        let other = NSObject::new();
        let elsewhere: &AnyObject = &other;
        let hide = item(mtm, "Hide", sel!(hide:));
        let foreign = item(mtm, "Quit elsewhere", sel!(terminate:));
        // SAFETY: AppKit's setter; the item is never chosen.
        unsafe { foreign.setTarget(Some(elsewhere)) };
        let quit = item(mtm, "Quit", sel!(terminate:));
        let nested_quit = item(mtm, "Quit too", sel!(terminate:));
        let nested = menu(mtm, &[&nested_quit]);
        let app_menu = menu(mtm, &[&hide, &opening(mtm, &nested), &foreign, &quit]);
        let bar = menu(mtm, &[&opening(mtm, &app_menu)]);
        app.setMainMenu(Some(&bar));

        let calls = Arc::new(AtomicUsize::new(0));
        // A pool around the requests' life, as AppKit has around each
        // event.
        autoreleasepool(|_| {
            check(
                &app,
                [&app_menu, &nested],
                &calls,
                [&hide, &foreign, &quit, &nested_quit],
                elsewhere,
            );
        });
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        println!("test quit_requests::dropping_puts_the_menu_back_and_removes_the_handler ... ok");

        autoreleasepool(|_| changed_items_are_left(&quit, &nested_quit));
        println!("test quit_requests::changed_items_are_left ... ok");

        autoreleasepool(|_| a_callback_may_drop_its_requests(&app, &quit));
        println!("test quit_requests::a_callback_may_drop_its_requests ... ok");

        app.setMainMenu(None);
        println!("test result: ok. 6 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }

    /// With no main menu: no items, the quit event handled; a second
    /// install while one is live is refused and the first keeps the event;
    /// after the drop, requests can be installed again.
    fn one_at_a_time_and_no_menu(app: &NSApplication) {
        app.setMainMenu(None);
        let first = QuitRequests::install(|| {}).expect("installed on the main thread");
        assert_eq!(first.menu_items(), 0, "no menu, no items");
        assert_eq!(dispatch(b"quit"), (0, false), "the event is handled");
        assert!(
            QuitRequests::install(|| {}).is_none(),
            "a second install while one is live"
        );
        assert_eq!(dispatch(b"quit"), (0, false), "the first still has it");
        drop(first);
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the drop removed it");
        let again = QuitRequests::install(|| {});
        assert!(again.is_some(), "installed again after the drop");
    }

    /// Items whose action or target changed after the install are not
    /// put back on `terminate:` at the drop.
    fn changed_items_are_left(quit: &NSMenuItem, nested_quit: &NSMenuItem) {
        let requests = QuitRequests::install(|| {}).expect("installed");
        assert_eq!(requests.menu_items(), 2, "the anchor: both taken again");
        let other = NSObject::new();
        let other: &AnyObject = &other;
        // SAFETY: AppKit's setters; neither item is chosen while it sends
        // an action its target lacks.
        unsafe {
            quit.setTarget(Some(other));
            nested_quit.setAction(Some(sel!(hide:)));
        }
        drop(requests);
        let aimed = quit
            .target()
            .is_some_and(|aimed| std::ptr::eq(Retained::as_ptr(&aimed), other));
        assert!(aimed, "an item aimed elsewhere keeps its target");
        assert_ne!(quit.action(), Some(sel!(terminate:)));
        assert_eq!(
            nested_quit.action(),
            Some(sel!(hide:)),
            "a new action is kept"
        );
        // SAFETY: AppKit's setters, back to the menu winit makes.
        unsafe {
            for item in [quit, nested_quit] {
                item.setAction(Some(sel!(terminate:)));
                item.setTarget(None);
            }
        }
    }

    thread_local! {
        /// Requests a callback reaches without capturing them.
        static HELD: RefCell<Option<QuitRequests>> = const { RefCell::new(None) };
    }

    /// Set when the callback below is dropped.
    static FREED: AtomicBool = AtomicBool::new(false);

    /// Sets [`FREED`] when it drops.
    struct Freed;

    impl Drop for Freed {
        fn drop(&mut self) {
            FREED.store(true, Ordering::Relaxed);
        }
    }

    /// How the callback below is reached.
    #[derive(Clone, Copy, PartialEq)]
    enum Via {
        /// The quit event, with no main menu: nothing but the target holds
        /// the callback.
        EventAlone,
        /// The quit event, with the menu's Quit items taken.
        Event,
        /// The menu's Quit item, fired as AppKit fires it.
        Menu,
    }

    /// A callback that drops its own requests runs to its end, however it
    /// is reached, and is dropped as its call returns: no pool holds it.
    fn a_callback_may_drop_its_requests(app: &NSApplication, quit: &NSMenuItem) {
        // SAFETY: AppKit's getter, on the main thread; no menu changes meanwhile.
        let app_menu = unsafe { quit.menu() }.expect("the Quit item is in the app menu");
        let at = app_menu.indexOfItem(quit);
        let bar = app.mainMenu();
        for via in [Via::EventAlone, Via::Event, Via::Menu] {
            app.setMainMenu(if via == Via::EventAlone {
                None
            } else {
                bar.as_deref()
            });
            FREED.store(false, Ordering::Relaxed);
            let freed = Freed;
            let requests = QuitRequests::install(move || {
                // Held by the callback, so it drops with it.
                std::hint::black_box(&freed);
                HELD.with(|held| drop(held.borrow_mut().take()));
                assert!(
                    !FREED.load(Ordering::Relaxed),
                    "the callback was dropped while it ran"
                );
            })
            .expect("installed");
            HELD.with(|held| *held.borrow_mut() = Some(requests));
            autoreleasepool(|_| {
                if via == Via::Menu {
                    // No reference to the target is held here: AppKit
                    // reads the item's weak one as it fires it.
                    app_menu.performActionForItemAtIndex(at);
                } else {
                    assert_eq!(dispatch(b"quit"), (0, false), "handled");
                }
                assert!(
                    HELD.with(|held| held.borrow().is_none()),
                    "the callback dropped them"
                );
                assert!(
                    FREED.load(Ordering::Relaxed),
                    "dropped as its call returned, before the pool drains"
                );
            });
        }
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the handler is gone");
        assert!(sends(quit, sel!(terminate:)), "the Quit item is put back");
    }

    /// Whether `item` sends `terminate:` to `elsewhere`.
    fn quits_elsewhere(item: &NSMenuItem, elsewhere: &AnyObject) -> bool {
        item.action() == Some(sel!(terminate:))
            && item
                .target()
                .is_some_and(|aimed| std::ptr::eq(Retained::as_ptr(&aimed), elsewhere))
    }

    /// Install the requests over the app menu and its submenu, of `hide`,
    /// `foreign` (aimed at `elsewhere`), `quit` and `nested_quit`, drive
    /// them, and drop them.
    fn check(
        app: &NSApplication,
        menus: [&NSMenu; 2],
        calls: &Arc<AtomicUsize>,
        items: [&NSMenuItem; 4],
        elsewhere: &AnyObject,
    ) {
        let [app_menu, nested] = menus;
        let [hide, foreign, quit, nested_quit] = items;
        let counted = Arc::clone(calls);
        let requests = QuitRequests::install(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        })
        .expect("installed on the main thread");
        let count = || calls.load(Ordering::Relaxed);

        // The menu: both Quit items now send to the target, Hide does not.
        assert_eq!(
            requests.menu_items(),
            2,
            "both Quit items, the nested one too"
        );
        // AppKit enables an item whose target answers its action, and
        // disables one whose target does not (the control, in a menu of its
        // own).
        app_menu.update();
        nested.update();
        let mtm = MainThreadMarker::new().expect("the main thread");
        let lacking = item(mtm, "Lacking", sel!(kuiQuit:));
        // SAFETY: AppKit's setter; `elsewhere` outlives the item's menu,
        // and the item is never chosen.
        unsafe { lacking.setTarget(Some(elsewhere)) };
        let alone = menu(mtm, &[&lacking]);
        alone.update();
        assert!(!lacking.isEnabled(), "the control: a target that lacks it");
        for quit in [quit, nested_quit] {
            assert!(quit.isEnabled(), "a Quit item is enabled");
            assert!(quit.target().is_some(), "a Quit item has the target");
            assert_ne!(quit.action(), Some(sel!(terminate:)));
            let before = count();
            let action = quit.action().expect("an action");
            let target = quit.target();
            let sender: &AnyObject = quit;
            // SAFETY: the item's own action, to its own target, from it,
            // as AppKit sends it when the item is chosen.
            let sent = unsafe { app.sendAction_to_from(action, target.as_deref(), Some(sender)) };
            assert!(sent, "the action was sent");
            assert_eq!(count(), before + 1, "a Quit item calls back once");
        }
        assert!(
            sends(hide, sel!(hide:)),
            "the control: Hide keeps its action"
        );
        assert!(
            quits_elsewhere(foreign, elsewhere),
            "an item aimed at another object is that object's"
        );
        println!("test quit_requests::the_menu_s_quit_items_call_back ... ok");

        // The quit Apple Event: handled, with no error in the reply (a
        // logout reads one as the app refusing), once.
        let before = count();
        assert_eq!(dispatch(b"quit"), (0, false), "the quit event is handled");
        assert_eq!(count(), before + 1);
        // The controls: the reply check sees an error a handler writes, and
        // an event of another id is not the target's.
        assert_eq!(dispatch_refused(), (0, true), "a refusal is seen");
        assert_eq!(dispatch(b"kuix"), (NOT_HANDLED, false));
        assert_eq!(count(), before + 1);
        println!("test quit_requests::the_quit_event_calls_back ... ok");

        // Dropped: the items quit through AppKit again, the event has no
        // handler, and the callback is gone.
        drop(requests);
        assert!(sends(quit, sel!(terminate:)), "the Quit item is put back");
        assert!(sends(nested_quit, sel!(terminate:)));
        assert!(sends(hide, sel!(hide:)));
        assert!(quits_elsewhere(foreign, elsewhere));
        let before = count();
        assert_eq!(dispatch(b"quit").0, NOT_HANDLED, "the handler is removed");
        assert_eq!(count(), before);
    }
}
