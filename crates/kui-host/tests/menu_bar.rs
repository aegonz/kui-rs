//! The bar an app declares becomes the application's menus.
//!
//! AppKit's menus are main-thread objects, so this test runs without the
//! test harness (`harness = false`): `main` is the process's main thread.
//! It makes the shared application but never runs it and opens no window.
//! It checks, through `MenuBar`'s public API and AppKit's:
//! - every item's title, action, key equivalent and modifiers, tag and
//!   target, in the bar's order; the Window and Services menus are the
//!   application's; window tabbing is off;
//! - key-downs reach their actions as AppKit's menus send them: Cmd-Z
//!   `undo:`, Shift-Cmd-Z `redo:` and not `undo:`, Cmd-C `copy:`, each of
//!   the app's chords (a character, a named key, a function key)
//!   `kuiCommand:` from its item, with its tag, and Cmd-Q the quit
//!   callback; an unbound chord is left to the window;
//! - an item its receiver refuses, or that no responder answers, is
//!   greyed, and the menu still takes its chord and runs nothing: the
//!   chord never reaches the window as a key;
//! - dropping the bar leaves the application no main menu, clears Quit's
//!   target and drops the quit requests, and a bar built again is the
//!   application's, its Window and Services menus too.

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
    use std::cell::{Cell, RefCell};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use kui_host::app::menu::{MenuBar, command, tag};
    use kui_host::app::quit::QuitRequests;
    use kui_types::{CommandId, Item, Menu, Modifiers, NamedKey, check_bar};
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2_06::{ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit_03::{
        NSApplication, NSApplicationDelegate, NSEvent, NSEventModifierFlags as Flags, NSEventType,
        NSMenu, NSMenuItem, NSWindow,
    };
    use objc2_foundation_03::{NSObject, NSPoint, NSProcessInfo, NSString};

    const PRIMARY: Modifiers = Modifiers::PRIMARY;
    const SETTINGS: CommandId = CommandId(0);
    const EXPORT: CommandId = CommandId(7);
    const SEND: CommandId = CommandId(8);
    const GRID: CommandId = CommandId(9);

    /// An app's bar: an item in the app menu, a File menu before Edit, and
    /// a View menu between Edit and Window.
    const BAR: &[Menu] = &[
        Menu::app(&[Item::new("Settings…", SETTINGS).key(',', PRIMARY)]),
        Menu::new(
            "File",
            &[
                Item::new("Export", EXPORT).key('e', PRIMARY.with(Modifiers::SHIFT)),
                Item::SEPARATOR,
                Item::new("Send", SEND).named(NamedKey::Enter, PRIMARY),
            ],
        ),
        Menu::Edit,
        Menu::new(
            "View",
            &[Item::new("Show Grid", GRID)
                .function(5, PRIMARY.with(Modifiers::ALT))
                .checkable()],
        ),
        Menu::Window,
    ];

    thread_local! {
        /// The actions the receiver ran: each one's selector and its
        /// sender's tag (-1 for a sender that is not a menu item).
        static RAN: RefCell<Vec<(&'static str, isize)>> = const { RefCell::new(Vec::new()) };
        /// What the receiver answers `validateMenuItem:`.
        static VALID: Cell<bool> = const { Cell::new(true) };
        /// The last key event's time: each event gets its own, as typed
        /// ones do.
        static TIME: Cell<f64> = const { Cell::new(0.0) };
    }

    /// Note that the receiver ran `action` for `sender`.
    fn record(action: &'static str, sender: Option<&AnyObject>) {
        let tag = sender
            .and_then(AnyObject::downcast_ref::<NSMenuItem>)
            .map_or(-1, NSMenuItem::tag);
        RAN.with(|ran| ran.borrow_mut().push((action, tag)));
    }

    /// What the receiver ran since the last call.
    fn ran() -> Vec<(&'static str, isize)> {
        RAN.with(|ran| std::mem::take(&mut *ran.borrow_mut()))
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements. The methods
        // note what they are sent and keep nothing.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "KuiTestMenuReceiver"]
        struct Receiver;

        unsafe impl NSObjectProtocol for Receiver {}

        unsafe impl NSApplicationDelegate for Receiver {}

        impl Receiver {
            #[unsafe(method(undo:))]
            fn undo(&self, sender: Option<&AnyObject>) {
                record("undo:", sender);
            }

            #[unsafe(method(redo:))]
            fn redo(&self, sender: Option<&AnyObject>) {
                record("redo:", sender);
            }

            #[unsafe(method(copy:))]
            fn copy(&self, sender: Option<&AnyObject>) {
                record("copy:", sender);
            }

            #[unsafe(method(kuiCommand:))]
            fn command(&self, sender: Option<&AnyObject>) {
                record("kuiCommand:", sender);
            }

            #[unsafe(method(validateMenuItem:))]
            fn validate(&self, _item: &NSMenuItem) -> bool {
                VALID.get()
            }
        }
    );

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        assert!(
            check_bar(BAR).is_ok(),
            "the anchor: the bar keeps the rules"
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let quit = QuitRequests::install(move || {
            counted.fetch_add(1, Ordering::Relaxed);
        })
        .expect("installed on the main thread");
        // The control for tabbing: on before the bar.
        NSWindow::setAllowsAutomaticWindowTabbing(true, mtm);
        let bar = MenuBar::install(BAR, quit);
        let main = app.mainMenu().expect("the bar is the main menu");

        autoreleasepool(|_| the_bar_is_built_in_order(&app, &main));
        assert!(!NSWindow::allowsAutomaticWindowTabbing(mtm), "tabbing off");
        println!("test menu_bar::the_bar_is_built_in_order ... ok");

        // SAFETY: `new` on an NSObject subclass with no ivars, on the main
        // thread.
        let receiver: Retained<Receiver> = unsafe { msg_send![mtm.alloc::<Receiver>(), init] };
        // The delegate is the responder chain's last stop: with no window,
        // every action with no target reaches it. AppKit keeps it weakly;
        // it is removed before it drops.
        app.setDelegate(Some(ProtocolObject::from_ref(&*receiver)));
        autoreleasepool(|_| chords_reach_their_actions(&main, &calls));
        println!("test menu_bar::chords_reach_their_actions ... ok");
        app.setDelegate(None);
        drop(receiver);
        autoreleasepool(|_| items_with_no_responder_are_greyed(&main));
        println!("test menu_bar::items_with_no_responder_are_greyed ... ok");

        let quit_item = item(&submenu(&main, 0), 10);
        drop(main);
        drop(bar);
        dropping_the_bar_clears_the_menus(&app, &quit_item);
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        println!("test menu_bar::dropping_the_bar_clears_the_menus ... ok");
        println!("test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
    }

    /// The `at`th item of `menu`.
    fn item(menu: &NSMenu, at: isize) -> Retained<NSMenuItem> {
        menu.itemAtIndex(at).expect("an item there")
    }

    /// The submenu the `at`th item of the bar opens.
    fn submenu(main: &NSMenu, at: isize) -> Retained<NSMenu> {
        item(main, at).submenu().expect("a menu of the bar")
    }

    /// `flags` as the menus show them.
    fn modifiers(flags: Flags) -> String {
        [
            (Flags::Control, "ctrl+"),
            (Flags::Option, "opt+"),
            (Flags::Shift, "shift+"),
            (Flags::Command, "cmd+"),
        ]
        .into_iter()
        .filter(|&(flag, _)| flags.contains(flag))
        .map(|(_, name)| name)
        .collect()
    }

    /// Each of `menu`'s items: its title, action, key equivalent with its
    /// modifiers, tag, and whether it has a target; `---` for a separator.
    fn described(menu: &NSMenu) -> Vec<String> {
        (0..menu.numberOfItems())
            .map(|at| {
                let item = item(menu, at);
                if item.isSeparatorItem() {
                    return "---".to_owned();
                }
                let action = item
                    .action()
                    .map_or("-", |action| action.name().to_str().expect("UTF-8"));
                let key = item.keyEquivalent().to_string();
                let key = if key.is_empty() {
                    String::new()
                } else {
                    format!("{}{key:?}", modifiers(item.keyEquivalentModifierMask()))
                };
                let aimed = if item.target().is_some() { " ->" } else { "" };
                format!(
                    "{} | {action} | {key} | {}{aimed}",
                    item.title(),
                    item.tag()
                )
            })
            .collect()
    }

    /// Every item in order, each submenu titled as its item, and the
    /// application's Window and Services menus the bar's.
    fn the_bar_is_built_in_order(app: &NSApplication, main: &NSMenu) {
        let name = NSProcessInfo::processInfo().processName().to_string();
        let titles: Vec<String> = (0..main.numberOfItems())
            .map(|at| item(main, at).title().to_string())
            .collect();
        assert_eq!(titles, [&*name, "File", "Edit", "View", "Window"]);
        for at in 0..main.numberOfItems() {
            assert_eq!(
                submenu(main, at).title().to_string(),
                titles[usize::try_from(at).expect("small")],
                "AppKit finds the Edit and Window menus by their titles"
            );
        }
        let expected: [&[String]; 5] = [
            &[
                format!("About {name} | orderFrontStandardAboutPanel: |  | 0"),
                "---".to_owned(),
                format!("Settings… | kuiCommand: | cmd+\",\" | {}", tag(SETTINGS)),
                "---".to_owned(),
                // AppKit aims an item that opens a submenu at the submenu.
                "Services | submenuAction: |  | 0 ->".to_owned(),
                "---".to_owned(),
                format!("Hide {name} | hide: | cmd+\"h\" | 0"),
                "Hide Others | hideOtherApplications: | opt+cmd+\"h\" | 0".to_owned(),
                "Show All | unhideAllApplications: |  | 0".to_owned(),
                "---".to_owned(),
                format!("Quit {name} | kuiQuit: | cmd+\"q\" | 0 ->"),
            ],
            &[
                // AppKit reads Shift from a letter's case.
                format!("Export | kuiCommand: | cmd+\"E\" | {}", tag(EXPORT)),
                "---".to_owned(),
                format!("Send | kuiCommand: | cmd+\"\\r\" | {}", tag(SEND)),
            ],
            &[
                "Undo | undo: | cmd+\"z\" | 0".to_owned(),
                "Redo | redo: | cmd+\"Z\" | 0".to_owned(),
                "---".to_owned(),
                "Cut | cut: | cmd+\"x\" | 0".to_owned(),
                "Copy | copy: | cmd+\"c\" | 0".to_owned(),
                "Paste | paste: | cmd+\"v\" | 0".to_owned(),
                "Select All | selectAll: | cmd+\"a\" | 0".to_owned(),
            ],
            &[format!(
                "Show Grid | kuiCommand: | opt+cmd+\"\\u{{f708}}\" | {}",
                tag(GRID)
            )],
            &[
                "Minimize | performMiniaturize: | cmd+\"m\" | 0".to_owned(),
                "Zoom | performZoom: |  | 0".to_owned(),
                "Close | performClose: | cmd+\"w\" | 0".to_owned(),
                "---".to_owned(),
                "Bring All to Front | arrangeInFront: |  | 0".to_owned(),
            ],
        ];
        for (at, expected) in (0..).zip(expected) {
            let items = described(&submenu(main, at));
            // AppKit may add its own items after the bar's (Dictation and
            // Emoji & Symbols to Edit, the window list to Window).
            assert_eq!(&items[..expected.len().min(items.len())], expected, "{at}");
            if items.len() > expected.len() {
                println!(
                    "  AppKit added to menu {at}: {:?}",
                    &items[expected.len()..]
                );
            }
        }
        // The tags name their items.
        assert_eq!(command(item(&submenu(main, 0), 2).tag()), Some(SETTINGS));
        assert_eq!(command(item(&submenu(main, 3), 0).tag()), Some(GRID));
        let same = |a: Option<Retained<NSMenu>>, b: &NSMenu| {
            a.is_some_and(|a| std::ptr::eq(Retained::as_ptr(&a), b))
        };
        assert!(
            same(app.windowsMenu(), &submenu(main, 4)),
            "the Window menu"
        );
        let services = item(&submenu(main, 0), 4).submenu().expect("a submenu");
        assert!(same(app.servicesMenu(), &services), "the Services menu");
        // The Quit item's target takes the quit action.
        let quit = item(&submenu(main, 0), 10);
        let target = quit.target().expect("the quit target");
        // SAFETY: NSObject's method, with its signature: a selector in, a
        // `BOOL` out.
        let answers: bool = unsafe { msg_send![&*target, respondsToSelector: sel!(kuiQuit:)] };
        assert!(answers, "the target takes the quit action");
    }

    /// A key-down typing `characters` with `flags`, as AppKit makes one, a
    /// second after the last.
    fn key(characters: &str, flags: Flags, code: u16) -> Retained<NSEvent> {
        let characters = NSString::from_str(characters);
        let time = TIME.get() + 1.0;
        TIME.set(time);
        // SAFETY: NSEvent's class method, with its signature: the event's
        // type, a point, its modifiers, a time, a window number, an unused
        // context (nil), its characters with and without the modifiers
        // (the same here), whether it repeats and its key code.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: NSEventType::KeyDown,
                location: NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: time,
                windowNumber: 0_isize,
                context: None::<&AnyObject>,
                characters: &*characters,
                charactersIgnoringModifiers: &*characters,
                isARepeat: false,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    /// Each chord reaches its own action, once; one no item holds reaches
    /// none; an item its receiver refuses leaves its chord to the window.
    fn chords_reach_their_actions(main: &NSMenu, calls: &AtomicUsize) {
        let cmd = Flags::Command;
        let chords = [
            ("z", cmd, 6, ("undo:", 0)),
            ("Z", cmd | Flags::Shift, 6, ("redo:", 0)),
            ("c", cmd, 8, ("copy:", 0)),
            (",", cmd, 43, ("kuiCommand:", tag(SETTINGS))),
            ("E", cmd | Flags::Shift, 14, ("kuiCommand:", tag(EXPORT))),
            ("\r", cmd, 36, ("kuiCommand:", tag(SEND))),
            (
                "\u{F708}",
                cmd | Flags::Option | Flags::Function,
                96,
                ("kuiCommand:", tag(GRID)),
            ),
        ];
        for (characters, flags, code, action) in chords {
            let taken = main.performKeyEquivalent(&key(characters, flags, code));
            assert!(taken, "{characters:?} is taken");
            assert_eq!(ran(), [action], "{characters:?}");
        }
        assert!(!main.performKeyEquivalent(&key("k", cmd, 40)), "unbound");
        assert!(ran().is_empty(), "the control: nothing ran");
        // A greyed item still takes its chord: it never reaches the window.
        VALID.set(false);
        for (characters, code) in [("c", 8), (",", 43)] {
            let taken = main.performKeyEquivalent(&key(characters, cmd, code));
            assert!(taken, "{characters:?}: a refused item takes its chord");
        }
        assert!(ran().is_empty(), "a refused item runs nothing");
        VALID.set(true);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(main.performKeyEquivalent(&key("q", cmd, 12)), "Quit");
        assert_eq!(calls.load(Ordering::Relaxed), 1, "Cmd-Q calls back once");
        assert!(ran().is_empty(), "Quit goes to its target only");
    }

    /// With no responder for its action, an item is greyed, and its chord
    /// is taken and runs nothing; the application's own actions stay
    /// enabled.
    fn items_with_no_responder_are_greyed(main: &NSMenu) {
        let (app_menu, edit) = (submenu(main, 0), submenu(main, 2));
        app_menu.update();
        edit.update();
        assert!(!item(&edit, 0).isEnabled(), "Undo, with no responder");
        assert!(!item(&app_menu, 2).isEnabled(), "Settings…, with none");
        assert!(item(&app_menu, 0).isEnabled(), "the control: About");
        assert!(item(&app_menu, 10).isEnabled(), "Quit, on its target");
        let copy = key("c", Flags::Command, 8);
        assert!(main.performKeyEquivalent(&copy), "Cmd-C is still taken");
        assert!(ran().is_empty(), "and runs nothing");
    }

    /// Dropped, the bar leaves no main menu, its Quit sends nothing, and
    /// its quit requests are gone; a bar built again is the application's,
    /// its Window and Services menus too (AppKit keeps the last ones it was
    /// given until then).
    fn dropping_the_bar_clears_the_menus(app: &NSApplication, quit_item: &NSMenuItem) {
        assert!(app.mainMenu().is_none(), "no main menu");
        assert!(quit_item.target().is_none() && quit_item.action().is_none());
        let old_window = app.windowsMenu();
        let quit = QuitRequests::install(|| {}).expect("the bar's requests are gone");
        let again = MenuBar::install(BAR, quit);
        let main = app.mainMenu().expect("built again");
        let same = |a: Option<Retained<NSMenu>>, b: &NSMenu| {
            a.is_some_and(|a| std::ptr::eq(Retained::as_ptr(&a), b))
        };
        let window = submenu(&main, 4);
        assert!(same(app.windowsMenu(), &window), "the new Window menu");
        assert!(!same(old_window, &window), "the control: not the old one");
        let services = item(&submenu(&main, 0), 4).submenu().expect("a submenu");
        assert!(same(app.servicesMenu(), &services), "the new Services menu");
        drop((main, window, services));
        drop(again);
        assert!(app.mainMenu().is_none());
    }
}
