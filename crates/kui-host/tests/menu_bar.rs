//! The bar an app declares becomes the application's menus.
//!
//! AppKit's menus are main-thread objects, so this test runs without the
//! test harness (`harness = false`): `main` is the process's main thread.
//! It makes the shared application but never runs it and opens no window.
//! It checks, through `MenuBar`'s public API and AppKit's:
//! - how AppKit matches a key, which the host's spelling rests on: a
//!   character key by the character it types with Shift, Shift left out
//!   (`z` with the Shift mask takes Cmd-Z, not Shift-Cmd-Z), and a typed
//!   Delete key, which carries `NSDeleteCharacter`, by its key code: it
//!   reaches an item spelled `NSBackspaceCharacter`, never one spelled
//!   `NSDeleteCharacter`, and keeps Shift. A Delete key is typed here as
//!   AppKit makes one from a `CGEvent`, as the window server's are; one
//!   made by hand with U+007F's characters matches the other way, and the
//!   A4 R2-1 window proof (2026-11-28) shows a typed one does not;
//! - every item's title, action, key equivalent and modifiers, tag and
//!   target, in the bar's order; an item's hint shows after its title,
//!   "Bold (B)", with no key equivalent; a tag names its item's places
//!   among the gated and checkable items; the Window and Services menus are
//!   the application's; window tabbing is off;
//! - key-downs, with the characters the window server gives them, reach
//!   their actions as AppKit's menus send them: Cmd-Z `undo:`, Shift-Cmd-Z
//!   `redo:` and not `undo:`, Cmd-C `copy:`, each of the app's chords (a
//!   character, named keys, a function key) `kuiCommand:` from its item,
//!   with its tag, Enter with Shift too, and Cmd-Q the quit callback; an
//!   unbound chord is left to the window, and so is a function key's or
//!   the Delete key's chord with Shift added;
//! - an item its receiver refuses, or that no responder answers, is
//!   greyed and runs nothing. The menu takes a key made by hand with the
//!   chord's characters, and passes by a key AppKit makes from a
//!   `CGEvent` (a character key, the Delete key), which would go on to the
//!   window; which of the two a typed chord does is a window run's to
//!   show;
//! - dropping the bar leaves the application no main menu, clears Quit's
//!   target and drops the quit requests; AppKit keeps the last Window menu
//!   and its first Services menu, and a bar built again is the
//!   application's, its Window menu too, and reuses that Services menu,
//!   taking it from another menu's item that still holds it.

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

    use kui_host::app::menu::{ItemTag, MenuBar};
    use kui_host::app::quit::QuitRequests;
    use kui_types::{CheckedBar, CommandId, Item, Menu, Modifiers, NamedKey, assert_bar};
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, NSObjectProtocol, ProtocolObject};
    use objc2_06::{ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit_03::{
        NSApplication, NSApplicationDelegate, NSEvent, NSEventModifierFlags as Flags, NSEventType,
        NSMenu, NSMenuItem, NSWindow,
    };
    use objc2_core_graphics_03::{CGEvent, CGEventFlags};
    use objc2_foundation_03::{NSObject, NSPoint, NSProcessInfo, NSString};

    const PRIMARY: Modifiers = Modifiers::PRIMARY;
    const SETTINGS: CommandId = CommandId(0);
    const EXPORT: CommandId = CommandId(7);
    const SEND: CommandId = CommandId(8);
    const GRID: CommandId = CommandId(9);
    const REMOVE: CommandId = CommandId(10);
    const BOLD: CommandId = CommandId(11);

    /// An app's bar: an item in the app menu, a File menu before Edit, and
    /// a View menu between Edit and Window. The anchor: it keeps the rules.
    const BAR: CheckedBar = assert_bar(&[
        Menu::app(&[Item::new("Settings…", SETTINGS).key(',', PRIMARY)]),
        Menu::new(
            "File",
            &[
                Item::new("Export", EXPORT).key('e', PRIMARY.with(Modifiers::SHIFT)),
                Item::SEPARATOR,
                Item::new("Send", SEND).named(NamedKey::Enter, PRIMARY),
                Item::new("Remove", REMOVE).named(NamedKey::Backspace, PRIMARY),
            ],
        ),
        Menu::Edit,
        Menu::new(
            "View",
            &[
                Item::new("Show Grid", GRID)
                    .function(6, PRIMARY.with(Modifiers::ALT))
                    .checkable(),
                Item::new("Bold", BOLD).hint("B").gated(),
            ],
        ),
        Menu::Window,
    ]);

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
        autoreleasepool(|_| appkit_reads_shift_from_the_character(mtm, &app));
        println!("test menu_bar::appkit_reads_shift_from_the_character ... ok");
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        let quit = QuitRequests::install(move |_| {
            counted.fetch_add(1, Ordering::Relaxed);
        })
        .expect("installed on the main thread");
        // The control for tabbing: on before the bar.
        NSWindow::setAllowsAutomaticWindowTabbing(true, mtm);
        let bar = MenuBar::install(&BAR, quit);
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
        let first_services = app.servicesMenu().expect("the bar's Services menu");
        drop(main);
        drop(bar);
        dropping_the_bar_clears_the_menus(mtm, &app, &quit_item, &first_services);
        assert_eq!(Arc::strong_count(&calls), 1, "the callback was dropped");
        println!("test menu_bar::dropping_the_bar_clears_the_menus ... ok");
        println!("test result: ok. 5 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out");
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

    /// The tag the bar gives its item `id` ([`ItemTag`]).
    fn tag(id: CommandId) -> isize {
        ItemTag::of(id, BAR.index()).tag()
    }

    /// The command a tag names.
    fn command(tag: isize) -> Option<CommandId> {
        ItemTag::from_tag(tag).map(|tag| tag.id)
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
                format!("Remove | kuiCommand: | cmd+\"\\u{{8}}\" | {}", tag(REMOVE)),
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
            &[
                format!(
                    "Show Grid | kuiCommand: | opt+cmd+\"\\u{{f709}}\" | {}",
                    tag(GRID)
                ),
                // A hint is shown, never a key equivalent.
                format!("Bold (B) | kuiCommand: |  | {}", tag(BOLD)),
            ],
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
        // And their places: Show Grid the first checkable item, Bold the
        // first gated one.
        let places = |at| {
            let tag = ItemTag::from_tag(item(&submenu(main, 3), at).tag()).expect("a tag");
            (tag.gated, tag.checkable)
        };
        assert_eq!(places(0), (None, Some(0)));
        assert_eq!(places(1), (Some(0), None));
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

    /// A key-down with `flags` that types `characters`, and `shifted` with
    /// Shift applied, as the window server makes one on a US layout
    /// (Shift-Cmd-Z types `z`, and `Z` with Shift), a second after the
    /// last. AppKit matches such a key by its characters, as it does a
    /// typed one for every key but Delete ([`typed`]).
    fn key(characters: &str, shifted: &str, flags: Flags, code: u16) -> Retained<NSEvent> {
        let (characters, shifted) = (NSString::from_str(characters), NSString::from_str(shifted));
        let time = TIME.get() + 1.0;
        TIME.set(time);
        // SAFETY: NSEvent's class method, with its signature: the event's
        // type, a point, its modifiers, a time, a window number, an unused
        // context (nil), its characters with and without the modifiers,
        // whether it repeats and its key code.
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
                charactersIgnoringModifiers: &*shifted,
                isARepeat: false,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    /// The key-down the key with `code` makes with `flags`, as AppKit makes
    /// one from the window server's `CGEvent`: its characters are the
    /// keyboard layout's, so a check spells its item from them for a
    /// character key, and AppKit reads the key code too, which it needs for
    /// the Delete key (code 51, U+007F) and Forward Delete (117, U+F728).
    /// Each check makes its own: one a menu has passed by may keep missing.
    fn typed(code: u16, flags: CGEventFlags) -> Retained<NSEvent> {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("a key event");
        CGEvent::set_flags(Some(&event), flags);
        NSEvent::eventWithCGEvent(&event).expect("AppKit's key event")
    }

    /// Each chord reaches its own action, once, typed as the window server
    /// types it: Enter leaves Shift out, a function key and the Delete key
    /// keep it. One no item holds reaches none; an item its receiver
    /// refuses runs nothing, and takes a key made by hand but not a typed
    /// Delete key.
    fn chords_reach_their_actions(main: &NSMenu, calls: &AtomicUsize) {
        let cmd = Flags::Command;
        let shift = cmd | Flags::Shift;
        let f6 = cmd | Flags::Option | Flags::Function;
        let chords = [
            ("z", "z", cmd, 6, ("undo:", 0)),
            ("z", "Z", shift, 6, ("redo:", 0)),
            ("c", "c", cmd, 8, ("copy:", 0)),
            (",", ",", cmd, 43, ("kuiCommand:", tag(SETTINGS))),
            ("e", "E", shift, 14, ("kuiCommand:", tag(EXPORT))),
            ("\r", "\r", cmd, 36, ("kuiCommand:", tag(SEND))),
            // Shift left out: Cmd-Return takes Shift-Cmd-Return too.
            ("\r", "\r", shift, 36, ("kuiCommand:", tag(SEND))),
            ("\u{F709}", "\u{F709}", f6, 97, ("kuiCommand:", tag(GRID))),
        ];
        for (characters, shifted, flags, code, action) in chords {
            let taken = main.performKeyEquivalent(&key(characters, shifted, flags, code));
            let typed = format!("{}{shifted:?}", modifiers(flags));
            assert!(taken, "{typed} is taken");
            assert_eq!(ran(), [action], "{typed}");
        }
        // The Delete key, typed: Remove, spelled `NSBackspaceCharacter`,
        // takes Cmd-Delete, and Shift is kept.
        let delete = typed(51, CGEventFlags::MaskCommand);
        assert!(main.performKeyEquivalent(&delete), "Cmd-Delete is taken");
        assert_eq!(ran(), [("kuiCommand:", tag(REMOVE))], "by Remove");
        let shift_delete = typed(51, CGEventFlags::MaskCommand | CGEventFlags::MaskShift);
        assert!(
            !main.performKeyEquivalent(&shift_delete),
            "Shift-Cmd-Delete is unbound"
        );
        let unbound = [
            ("k", "k", cmd, 40),
            // Export is Shift-Cmd-E alone.
            ("e", "e", cmd, 14),
            // A function key keeps Shift: Show Grid is not Shift's.
            ("\u{F709}", "\u{F709}", f6 | Flags::Shift, 97),
        ];
        for (characters, shifted, flags, code) in unbound {
            let taken = main.performKeyEquivalent(&key(characters, shifted, flags, code));
            assert!(!taken, "{}{shifted:?} is unbound", modifiers(flags));
        }
        assert!(ran().is_empty(), "the control: nothing ran");
        // A refused item takes a key made by hand with its chord's
        // characters, and runs nothing.
        VALID.set(false);
        for (characters, code) in [("c", 8), (",", 43)] {
            let taken = main.performKeyEquivalent(&key(characters, characters, cmd, code));
            assert!(taken, "{characters:?}: a refused item takes its chord");
        }
        assert!(ran().is_empty(), "a refused item runs nothing");
        // A refused Remove takes no typed Cmd-Delete, as a greyed item takes
        // no typed key (`appkit_reads_shift_from_the_character`): the menu
        // leaves it for the window's key handling.
        assert!(
            !main.performKeyEquivalent(&typed(51, CGEventFlags::MaskCommand)),
            "a refused Remove takes no typed Cmd-Delete"
        );
        assert!(ran().is_empty(), "nor runs anything");
        VALID.set(true);
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert!(main.performKeyEquivalent(&key("q", "q", cmd, 12)), "Quit");
        assert_eq!(calls.load(Ordering::Relaxed), 1, "Cmd-Q calls back once");
        assert!(ran().is_empty(), "Quit goes to its target only");
    }

    /// Whether a main menu of one item, `equivalent` with `mask`, takes
    /// `event`: an item greyed, or with `receiver`, one that runs when it is
    /// taken, unless the receiver refuses it ([`VALID`]).
    fn one_item_takes(
        mtm: MainThreadMarker,
        app: &NSApplication,
        (equivalent, mask): (&str, Flags),
        receiver: Option<&Receiver>,
        event: &NSEvent,
    ) -> bool {
        let action = if receiver.is_some() {
            sel!(kuiCommand:)
        } else {
            sel!(probe:)
        };
        // SAFETY: AppKit's initializer: a title, an action taking a sender
        // (with no target the item is greyed, and still takes a chord
        // matched by its characters) and a key equivalent, all non-nil.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str("Probe"),
                Some(action),
                &NSString::from_str(equivalent),
            )
        };
        item.setKeyEquivalentModifierMask(mask);
        // SAFETY: an item's target is weak, so the item never holds
        // `receiver` past its life.
        unsafe { item.setTarget(receiver.map(|receiver| -> &AnyObject { receiver })) };
        let (main, menu, opener) = (NSMenu::new(mtm), NSMenu::new(mtm), NSMenuItem::new(mtm));
        menu.addItem(&item);
        opener.setSubmenu(Some(&menu));
        main.addItem(&opener);
        app.setMainMenu(Some(&main));
        let taken = main.performKeyEquivalent(event);
        app.setMainMenu(None);
        let runs = taken && receiver.is_some() && VALID.get();
        assert_eq!(ran().len(), usize::from(runs), "the item ran if it runs");
        taken
    }

    /// The matching the host's spelling rests on (`key_equivalent`):
    /// AppKit matches a character key by the character the key types with
    /// Shift and leaves Shift out, and a typed Delete key by its key code,
    /// as the item spelled `NSBackspaceCharacter`, keeping Shift; a typed
    /// key passes a greyed item by.
    fn appkit_reads_shift_from_the_character(mtm: MainThreadMarker, app: &NSApplication) {
        let (cmd, shift) = (Flags::Command, Flags::Command | Flags::Shift);
        let takes = |equivalent, mask, event: Retained<NSEvent>| {
            one_item_takes(mtm, app, (equivalent, mask), None, &event)
        };
        // SAFETY: `new` on an NSObject subclass with no ivars, on the main
        // thread.
        let receiver: Retained<Receiver> = unsafe { msg_send![mtm.alloc::<Receiver>(), init] };
        // A typed Delete key reaches an item that runs (a greyed one does
        // not take it, unlike a chord matched by its characters).
        let runs = |equivalent, mask, event: Retained<NSEvent>| {
            one_item_takes(mtm, app, (equivalent, mask), Some(&receiver), &event)
        };
        let cmd_z = || key("z", "z", cmd, 6);
        let shift_cmd_z = || key("z", "Z", shift, 6);
        assert!(takes("z", cmd, cmd_z()), "the control");
        assert!(takes("Z", cmd, shift_cmd_z()), "Shift-Cmd-Z types Z");
        assert!(!takes("Z", cmd, cmd_z()), "and Cmd-Z does not");
        assert!(
            !takes("z", shift, shift_cmd_z()),
            "z with Shift is not Shift-Cmd-Z"
        );
        assert!(
            takes("z", shift, cmd_z()),
            "but Cmd-Z: its Shift is left out"
        );
        let shift_cmd_1 = || key("1", "!", shift, 18);
        assert!(takes("!", cmd, shift_cmd_1()), "Shift-Cmd-1 types !");
        assert!(
            !takes("1", shift, shift_cmd_1()),
            "1 with Shift never fires"
        );
        // The Delete key, typed, carries `NSDeleteCharacter` and is matched
        // by its key code: an item spelled `NSBackspaceCharacter` takes it,
        // one spelled `NSDeleteCharacter` does not, and Shift is kept; a
        // greyed item does not take it. A key made by hand with its
        // characters matches the other way, so it does not stand in for a
        // typed one (the A4 R2-1 window proof shows the typed matching).
        let typed_cmd = CGEventFlags::MaskCommand;
        let typed_shift = typed_cmd | CGEventFlags::MaskShift;
        let delete = || typed(51, typed_cmd);
        assert_eq!(
            delete().characters().map(|c| c.to_string()),
            Some("\u{7F}".to_owned()),
            "a typed Delete carries NSDeleteCharacter"
        );
        assert!(
            runs("\u{8}", cmd, delete()),
            "NSBackspaceCharacter takes it"
        );
        assert!(!runs("\u{7F}", cmd, delete()), "NSDeleteCharacter does not");
        assert!(runs("\u{8}", shift, typed(51, typed_shift)), "Shift kept");
        assert!(!runs("\u{8}", cmd, typed(51, typed_shift)), "both ways");
        assert!(!runs("\u{8}", shift, delete()), "and the other");
        assert!(!takes("\u{8}", cmd, delete()), "a greyed item does not");
        let by_hand = || key("\u{7F}", "\u{7F}", cmd, 51);
        assert!(takes("\u{7F}", cmd, by_hand()), "by hand: the characters");
        assert!(!takes("\u{8}", cmd, by_hand()), "by hand: not the key code");
        // A typed character key too runs an enabled item and passes by a
        // greyed or refused one, which a key made by hand with its
        // characters does not. The item is spelled what the key types, so
        // the rows hold on any layout.
        let typed_c = || typed(8, typed_cmd);
        let c = typed_c()
            .charactersIgnoringModifiers()
            .map(|c| c.to_string());
        let c = c.as_deref().expect("key code 8 types a character");
        assert!(runs(c, cmd, typed_c()), "a typed character key");
        assert!(
            !takes(c, cmd, typed_c()),
            "a greyed item takes no typed key"
        );
        VALID.set(false);
        assert!(!runs(c, cmd, typed_c()), "nor a refused one");
        VALID.set(true);
        assert!(
            takes(c, cmd, key(c, c, cmd, 8)),
            "by hand, a greyed one does"
        );
        // A function key keeps Shift, both ways.
        let fn_cmd = cmd | Flags::Function;
        let left = || key("\u{F702}", "\u{F702}", fn_cmd, 123);
        let shift_left = || key("\u{F702}", "\u{F702}", fn_cmd | Flags::Shift, 123);
        assert!(takes("\u{F702}", cmd, left()), "Cmd-Left");
        assert!(
            takes("\u{F702}", shift, shift_left()),
            "Shift-Cmd-Left, with Shift"
        );
        assert!(!takes("\u{F702}", cmd, shift_left()), "not without it");
        assert!(!takes("\u{F702}", shift, left()), "nor Cmd-Left with it");
        let forward = || key("\u{F728}", "\u{F728}", fn_cmd, 117);
        assert!(takes("\u{F728}", cmd, forward()), "Forward Delete");
        assert!(!takes("\u{7F}", cmd, forward()), "is not Backspace");
        let typed_forward = || typed(117, typed_cmd | CGEventFlags::MaskSecondaryFn);
        assert!(runs("\u{F728}", cmd, typed_forward()), "typed too");
        assert!(!runs("\u{8}", cmd, typed_forward()), "and is not Backspace");
        assert!(
            !runs("\u{F728}", cmd, delete()),
            "and Delete is not Forward Delete"
        );
        let enter = key("\u{3}", "\u{3}", cmd, 76);
        assert!(!takes("\r", cmd, enter), "the keypad's Enter is not Return");
    }

    /// With no responder for its action, an item is greyed, and its chord,
    /// made by hand, is taken and runs nothing; the application's own
    /// actions stay enabled.
    fn items_with_no_responder_are_greyed(main: &NSMenu) {
        let (app_menu, edit) = (submenu(main, 0), submenu(main, 2));
        app_menu.update();
        edit.update();
        assert!(!item(&edit, 0).isEnabled(), "Undo, with no responder");
        assert!(!item(&app_menu, 2).isEnabled(), "Settings…, with none");
        assert!(item(&app_menu, 0).isEnabled(), "the control: About");
        assert!(item(&app_menu, 10).isEnabled(), "Quit, on its target");
        let copy = key("c", "c", Flags::Command, 8);
        assert!(
            main.performKeyEquivalent(&copy),
            "Cmd-C made by hand is still taken"
        );
        assert!(ran().is_empty(), "and runs nothing");
    }

    /// Dropped, the bar leaves no main menu, its Quit sends nothing, and
    /// its quit requests are gone; AppKit keeps the last Window menu and
    /// its first Services menu. A bar built again is the application's, its
    /// Window menu too, and reuses that Services menu, even while another
    /// menu's item still holds it (as winit's menu would).
    fn dropping_the_bar_clears_the_menus(
        mtm: MainThreadMarker,
        app: &NSApplication,
        quit_item: &NSMenuItem,
        first_services: &NSMenu,
    ) {
        assert!(app.mainMenu().is_none(), "no main menu");
        assert!(quit_item.target().is_none() && quit_item.action().is_none());
        let same = |a: Option<Retained<NSMenu>>, b: &NSMenu| {
            a.is_some_and(|a| std::ptr::eq(Retained::as_ptr(&a), b))
        };
        let old_window = app.windowsMenu();
        assert!(old_window.is_some(), "AppKit keeps the last Window menu");
        assert!(
            same(app.servicesMenu(), first_services),
            "and the first Services menu"
        );
        // Another main menu with the Services menu two levels down, in a
        // submenu of its app menu (winit's holds it one level down).
        let (other, other_app, nested) = (NSMenu::new(mtm), NSMenu::new(mtm), NSMenu::new(mtm));
        let holder = NSMenuItem::new(mtm);
        holder.setSubmenu(Some(first_services));
        nested.addItem(&holder);
        let (opener, nested_opener) = (NSMenuItem::new(mtm), NSMenuItem::new(mtm));
        nested_opener.setSubmenu(Some(&nested));
        other_app.addItem(&nested_opener);
        opener.setSubmenu(Some(&other_app));
        other.addItem(&opener);
        app.setMainMenu(Some(&other));
        let quit = QuitRequests::install(|_| {}).expect("the bar's requests are gone");
        let again = MenuBar::install(&BAR, quit);
        assert!(
            holder.submenu().is_none(),
            "taken from the other menu's item"
        );
        let main = app.mainMenu().expect("built again");
        let window = submenu(&main, 4);
        assert!(same(app.windowsMenu(), &window), "the new Window menu");
        assert!(!same(old_window, &window), "the control: not the old one");
        let services = item(&submenu(&main, 0), 4).submenu().expect("a submenu");
        assert!(
            same(app.servicesMenu(), &services),
            "the application's Services menu"
        );
        assert!(
            std::ptr::eq(Retained::as_ptr(&services), first_services),
            "the first one, reused"
        );
        drop((other, other_app, nested, holder, opener, nested_opener));
        drop((main, window, services));
        drop(again);
        assert!(app.mainMenu().is_none());
    }
}
