//! A2: the OS's quit requests reach the app's callback, on the main thread.
//!
//! AppKit's menus are main-thread objects, so this test runs without the
//! test harness (`harness = false`): `main` is the process's main thread.
//! It makes the shared application but never runs it and opens no window.
//! It checks, through `QuitRequests`' public API:
//! - the menu's Quit items (every item whose action is `terminate:`, in a
//!   submenu too) send their action to the requests' target, and other
//!   items keep theirs;
//! - a quit Apple Event dispatched through Foundation's manager reaches the
//!   callback, and an event of another id does not;
//! - dropping the requests puts the items back on `terminate:` and removes
//!   the handler.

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
    use std::ffi::c_void;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kui_host::app::quit::QuitRequests;
    use objc2_06::rc::Retained;
    use objc2_06::rc::autoreleasepool;
    use objc2_06::runtime::{AnyClass, AnyObject, Sel};
    use objc2_06::{MainThreadMarker, class, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation_03::{NSAppleEventManager, NSString};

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

    /// Dispatch an `'aevt'` event of `id` to this process's handlers, as
    /// AppKit does for an event it receives. The manager's error.
    fn dispatch(id: &[u8; 4]) -> i16 {
        let descriptor: &AnyClass = class!(NSAppleEventDescriptor);
        // SAFETY: Foundation's class methods, with their signatures:
        // `AEEventClass` and `AEEventID` are `u32` codes, `AEReturnID` an
        // `i16` (-1, kAutoGenerateReturnID) and `AETransactionID` an `i32`
        // (0, kAnyTransactionID).
        let (event, reply): (Retained<AnyObject>, Retained<AnyObject>) = unsafe {
            let target: Retained<AnyObject> = msg_send![descriptor, currentProcessDescriptor];
            let event = msg_send![
                descriptor,
                appleEventWithEventClass: u32::from_be_bytes(*b"aevt"),
                eventID: u32::from_be_bytes(*id),
                targetDescriptor: &*target,
                returnID: -1_i16,
                transactionID: 0_i32
            ];
            (event, msg_send![descriptor, nullDescriptor])
        };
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
        // the descriptors outlive the call.
        unsafe {
            let ae_desc: AeDesc = std::mem::transmute(send);
            let dispatch: Dispatch = std::mem::transmute(send);
            let event = ae_desc(&raw const *event, sel!(aeDesc));
            let reply = ae_desc(&raw const *reply, sel!(aeDesc)).cast_mut();
            let manager: &AnyObject = &manager;
            dispatch(
                manager,
                sel!(dispatchRawAppleEvent:withRawReply:handlerRefCon:),
                event,
                reply,
                std::ptr::null_mut(),
            )
        }
    }

    /// Whether `item` sends `action` up the responder chain (no target).
    fn sends(item: &NSMenuItem, action: Sel) -> bool {
        item.action() == Some(action) && item.target().is_none()
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        // winit's menu: an app menu whose last item quits; here with a
        // second Quit one submenu further down, and an item that must stay.
        let hide = item(mtm, "Hide", sel!(hide:));
        let quit = item(mtm, "Quit", sel!(terminate:));
        let nested_quit = item(mtm, "Quit too", sel!(terminate:));
        let nested = menu(mtm, &[&nested_quit]);
        let app_menu = menu(mtm, &[&hide, &opening(mtm, &nested), &quit]);
        let bar = menu(mtm, &[&opening(mtm, &app_menu)]);
        app.setMainMenu(Some(&bar));

        let calls = Arc::new(AtomicUsize::new(0));
        // A pool around the requests' life, so no autoreleased reference to
        // the target outlives the drop checked below.
        autoreleasepool(|_| check(&app, &calls, [&hide, &quit, &nested_quit]));
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        println!("test quit_requests::dropping_puts_the_menu_and_the_event_back ... ok");

        app.setMainMenu(None);
        println!("test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }

    /// Install the requests over the menu of `hide`, `quit` and
    /// `nested_quit`, drive them, and drop them.
    fn check(app: &NSApplication, calls: &Arc<AtomicUsize>, items: [&NSMenuItem; 3]) {
        let [hide, quit, nested_quit] = items;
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
        for quit in [quit, nested_quit] {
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
        println!("test quit_requests::the_menu_s_quit_items_call_back ... ok");

        // The quit Apple Event: handled, with no error, once.
        let before = count();
        assert_eq!(dispatch(b"quit"), 0, "the quit event is handled");
        assert_eq!(count(), before + 1);
        // The control: an event of another id is not the target's.
        assert_eq!(dispatch(b"kuix"), NOT_HANDLED);
        assert_eq!(count(), before + 1);
        println!("test quit_requests::the_quit_event_calls_back ... ok");

        // Dropped: the items quit through AppKit again, the event has no
        // handler, and the callback is gone.
        drop(requests);
        assert!(sends(quit, sel!(terminate:)), "the Quit item is put back");
        assert!(sends(nested_quit, sel!(terminate:)));
        assert!(sends(hide, sel!(hide:)));
        let before = count();
        assert_eq!(dispatch(b"quit"), NOT_HANDLED, "the handler is removed");
        assert_eq!(count(), before);
    }
}
