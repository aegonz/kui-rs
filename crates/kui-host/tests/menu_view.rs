//! The text view answers the menu bar as kui-host builds it: which items
//! it greys and what it sends, with keys typed as AppKit makes them from a
//! `CGEvent`, as the window server's are.
//!
//! AppKit's menus and views are main-thread objects, so this test runs
//! without the test harness (`harness = false`): `main` is the process's
//! main thread. It makes the shared application but never runs it and
//! opens no window. The view is installed over a view in no window
//! (`TextView::install_headless`), so no item reaches it along the
//! responder chain: the test aims the items the view answers at it, and
//! AppKit then asks the view to validate them and sends it their actions,
//! as it does the key window's first responder. The view is in no key
//! window, so it never offers a chord to the menu itself: most checks are
//! the menu's own search, which a key window's view runs only after its
//! offer declined (in a key window Cut and Copy answer yes as they are
//! offered, so their chords are taken). Two run the view's offer through
//! its testing hook (`TextView::offer_as_key`), which takes the window as
//! key. A key is typed by its key code, found on this machine's layout, so
//! the checks hold on any layout. No check sends an action the view
//! refuses, so none beeps. It checks:
//! - with Edit in the bar and a field with no selection, Cut and Copy are
//!   greyed and the menu's own search passes a typed Cmd-C by; with a
//!   selection the same key sends Copy;
//! - the view's offer of that Cmd-C takes it and sends Copy, stamped with
//!   the key's time, then tells the window the menu took the press, with
//!   the same time, and the menu passes it by again once the offer is
//!   over; Remove stays declined inside the offer, and that press is not
//!   told; nor is a press the menu's own search took;
//! - the offer takes the latest snapshot first: a field the focus left,
//!   stored but not taken, lets it take Cmd-Delete for Remove, and the
//!   press is told;
//! - each Edit chord sends its command once, in a field and with none,
//!   unstamped by a key (no key-down is current headless); a Paste has
//!   the host make the window's owed calls once and carries the number
//!   they returned, and no other command has any made;
//! - while a field, a password field too, has the focus, Remove
//!   (Cmd-Backspace) is greyed and a typed Cmd-Delete passes the menu by;
//!   with no field it sends Remove's command; Keep (Cmd-K) sends its own
//!   in both;
//! - a password field greys Cut and Copy, even with a selection, and
//!   leaves Paste on, which carries the owed calls' number too;
//! - the window's menu words grey an app's gated item, whose typed chord
//!   the menu then passes by, and set a checkable item's check mark;
//! - a click on an item the words disabled after the menu validated it (a
//!   menu left open across the change) sends nothing, and the same click
//!   while they enable it sends its command;
//! - the app menu's own item, after About, carries its places in its tag,
//!   shows its hint after its title with no key equivalent, is greyed by
//!   the words and sends its command when on;
//! - the window's Minimize and Close are greyed in a view with no window;
//! - with debug events on, a search's debug line carries its stamps (the
//!   key-down to the search, the search to the action, the action, and
//!   the action to the return), which add up to the search's time, the
//!   view's validations and the check marks they set, the chord's
//!   characters, the action, what the view decided and the item's title, a
//!   held app chord's swallowed repeat's too, and an Edit chord's offer
//!   (Copy); with them off, no line;
//! - the view searches the menu only for a chord its live items could take
//!   (F-564): a chord no item holds is passed by with no search, held or
//!   repeated, and so is one held only by an app's item the view validates
//!   off (the window disabled it, or a field types its chord); a bar's
//!   chord still fires;
//! - a chord AppKit adds to the live menu (an item outside the bar, as
//!   Enter Full Screen's Control-Cmd-F on older macOS) reaches the view's
//!   offer once added, and an item there as the menu is walked does too;
//!   a new bar is walked again: its chords are searched, the old bar's are
//!   passed by; a key equivalent set on an item already in the menu (as a
//!   user's App Shortcut arrives) reaches the offer;
//! - an item a menu outside the bar adds, whose key equivalent would turn
//!   the prefilter off, has the main menu walked again instead;
//! - a chord is looked up by both its key-down's strings: one whose
//!   characters an item holds but whose characters with no modifiers no
//!   item holds (a layout that changes letters under Command) is
//!   searched; an item named by a digit, held with Shift, and an item on
//!   Forward Delete (U+007F) reach the offer;
//! - with debug events on, a chord the view declined logs its whole
//!   dispatch as it reaches `keyDown:` (the view's part and AppKit's own
//!   search after it, which add up), passed by or, with the prefilter
//!   switched off, searched; a chord the offer took, and a different
//!   key-down, log none;
//! - a shut view greys every item it answers and sends nothing.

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
    use std::fmt::{self, Write as _};
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use kui_host::app::ime_slot::{ImeSlotTx, ime_slot};
    use kui_host::app::menu::{CommandWords, ItemTag, MenuBar};
    use kui_host::app::quit::QuitRequests;
    use kui_host::input::{KeyNotes, KeyTime, TextFrom, TextInputEvent};
    use kui_host::window::text_view::{TextHost, TextView, TextViewRef, menu_searches};
    use kui_types::{
        CheckedBar, Command, CommandId, ImeMode, ImeSnapshot, ImeSnapshotLocal, Item, Menu,
        Modifiers, NamedKey, Rect, TextEntry, Utf16Range, assert_bar,
    };
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, NSObject};
    use objc2_06::{ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit_03::{
        NSApplication, NSControlStateValueOff, NSControlStateValueOn, NSEvent,
        NSEventModifierFlags, NSMenu, NSMenuItem, NSResponder, NSView,
    };
    use objc2_core_graphics_03::{CGEvent, CGEventField, CGEventFlags};
    use objc2_foundation_03::NSString;

    const PRIMARY: Modifiers = Modifiers::PRIMARY;
    const REMOVE: CommandId = CommandId(1);
    const KEEP: CommandId = CommandId(2);
    const ARM: CommandId = CommandId(3);
    const FETCH: CommandId = CommandId(4);

    /// An app's bar with Edit: in the app menu Arm, gated and hinted; then
    /// Remove, whose chord a field types, and Keep, the control, gated and
    /// checkable, before Edit.
    const BAR: CheckedBar = assert_bar(&[
        Menu::app(&[Item::new("Arm", ARM).hint("A").gated()]),
        Menu::new(
            "Back",
            &[
                Item::new("Remove", REMOVE).named(NamedKey::Backspace, PRIMARY),
                Item::new("Keep", KEEP)
                    .key('k', PRIMARY)
                    .gated()
                    .checkable(),
            ],
        ),
        Menu::Edit,
        Menu::Window,
    ]);

    /// A second bar, which replaces the first for one check: Fetch on
    /// Cmd-J, and no Keep.
    const BAR2: CheckedBar = assert_bar(&[
        Menu::app(&[]),
        Menu::new("Get", &[Item::new("Fetch", FETCH).key('j', PRIMARY)]),
        Menu::Edit,
        Menu::Window,
    ]);

    thread_local! {
        /// The commands the view sent, each with whether a key stamped it.
        static SENT: RefCell<Vec<(Command, bool)>> = const { RefCell::new(Vec::new()) };
        /// The text inputs the view sent.
        static TOLD: Cell<u64> = const { Cell::new(0) };
        /// The owed calls the view had the host make.
        static CALLS: Cell<u32> = const { Cell::new(0) };
        /// The mark the last Paste carried.
        static PASTE_SEEN: Cell<Option<u32>> = const { Cell::new(None) };
        /// The key time of the last command a key stamped.
        static KEYED: Cell<Option<KeyTime>> = const { Cell::new(None) };
        /// The presses the menu took, each by its key-down's time.
        static TOOK: RefCell<Vec<KeyTime>> = const { RefCell::new(Vec::new()) };
        /// A delay the host's `command` waits, inside the view's action, so
        /// the action's stamp has a known length.
        static SLOW: Cell<Option<Duration>> = const { Cell::new(None) };
        /// The actions AppKit's own item (an item outside the bar) ran.
        static SYSTEM: Cell<u32> = const { Cell::new(0) };
        /// The key-downs the view forwarded to the root (winit's view).
        static FORWARDED: Cell<u32> = const { Cell::new(0) };
    }

    define_class!(
        /// The view the text view is installed over, in winit's view's
        /// place: it counts the key-downs forwarded to it (NSView's own
        /// would beep, having no responder after it).
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct Root;

        impl Root {
            #[unsafe(method(keyDown:))]
            fn key_down(&self, _event: &NSEvent) {
                FORWARDED.set(FORWARDED.get() + 1);
            }
        }
    );

    define_class!(
        /// The receiver of an item AppKit adds outside the bar, as Enter
        /// Full Screen's or a service's: it counts its actions.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct System;

        impl System {
            #[unsafe(method(systemAction:))]
            fn system_action(&self, _sender: Option<&AnyObject>) {
                SYSTEM.set(SYSTEM.get() + 1);
            }
        }
    );

    /// The window's menu words, as its UI thread publishes them.
    static WORDS: CommandWords = CommandWords::new();

    /// Item `id`'s bit in the enabled word, placed by the bar.
    const fn on(id: CommandId) -> u64 {
        match BAR.index().gated_bit(id) {
            Some(bit) => 1 << bit,
            None => panic!("not a gated item"),
        }
    }

    /// Item `id`'s bit in the checked word, placed by the bar.
    const fn mark(id: CommandId) -> u64 {
        match BAR.index().checkable_bit(id) {
            Some(bit) => 1 << bit,
            None => panic!("not a checkable item"),
        }
    }

    /// What the view sent since the last call.
    fn sent() -> Vec<(Command, bool)> {
        SENT.with(|sent| std::mem::take(&mut *sent.borrow_mut()))
    }

    /// The number of the last clipboard write the host says it took: not 0,
    /// so a Paste that carries it carries what `make_calls` returned.
    const MARK: u32 = 7;

    /// Each Paste the view sent since the last look carried [`MARK`], and
    /// the view had the host make its owed calls once for it; no other
    /// command made any. That the calls come before the read, the view's
    /// unit tests pin.
    fn pasted_after_the_owed_calls(what: &str, pastes: u32) {
        let seen = PASTE_SEEN.take();
        let calls = CALLS.replace(0);
        if pastes == 0 {
            assert_eq!((seen, calls), (None, 0), "{what}: no Paste, no calls");
        } else {
            assert_eq!(seen, Some(MARK), "{what}: the Paste's mark");
            assert_eq!(calls, pastes, "{what}: one make_calls per Paste");
        }
    }

    /// The presses the view told the menu took since the last call.
    fn took() -> Vec<KeyTime> {
        TOOK.with(|took| std::mem::take(&mut *took.borrow_mut()))
    }

    /// The events at `level` and above while `run` runs, each as its
    /// fields, ` name=value` apiece.
    fn captured(level: tracing::Level, run: impl FnOnce()) -> Vec<String> {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let capture = Capture {
            level,
            lines: Arc::clone(&lines),
        };
        tracing::subscriber::with_default(capture, run);
        std::mem::take(&mut *lines.lock().expect("no panic held it"))
    }

    /// A subscriber that keeps each event's fields, for [`captured`].
    struct Capture {
        level: tracing::Level,
        lines: Arc<Mutex<Vec<String>>>,
    }

    impl tracing::Subscriber for Capture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= self.level
        }

        fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
            Some(tracing::level_filters::LevelFilter::from_level(self.level))
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut line = String::new();
            event.record(&mut Fields(&mut line));
            self.lines.lock().expect("no panic held it").push(line);
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    /// An event's fields, written ` name=value` apiece.
    struct Fields<'a>(&'a mut String);

    impl tracing::field::Visit for Fields<'_> {
        fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
            let _ = write!(self.0, " {}={value}", field.name());
        }

        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn fmt::Debug) {
            let _ = write!(self.0, " {}={value:?}", field.name());
        }
    }

    /// The window's side, noting what the view sends.
    struct Host;

    impl TextHost for Host {
        fn make_calls(&self) -> u32 {
            CALLS.set(CALLS.get() + 1);
            MARK
        }

        fn send(&self, _: TextInputEvent, _: TextFrom) -> TextEntry {
            let seq = TOLD.get() + 1;
            TOLD.set(seq);
            TextEntry::fresh(seq)
        }

        fn command(
            &self,
            command: Command,
            text: String,
            seen: u32,
            _repeat: bool,
            key: Option<KeyTime>,
        ) {
            // A Paste carries what the pasteboard read gave, and the mark
            // `make_calls` returned, which the check reads; no other command
            // carries text or a mark.
            let expected = if command == Command::Paste {
                PASTE_SEEN.set(Some(seen));
                PASTED
            } else {
                assert_eq!(seen, 0, "{command:?}'s mark");
                ""
            };
            assert_eq!(text, expected, "{command:?}'s text");
            if key.is_some() {
                KEYED.set(key);
            }
            if let Some(delay) = SLOW.get() {
                std::thread::sleep(delay);
            }
            SENT.with(|sent| sent.borrow_mut().push((command, key.is_some())));
        }

        fn menu_took(&self, at: KeyTime) {
            TOOK.with(|took| took.borrow_mut().push(at));
        }

        /// The window's pasteboard, not the system's: the test never
        /// touches the owner's.
        fn read_clipboard(&self) -> Option<String> {
            Some(PASTED.to_owned())
        }

        fn commands(&self) -> &CommandWords {
            &WORDS
        }
    }

    /// What the host's pasteboard holds.
    const PASTED: &str = "pasted";

    /// The bar, the view aimed at by its items, the view's slot, and the
    /// keys the checks type.
    struct Fixture {
        main: Retained<NSMenu>,
        view: TextViewRef,
        tx: ImeSlotTx,
        keys: Keys,
        /// The installed bar: one check replaces it, then puts it back.
        bar: Option<MenuBar>,
        /// AppKit's own item's receiver.
        system: Retained<System>,
    }

    impl Fixture {
        /// Whether the menu takes the key with `code` typed with Command.
        fn cmd(&self, code: u16) -> bool {
            self.main
                .performKeyEquivalent(&typed(code, CGEventFlags::MaskCommand))
        }

        /// Whether the view's offer to the menu takes the key with `code`
        /// typed with Command, as `performKeyEquivalent:` offers it in a key
        /// window.
        fn offer(&self, code: u16) -> bool {
            self.view
                .offer_as_key(&typed(code, CGEventFlags::MaskCommand))
        }

        /// Whether the view's offer takes the key with `code` typed with
        /// `flags`, and how many times the view searched the menu for it.
        fn offer_counted(&self, code: u16, flags: CGEventFlags) -> (bool, u32) {
            self.offer_event(&typed(code, flags))
        }

        /// Whether the view's offer takes `event`, and how many times the
        /// view searched the menu for it.
        fn offer_event(&self, event: &NSEvent) -> (bool, u32) {
            let before = menu_searches();
            let taken = self.view.offer_as_key(event);
            (taken, menu_searches() - before)
        }

        /// `event`'s dispatch as AppKit runs a Command key-down's in a key
        /// window: the view's `performKeyEquivalent:` (its offer), then,
        /// declined, the main menu's own search, then, declined too, the
        /// view's `keyDown:`. Whether the menu took it (either search).
        fn dispatch(&self, event: &NSEvent) -> bool {
            if self.view.offer_as_key(event) || self.main.performKeyEquivalent(event) {
                return true;
            }
            let view: &AnyObject = &self.view;
            // SAFETY: the view's responder method, with its signature: an
            // event in, nothing out.
            let () = unsafe { msg_send![view, keyDown: event] };
            false
        }

        /// Install `bar` in place of the one installed, its items the view
        /// answers aimed at it (`aimed` of them).
        fn install(&mut self, bar: &CheckedBar, aimed: usize) {
            let mtm = MainThreadMarker::new().expect("the main thread");
            drop(self.bar.take());
            let quit = QuitRequests::install(|| {}).expect("the old bar's requests are gone");
            self.bar = Some(MenuBar::install(bar, quit));
            self.main = NSApplication::sharedApplication(mtm)
                .mainMenu()
                .expect("the bar is the main menu");
            assert_eq!(aim(&self.main, &self.view), aimed, "the items aimed");
        }

        /// Add to the bar's Window menu, as AppKit adds its own, an item
        /// outside the bar on Control-Cmd-F (older macOS's Enter Full
        /// Screen), sending `systemAction:` to [`System`].
        fn add_system_item(&self) -> (Retained<NSMenu>, Retained<NSMenuItem>) {
            self.add_item(
                "f",
                NSEventModifierFlags::Command | NSEventModifierFlags::Control,
                true,
            )
        }

        /// Add to the bar's Window menu an item outside the bar on `key`
        /// with `mask`, which AppKit localizes to the layout when
        /// `localize`, sending `systemAction:` to [`System`].
        fn add_item(
            &self,
            key: &str,
            mask: NSEventModifierFlags,
            localize: bool,
        ) -> (Retained<NSMenu>, Retained<NSMenuItem>) {
            let mtm = MainThreadMarker::new().expect("the main thread");
            let window = (0..self.main.numberOfItems())
                .filter_map(|at| self.main.itemAtIndex(at))
                .find(|item| item.title().to_string() == "Window")
                .and_then(|item| item.submenu())
                .expect("the bar's Window menu");
            // SAFETY: AppKit's initializer, with a fresh allocation and
            // non-nil strings; `systemAction:` is an action method of the
            // target's, taking the sender and returning nothing.
            let item = unsafe {
                NSMenuItem::initWithTitle_action_keyEquivalent(
                    mtm.alloc(),
                    &NSString::from_str("Enter Full Screen"),
                    Some(sel!(systemAction:)),
                    &NSString::from_str(key),
                )
            };
            item.setKeyEquivalentModifierMask(mask);
            // SAFETY: NSMenuItem's setter (macOS 12 and later), a `BOOL`
            // in, nothing out.
            let () =
                unsafe { msg_send![&*item, setAllowsAutomaticKeyEquivalentLocalization: localize] };
            let target: &AnyObject = &self.system;
            // SAFETY: an item's target is weak; the fixture keeps the target
            // past the item's life.
            unsafe { item.setTarget(Some(target)) };
            window.addItem(&item);
            (window, item)
        }

        /// The view's focus: a field in `mode` (none for `Disabled`), with
        /// one unit selected when `selected`, taken as the view takes a
        /// snapshot.
        fn focus(&mut self, mode: ImeMode, selected: bool) {
            let text = (mode != ImeMode::Disabled).then(|| {
                let mut local = ImeSnapshotLocal::empty(Rect::ZERO);
                local.secure = mode == ImeMode::Password;
                if selected {
                    local.utf16_len = 1;
                    local.selected = Utf16Range::new(0, 1);
                }
                local.hide()
            });
            self.tx.store(ImeSnapshot {
                owner: u64::from(text.is_some()),
                text,
                ..ImeSnapshot::NONE
            });
            self.view.sync();
        }
    }

    /// A check, by its name.
    type Check = (&'static str, fn(&mut Fixture));

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let quit = QuitRequests::install(|| {}).expect("installed on the main thread");
        let bar = MenuBar::install(&BAR, quit);
        // SAFETY: NSView's initializer on a fresh allocation.
        let root: Retained<Root> = unsafe { msg_send![Root::alloc(mtm), init] };
        let (slot, tx) = ime_slot(ImeSnapshot::NONE);
        let mut t = Fixture {
            main: app.mainMenu().expect("the bar is the main menu"),
            view: TextView::install_headless(&root, KeyNotes::new(), Box::new(Host), slot)
                .expect("on the main thread"),
            tx,
            keys: Keys::find(),
            bar: Some(bar),
            // SAFETY: NSObject's initializer on a fresh allocation.
            system: unsafe { msg_send![System::alloc(mtm), init] },
        };
        // Arm, Remove, Keep, the six Edit items, Minimize and Close.
        assert_eq!(aim(&t.main, &t.view), 11, "the items the view answers");
        let checks: [Check; 21] = [
            (
                "the_menu_passes_a_greyed_copys_typed_chord_by",
                the_menu_passes_a_greyed_copys_typed_chord_by,
            ),
            (
                "the_views_offer_takes_a_greyed_copy_and_ends",
                the_views_offer_takes_a_greyed_copy_and_ends,
            ),
            (
                "the_views_offer_takes_the_latest_snapshot_first",
                the_views_offer_takes_the_latest_snapshot_first,
            ),
            (
                "each_edit_chord_sends_its_command",
                each_edit_chord_sends_its_command,
            ),
            (
                "remove_is_greyed_while_a_field_has_the_focus",
                remove_is_greyed_while_a_field_has_the_focus,
            ),
            (
                "a_password_field_greys_cut_and_copy",
                a_password_field_greys_cut_and_copy,
            ),
            (
                "the_window_s_items_are_greyed_with_no_window",
                the_window_s_items_are_greyed_with_no_window,
            ),
            (
                "the_window_s_words_grey_and_check_an_item",
                the_window_s_words_grey_and_check_an_item,
            ),
            (
                "a_search_logs_its_stamps_with_debug_events_on",
                a_search_logs_its_stamps_with_debug_events_on,
            ),
            (
                "an_edit_chord_s_offer_logs_its_stamps",
                an_edit_chord_s_offer_logs_its_stamps,
            ),
            (
                "the_view_passes_by_a_chord_no_item_holds",
                the_view_passes_by_a_chord_no_item_holds,
            ),
            (
                "the_view_passes_by_a_disabled_item_s_chord",
                the_view_passes_by_a_disabled_item_s_chord,
            ),
            (
                "a_chord_appkit_adds_reaches_the_offer",
                a_chord_appkit_adds_reaches_the_offer,
            ),
            ("a_new_bar_is_walked_again", a_new_bar_is_walked_again),
            (
                "a_key_equivalent_set_after_the_walk_reaches_the_offer",
                a_key_equivalent_set_after_the_walk_reaches_the_offer,
            ),
            (
                "a_menu_outside_the_bar_leaves_the_table_shut",
                a_menu_outside_the_bar_leaves_the_table_shut,
            ),
            (
                "the_view_searches_a_chord_either_string_holds",
                the_view_searches_a_chord_either_string_holds,
            ),
            (
                "a_declined_chord_s_whole_dispatch_is_logged",
                a_declined_chord_s_whole_dispatch_is_logged,
            ),
            (
                "a_click_obeys_the_words_not_the_open_menu",
                a_click_obeys_the_words_not_the_open_menu,
            ),
            (
                "the_app_menu_places_greys_and_hints_its_item",
                the_app_menu_places_greys_and_hints_its_item,
            ),
            // Last: it shuts the view.
            ("a_shut_view_greys_every_item", a_shut_view_greys_every_item),
        ];
        for (name, check) in checks {
            autoreleasepool(|_| check(&mut t));
            assert!(sent().is_empty(), "{name}: every command read");
            pasted_after_the_owed_calls(name, 0);
            assert!(took().is_empty(), "{name}: every press told read");
            assert_eq!(SYSTEM.get(), 0, "{name}: every system action read");
            println!("test menu_view::{name} ... ok");
        }
        drop(t);
        drop(root);
        println!(
            "test result: ok. {} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out",
            checks.len()
        );
    }

    /// A field with no selection greys Cut and Copy, and the menu's own
    /// search passes a typed Cmd-C by (in a key window the view's offer
    /// took it first); the same key sends Copy with a selection.
    fn the_menu_passes_a_greyed_copys_typed_chord_by(t: &mut Fixture) {
        t.focus(ImeMode::Text, false);
        assert!(!t.cmd(t.keys.c), "Copy greyed");
        assert!(!t.cmd(t.keys.x), "Cut greyed");
        assert!(sent().is_empty(), "nothing sent");
        // The control: the same key, with a selection.
        t.focus(ImeMode::Text, true);
        assert!(t.cmd(t.keys.c), "Copy on");
        assert_eq!(sent(), [(Command::Copy, false)]);
    }

    /// The view's offer, against the real menu: in a field with no
    /// selection the menu passes a typed Cmd-C by, the offer of the same
    /// key takes it (Copy answers yes while offered), sends Copy stamped
    /// with the key's time and tells the window the menu took the press,
    /// with the same time, and the menu passes it by again once the offer
    /// is over. Remove, whose chord a field types, stays declined inside
    /// the offer, and that press is not told. A press the menu's own search
    /// took, with no offer, is not told either.
    fn the_views_offer_takes_a_greyed_copy_and_ends(t: &mut Fixture) {
        t.focus(ImeMode::Text, false);
        assert!(!t.cmd(t.keys.c), "Copy greyed");
        assert!(t.offer(t.keys.c), "the offer takes it");
        assert_eq!(sent(), [(Command::Copy, true)], "stamped by its key");
        let keyed = KEYED.take().expect("the Copy's key time");
        assert_eq!(took(), [keyed], "the press told, with the Copy's time");
        assert!(!t.cmd(t.keys.c), "greyed again after the offer");
        assert!(!t.offer(t.keys.delete), "Remove declined inside the offer");
        assert!(sent().is_empty(), "nothing sent");
        assert!(took().is_empty(), "a declined press is not told");
        t.focus(ImeMode::Text, true);
        assert!(t.cmd(t.keys.c), "the menu's own search takes Copy");
        assert_eq!(sent(), [(Command::Copy, false)]);
        assert!(took().is_empty(), "no offer: nothing told");
    }

    /// The view's offer takes the latest snapshot before it asks the menu
    /// (ruling (b)): a field the focus left, stored but not taken, ungreys
    /// Remove, and the offer takes Command-Delete.
    fn the_views_offer_takes_the_latest_snapshot_first(t: &mut Fixture) {
        t.focus(ImeMode::Text, false);
        assert!(!t.offer(t.keys.delete), "Remove greyed in a field");
        t.tx.store(ImeSnapshot::NONE);
        assert!(t.offer(t.keys.delete), "the offer took the snapshot");
        assert_eq!(sent(), [(Command::App(REMOVE), true)]);
        assert_eq!(took().len(), 1, "the press told");
    }

    /// Each Edit chord sends its command once, in a field and with none.
    fn each_edit_chord_sends_its_command(t: &mut Fixture) {
        let Keys { a, c, v, x, z, .. } = t.keys;
        let shift_cmd = CGEventFlags::MaskCommand | CGEventFlags::MaskShift;
        for mode in [ImeMode::Text, ImeMode::Disabled] {
            t.focus(mode, true);
            let redo = t.main.performKeyEquivalent(&typed(z, shift_cmd));
            assert!(redo, "{mode:?}: Redo taken");
            assert_eq!(sent(), [(Command::Redo, false)], "{mode:?}");
            pasted_after_the_owed_calls("Redo", 0);
            for (code, command) in [
                (z, Command::Undo),
                (x, Command::Cut),
                (c, Command::Copy),
                (v, Command::Paste),
                (a, Command::SelectAll),
            ] {
                assert!(t.cmd(code), "{mode:?}: {command:?} taken");
                assert_eq!(sent(), [(command, false)], "{mode:?}: {command:?} once");
                let pastes = u32::from(command == Command::Paste);
                pasted_after_the_owed_calls(&format!("{mode:?}: {command:?}"), pastes);
            }
        }
    }

    /// While a field has the focus, Remove is greyed and the menu
    /// passes a typed Cmd-Delete by; with no field it sends Remove's
    /// command. Keep sends its own in both.
    fn remove_is_greyed_while_a_field_has_the_focus(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        for mode in [ImeMode::Text, ImeMode::Password] {
            t.focus(mode, false);
            assert!(!t.cmd(delete), "{mode:?}: Remove greyed");
            assert!(t.cmd(k), "{mode:?}: Keep on");
            assert_eq!(sent(), [(Command::App(KEEP), false)], "{mode:?}");
        }
        t.focus(ImeMode::Disabled, false);
        assert!(t.cmd(delete), "Remove on");
        assert!(t.cmd(k), "Keep on");
        assert_eq!(
            sent(),
            [(Command::App(REMOVE), false), (Command::App(KEEP), false)]
        );
    }

    /// A password field greys Cut and Copy, even with a selection, and
    /// leaves Paste on.
    fn a_password_field_greys_cut_and_copy(t: &mut Fixture) {
        t.focus(ImeMode::Password, true);
        assert!(!t.cmd(t.keys.c), "Copy greyed");
        assert!(!t.cmd(t.keys.x), "Cut greyed");
        assert!(t.cmd(t.keys.v), "Paste on");
        assert_eq!(sent(), [(Command::Paste, false)]);
        pasted_after_the_owed_calls("a password's Paste", 1);
    }

    /// Minimize and Close follow the window, and the view has none.
    fn the_window_s_items_are_greyed_with_no_window(t: &mut Fixture) {
        t.focus(ImeMode::Disabled, false);
        assert!(!t.cmd(t.keys.m), "Minimize greyed");
        assert!(!t.cmd(t.keys.w), "Close greyed");
    }

    /// The window's words reach AppKit through the view: with Keep's
    /// enabled bit clear, the menu greys Keep and passes its typed Cmd-K by,
    /// on its own search and on the key window's offer alike, so the chord
    /// goes on to the window as a key-down; with its checked bit set, Keep
    /// shows a check mark once the menu validates it. Remove, not gated,
    /// keeps its answer. The words back as they started, Keep sends again,
    /// offered too, and shows no mark.
    fn the_window_s_words_grey_and_check_an_item(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        t.focus(ImeMode::Disabled, false);
        let (back, keep) = keep_item(&t.main);
        assert_eq!(keep.state(), NSControlStateValueOff, "no mark at first");
        WORDS.publish(!on(KEEP), mark(KEEP));
        assert!(!t.cmd(k), "Keep greyed: Cmd-K passed by");
        assert!(!t.offer(k), "and the offer declines it");
        assert!(sent().is_empty(), "nothing sent");
        assert!(took().is_empty(), "a declined press is not told");
        assert!(t.cmd(delete), "Remove on");
        assert_eq!(sent(), [(Command::App(REMOVE), false)]);
        back.update();
        assert!(!keep.isEnabled(), "greyed as the menu shows it");
        assert_eq!(keep.state(), NSControlStateValueOn, "checked");
        WORDS.publish(u64::MAX, 0);
        assert!(t.cmd(k), "Keep on again");
        assert_eq!(sent(), [(Command::App(KEEP), false)]);
        assert!(t.offer(k), "the offer takes it");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1, "the press told");
        back.update();
        assert!(keep.isEnabled());
        assert_eq!(keep.state(), NSControlStateValueOff, "unchecked");
    }

    /// A click on Keep after the window's words disabled it, with the menu
    /// still showing the look it validated (a menu left open across the
    /// change), sends nothing: `kuiCommand:` reads the enabled bit as it
    /// runs. The control: the same click, the words enabling Keep, sends
    /// its command, unstamped by a key.
    fn a_click_obeys_the_words_not_the_open_menu(t: &mut Fixture) {
        t.focus(ImeMode::Disabled, false);
        let (back, keep) = keep_item(&t.main);
        back.update();
        assert!(keep.isEnabled(), "the menu validated Keep on");
        click(&t.view, &keep);
        assert_eq!(sent(), [(Command::App(KEEP), false)], "a click sends");
        WORDS.publish(!on(KEEP), 0);
        assert!(keep.isEnabled(), "the open menu still shows Keep on");
        click(&t.view, &keep);
        assert!(sent().is_empty(), "nothing sent");
        WORDS.publish(u64::MAX, 0);
    }

    /// The app menu's own item, Arm, after About and its separator: its
    /// tag names its command and its place among the gated items (it is
    /// not checkable), its title carries its hint, it has no key
    /// equivalent and sends `kuiCommand:`. The window's words grey it as
    /// the menu validates it; on, a click sends its command.
    fn the_app_menu_places_greys_and_hints_its_item(t: &mut Fixture) {
        t.focus(ImeMode::Disabled, false);
        let app_menu = submenu(&t.main, 0);
        let arm = app_menu.itemAtIndex(2).expect("the app menu's third item");
        assert_eq!(
            arm.title().to_string(),
            "Arm (A)",
            "the hint after the title"
        );
        assert_eq!(arm.keyEquivalent().to_string(), "", "a hint is no key");
        assert_eq!(arm.action(), Some(sel!(kuiCommand:)));
        let tag = ItemTag::from_tag(arm.tag()).expect("a bar item's tag");
        assert_eq!(
            tag,
            ItemTag {
                id: ARM,
                gated: BAR.index().gated_bit(ARM),
                checkable: None,
            }
        );
        WORDS.publish(!on(ARM), 0);
        app_menu.update();
        assert!(!arm.isEnabled(), "greyed as the menu shows it");
        WORDS.publish(u64::MAX, 0);
        app_menu.update();
        assert!(arm.isEnabled(), "on");
        click(&t.view, &arm);
        assert_eq!(sent(), [(Command::App(ARM), false)], "a click sends");
    }

    /// The bar's menu at `at`.
    fn submenu(main: &NSMenu, at: isize) -> Retained<NSMenu> {
        main.itemAtIndex(at)
            .and_then(|item| item.submenu())
            .unwrap_or_else(|| panic!("the bar's menu {at}"))
    }

    /// The bar's Back menu and its Keep item, the second.
    fn keep_item(main: &NSMenu) -> (Retained<NSMenu>, Retained<NSMenuItem>) {
        let back = submenu(main, 1);
        let keep = back.itemAtIndex(1).expect("Back's second item");
        assert_eq!(keep.title().to_string(), "Keep");
        (back, keep)
    }

    /// With debug events on, the view's offer of Cmd-K logs one line for
    /// its search, with the stamps between the key-down, the search, the
    /// action and the return, which add up to the search's time (the
    /// action held 2 ms by the host, so a span read across the wrong pair
    /// shows), the view's validations of the menu's items (Keep's at
    /// least) and the check marks they set (Keep's, checkable: PR 5 route
    /// item 10), the chord's characters, the action Keep sent, what the
    /// view decided and Keep's title. A held Cmd-K's repeat, which the menu
    /// takes and the view swallows, logs its line too, with the action that
    /// decided `Nothing`, its spans adding up too. With debug events off
    /// (the control) the same press logs no line. That the view then
    /// stamps nothing is not checked here: its stamps and clock reads sit
    /// behind the same check as the line, which a release build compiles
    /// out.
    fn a_search_logs_its_stamps_with_debug_events_on(t: &mut Fixture) {
        let k = t.keys.k;
        t.focus(ImeMode::Disabled, false);
        SLOW.set(Some(Duration::from_millis(2)));
        let lines = captured(tracing::Level::DEBUG, || {
            assert!(t.offer(k), "the offer takes Cmd-K");
        });
        SLOW.set(None);
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1, "the press told");
        let line = search_line(&lines);
        for field in [
            " micros=",
            " taken=true",
            " chars=k",
            " repeat=false",
            " key_to_search=",
            " validations=",
            " validate_micros=",
            " set_states=",
            " set_state_micros=",
            " search_to_action=",
            " action_micros=",
            " action_to_return=",
            " action=kuiCommand:",
            " act=Send { command: App(CommandId(2)), commit: false }",
            " item=Keep",
        ] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        assert!(
            !line.contains(" validations=0 "),
            "the search validated Keep: {line:?}"
        );
        assert!(
            field(line, "set_states") >= 1,
            "Keep's check mark set: {line:?}"
        );
        assert!(
            field(line, "set_state_micros") <= field(line, "validate_micros"),
            "setState: inside the validations: {line:?}"
        );
        assert!(
            field(line, "action_micros") >= 2000,
            "the host's 2 ms inside the action: {line:?}"
        );
        spans_add_up("the press", line);
        let lines = captured(tracing::Level::DEBUG, || {
            let repeat = repeated(k, CGEventFlags::MaskCommand);
            assert!(t.view.offer_as_key(&repeat), "the menu takes the repeat");
        });
        assert_eq!(sent(), [], "a held app chord's repeat sends nothing");
        assert_eq!(took().len(), 1, "the repeat told");
        let line = search_line(&lines);
        for field in [
            " taken=true",
            " repeat=true",
            " search_to_action=",
            " action_micros=",
            " action_to_return=",
            " action=kuiCommand:",
            " act=Nothing",
            " item=Keep",
        ] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        spans_add_up("the repeat", line);
        let lines = captured(tracing::Level::INFO, || {
            assert!(t.offer(k), "the offer takes Cmd-K");
        });
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1, "the press told");
        assert!(lines.is_empty(), "debug events off: no line: {lines:?}");
    }

    /// An Edit chord's offer logs its stamps too (F-563's re-check): Cmd-C
    /// with a selection in a field is taken by Copy, which the view sends,
    /// and the search's line names `copy:`, the Send and the three spans,
    /// which add up to the search's time. Copy is not checkable: no check
    /// mark set.
    fn an_edit_chord_s_offer_logs_its_stamps(t: &mut Fixture) {
        t.focus(ImeMode::Text, true);
        let lines = captured(tracing::Level::DEBUG, || {
            assert!(t.offer(t.keys.c), "the offer takes Cmd-C");
        });
        assert_eq!(sent(), [(Command::Copy, true)], "stamped by its key");
        assert_eq!(took().len(), 1, "the press told");
        let line = search_line(&lines);
        for field in [
            " taken=true",
            " chars=c",
            " repeat=false",
            " set_states=0",
            " search_to_action=",
            " action_micros=",
            " action_to_return=",
            " action=copy:",
            " act=Send { command: Copy, commit: false }",
            " item=Copy",
        ] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        spans_add_up("Copy", line);
    }

    /// The view searches the menu only for a chord its live items could
    /// take (F-564): Cmd-Left in a field and Cmd-J, which no item holds,
    /// are passed by with no search, the arrow's held repeat too, and with
    /// debug events on each logs the view's time for it; the bar's Cmd-K
    /// (the control) is searched once and taken. The first offer of a new
    /// menu searches it, then walks it: the passes come after it.
    fn the_view_passes_by_a_chord_no_item_holds(t: &mut Fixture) {
        let Keys { j, k, left, .. } = t.keys;
        t.focus(ImeMode::Disabled, false);
        let cmd = CGEventFlags::MaskCommand;
        // Walked by now (an earlier check offered), or walked by this one.
        assert!(t.offer(k), "Keep taken");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        let (held, open) = kui_host::app::menu_chords::state();
        assert!(held >= 11 && !open, "the bar's chords held: {held}, {open}");
        t.focus(ImeMode::Text, false);
        let lines = captured(tracing::Level::DEBUG, || {
            assert_eq!(t.offer_counted(left, cmd), (false, 0), "Cmd-Left");
            let repeat = repeated(left, cmd);
            let before = menu_searches();
            assert!(!t.view.offer_as_key(&repeat), "its repeat");
            assert_eq!(menu_searches(), before, "its repeat: no search");
            assert_eq!(t.offer_counted(j, cmd), (false, 0), "Cmd-J");
        });
        let passes: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("the menu prefilter passed a chord by"))
            .collect();
        assert_eq!(passes.len(), 3, "one line per pass: {lines:?}");
        for (line, repeat) in passes.iter().zip([false, true, false]) {
            for field in [" micros=", " why=Unheld", " chars="] {
                assert!(line.contains(field), "{field:?} in {line:?}");
            }
            assert!(line.contains(&format!(" repeat={repeat}")), "{line:?}");
        }
        assert!(passes[2].contains(" chars=j"), "{passes:?}");
        assert!(sent().is_empty(), "nothing sent");
        assert!(took().is_empty(), "nothing told");
        t.focus(ImeMode::Disabled, false);
        assert_eq!(t.offer_counted(k, cmd), (true, 1), "the control");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
    }

    /// A chord held only by an app's item the view validates off is passed
    /// by with no search (PR 5 route item 9): Keep while the window's words
    /// disable it, and Remove (Cmd-Delete) while a field has the focus. The
    /// words are read as each key-down comes, so the same chords are
    /// searched and taken once Keep is on again and no field has the
    /// focus.
    fn the_view_passes_by_a_disabled_item_s_chord(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        WORDS.publish(!on(KEEP), 0);
        let lines = captured(tracing::Level::DEBUG, || {
            assert_eq!(t.offer_counted(k, cmd), (false, 0), "Keep off");
        });
        assert!(
            lines
                .iter()
                .any(|line| line.contains("passed a chord by") && line.contains(" why=Disabled")),
            "{lines:?}"
        );
        WORDS.publish(u64::MAX, 0);
        assert_eq!(t.offer_counted(k, cmd), (true, 1), "Keep on again");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        for mode in [ImeMode::Text, ImeMode::Password] {
            t.focus(mode, false);
            assert_eq!(t.offer_counted(delete, cmd), (false, 0), "{mode:?}");
        }
        t.focus(ImeMode::Disabled, false);
        assert_eq!(t.offer_counted(delete, cmd), (true, 1), "no field");
        assert_eq!(sent(), [(Command::App(REMOVE), true)]);
        assert_eq!(took().len(), 1);
    }

    /// A chord AppKit adds to the live menu after it was walked (an item
    /// outside the bar, Control-Cmd-F as older macOS's Enter Full Screen;
    /// the bar reserves the chord) reaches the view's offer, which takes
    /// it: its action runs and the press is told. Before the item is
    /// added, the chord is passed by with no search. Once it is removed
    /// the chord is still searched (a removal never makes a chord passed
    /// by until the menu is walked again), and declined.
    fn a_chord_appkit_adds_reaches_the_offer(t: &mut Fixture) {
        let Keys { f, k, .. } = t.keys;
        let ctrl_cmd = CGEventFlags::MaskCommand | CGEventFlags::MaskControl;
        t.focus(ImeMode::Disabled, false);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(f, ctrl_cmd), (false, 0), "not yet added");
        let (window, item) = t.add_system_item();
        assert_eq!(t.offer_counted(f, ctrl_cmd), (true, 1), "added: taken");
        assert_eq!(SYSTEM.replace(0), 1, "its action ran once");
        assert_eq!(took().len(), 1, "the press told");
        assert!(sent().is_empty(), "the view sent nothing");
        window.removeItem(&item);
        assert_eq!(t.offer_counted(f, ctrl_cmd), (false, 1), "removed");
        assert_eq!(SYSTEM.get(), 0);
    }

    /// A new bar is walked again: its first offer searches it, then its
    /// own chord (Fetch's Cmd-J) is taken, the old bar's Keep (Cmd-K) is
    /// passed by with no search, and an item AppKit added to it before the
    /// walk (Control-Cmd-F) reaches the offer. The first bar, put back, is
    /// walked again too.
    fn a_new_bar_is_walked_again(t: &mut Fixture) {
        let Keys { f, j, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        // Fetch, the six Edit items, Minimize and Close.
        t.install(&BAR2, 9);
        let (window, item) = t.add_system_item();
        assert_eq!(t.offer_counted(j, cmd), (true, 1), "Fetch, walked after");
        assert_eq!(sent(), [(Command::App(FETCH), true)]);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(k, cmd), (false, 0), "Keep is gone");
        let ctrl_cmd = cmd | CGEventFlags::MaskControl;
        assert_eq!(t.offer_counted(f, ctrl_cmd), (true, 1), "AppKit's item");
        assert_eq!(SYSTEM.replace(0), 1);
        assert_eq!(took().len(), 1);
        window.removeItem(&item);
        t.install(&BAR, 11);
        assert_eq!(t.offer_counted(j, cmd), (false, 1), "searched, then walked");
        assert_eq!(t.offer_counted(j, cmd), (false, 0), "Fetch is gone");
        assert_eq!(t.offer_counted(k, cmd), (true, 1), "Keep is back");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
    }

    /// A key equivalent set on an item already in the walked menu (as a
    /// user's App Shortcut arrives: AppKit writes it into the item) is
    /// merged from AppKit's change notice: Keep re-keyed to `j` takes
    /// Cmd-J through the offer, where Cmd-J was passed by before. A fresh
    /// bar is installed after, so the next check's walk drops Cmd-J.
    fn a_key_equivalent_set_after_the_walk_reaches_the_offer(t: &mut Fixture) {
        let Keys { j, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(j, cmd), (false, 0), "Cmd-J unheld");
        let (_, keep) = keep_item(&t.main);
        keep.setKeyEquivalent(&NSString::from_str("j"));
        let rekeyed = t.offer_counted(j, cmd);
        keep.setKeyEquivalent(&NSString::from_str("k"));
        assert_eq!(rekeyed, (true, 1), "Keep on Cmd-J");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(k, cmd), (true, 1), "Keep on Cmd-K again");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        // Cmd-J stays held (searched) until the next walk: a fresh bar.
        t.install(&BAR, 11);
    }

    /// A menu outside the bar (a context or pop-up menu, which the
    /// observer hears too) given an item whose key equivalent opens the
    /// table (two units) does not turn the prefilter off for the session:
    /// the next chord searches the main menu and walks it again, and the
    /// table is shut after; Cmd-J is passed by again.
    fn a_menu_outside_the_bar_leaves_the_table_shut(t: &mut Fixture) {
        let Keys { j, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(j, cmd), (false, 0), "Cmd-J unheld");
        let outside = NSMenu::new(mtm);
        // SAFETY: AppKit's initializer, with a fresh allocation and
        // non-nil strings; the item has no action.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str("Two units"),
                None,
                &NSString::from_str("ab"),
            )
        };
        outside.addItem(&item);
        assert_eq!(
            t.offer_counted(j, cmd),
            (false, 1),
            "searched, walked again"
        );
        let (_, open) = kui_host::app::menu_chords::state();
        assert!(!open, "the table is shut");
        assert_eq!(t.offer_counted(j, cmd), (false, 0), "Cmd-J passed by again");
    }

    /// A chord is looked up by both its key-down's strings
    /// (`charactersIgnoringModifiers` and `characters`), and passed by only
    /// when both miss. A layout that changes letters under Command types
    /// `c` (Copy's) or `k` (Keep's) where it otherwise types `j` or `t`,
    /// which no item holds: searched. An item on a digit with Shift, Control
    /// and Command, which AppKit keeps as it is (no localization), takes
    /// the typed Control-Shift-Cmd-7, whose characters with no modifiers
    /// are `&`; an item on Forward Delete (Apple's U+007F) takes the typed
    /// Forward Delete (U+F728): both through the offer. The control: the
    /// same strings, both `j`, are passed by.
    fn the_view_searches_a_chord_either_string_holds(t: &mut Fixture) {
        let Keys { j, k, seven, .. } = t.keys;
        let cmd = NSEventModifierFlags::Command;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_event(&strung("j", "j", j, cmd)), (false, 0), "j");
        for (typed, ignoring) in [("c", "j"), ("k", "t")] {
            let (_, searches) = t.offer_event(&strung(typed, ignoring, j, cmd));
            assert_eq!(searches, 1, "{typed} typed, {ignoring} ignoring modifiers");
            // AppKit's matcher on this layout may or may not take it: read
            // and drop what it did.
            sent();
            took();
        }
        let ctrl_cmd = CGEventFlags::MaskCommand | CGEventFlags::MaskControl;
        let (window, digit) = t.add_item(
            "7",
            cmd | NSEventModifierFlags::Control | NSEventModifierFlags::Shift,
            false,
        );
        let shifted = typed(seven, ctrl_cmd | CGEventFlags::MaskShift);
        assert_eq!(
            (
                shifted.characters().map(|c| c.to_string()),
                shifted.charactersIgnoringModifiers().map(|c| c.to_string())
            ),
            (Some("7".into()), Some("&".into())),
            "the typed strings differ"
        );
        assert_eq!(t.offer_event(&shifted), (true, 1), "Control-Shift-Cmd-7");
        assert_eq!(SYSTEM.replace(0), 1, "its action ran once");
        assert_eq!(took().len(), 1);
        window.removeItem(&digit);
        let (window, forward) = t.add_item("\u{7f}", cmd | NSEventModifierFlags::Control, true);
        assert_eq!(
            t.offer_counted(FORWARD_DELETE, ctrl_cmd),
            (true, 1),
            "Control-Cmd-Forward Delete"
        );
        assert_eq!(SYSTEM.replace(0), 1, "its action ran once");
        assert_eq!(took().len(), 1);
        window.removeItem(&forward);
        assert!(sent().is_empty(), "the view sent nothing");
    }

    /// With debug events on, a chord the view declined logs, as the same
    /// key-down reaches `keyDown:`, its whole dispatch from
    /// `performKeyEquivalent:`'s entry: the view's part and AppKit's own
    /// search after it add up to it. Cmd-J, which no item holds, is passed
    /// by (`how=Passed(Unheld)`); with the prefilter switched off (the A
    /// arm of the window's A/B) the view searches it (`how=Searched`). Cmd-K,
    /// which the offer takes, logs none, and neither does a key-down other
    /// than the one declined. Each declined key-down still reaches winit's
    /// view.
    fn a_declined_chord_s_whole_dispatch_is_logged(t: &mut Fixture) {
        let Keys { j, k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let forwarded = FORWARDED.get();
        let lines = captured(tracing::Level::DEBUG, || {
            let before = menu_searches();
            assert!(!t.dispatch(&typed(j, cmd)), "Cmd-J passed by");
            assert_eq!(menu_searches(), before, "no search by the view");
            kui_host::app::menu_chords::set_prefilter(false);
            assert!(!t.dispatch(&typed(j, cmd)), "Cmd-J searched");
            kui_host::app::menu_chords::set_prefilter(true);
            assert_eq!(menu_searches(), before + 1, "one search, prefilter off");
            assert!(t.dispatch(&typed(k, cmd)), "Cmd-K taken");
            // A key-down other than the one declined: Cmd-J declined, then
            // Cmd-Left's `keyDown:` alone.
            assert!(!t.view.offer_as_key(&typed(j, cmd)));
            let view: &AnyObject = &t.view;
            let other = typed(left, cmd);
            // SAFETY: the view's responder method: an event in, nothing out.
            let () = unsafe { msg_send![view, keyDown: &*other] };
        });
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        assert_eq!(
            FORWARDED.get() - forwarded,
            3,
            "each declined key-down forwarded"
        );
        let dispatches: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("a chord the view declined reached keyDown:"))
            .collect();
        assert_eq!(
            dispatches.len(),
            2,
            "one line per declined chord: {lines:?}"
        );
        for (line, how) in dispatches.iter().zip(["Passed(Unheld)", "Searched"]) {
            assert!(line.contains(&format!(" how={how}")), "{how}: {line:?}");
            assert!(
                line.contains(" chars=j") && line.contains(" offers=1"),
                "{line:?}"
            );
            let whole = field(line, "dispatch_micros");
            let parts = field(line, "view_micros") + field(line, "after_view_micros");
            assert!(
                parts <= whole && parts + 1 >= whole,
                "{how}: the parts add up to {parts} us, the dispatch took {whole} us: {line:?}"
            );
        }
    }

    /// The one search line in `lines`.
    fn search_line(lines: &[String]) -> &str {
        let searches: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("the menu's key-equivalent search returned"))
            .collect();
        assert_eq!(searches.len(), 1, "one line per search: {lines:?}");
        searches[0]
    }

    /// The whole number `name` holds in a debug line.
    fn field(line: &str, name: &str) -> u64 {
        let key = format!(" {name}=");
        let at = line
            .find(&key)
            .unwrap_or_else(|| panic!("{key:?} in {line:?}"))
            + key.len();
        let digits: String = line[at..]
            .chars()
            .take_while(char::is_ascii_digit)
            .collect();
        digits
            .parse()
            .unwrap_or_else(|_| panic!("{name} is a number in {line:?}"))
    }

    /// The search's three spans in `line` add up to its time, less at most
    /// 3 us (each span rounds down) and more by at most 1 us.
    fn spans_add_up(what: &str, line: &str) {
        let total = field(line, "micros");
        let spans = field(line, "search_to_action")
            + field(line, "action_micros")
            + field(line, "action_to_return");
        assert!(
            spans + 3 >= total && spans <= total + 1,
            "{what}: the spans add up to {spans} us, the search took {total} us: {line:?}"
        );
    }

    /// A click on `item`, as AppKit runs one: its action, `kuiCommand:`,
    /// sent to the view with the item as its sender.
    fn click(view: &TextViewRef, item: &NSMenuItem) {
        let target: &AnyObject = view;
        let sender: &AnyObject = item;
        // SAFETY: the view's action method, with its signature: an object
        // in, nothing out.
        let () = unsafe { msg_send![target, kuiCommand: sender] };
    }

    /// A shut view greys every item it answers.
    fn a_shut_view_greys_every_item(t: &mut Fixture) {
        t.focus(ImeMode::Text, true);
        t.view.shut();
        let Keys {
            a,
            c,
            k,
            v,
            z,
            delete,
            ..
        } = t.keys;
        for code in [z, c, v, a, k, delete] {
            assert!(!t.cmd(code), "key {code} greyed");
        }
    }

    /// Aim each item whose action the view answers at the view; how many
    /// were.
    fn aim(main: &NSMenu, view: &TextViewRef) -> usize {
        let target: &AnyObject = view;
        let mut aimed = 0;
        for at in 0..main.numberOfItems() {
            let menu = main
                .itemAtIndex(at)
                .and_then(|item| item.submenu())
                .expect("a menu of the bar");
            for at in 0..menu.numberOfItems() {
                let item = menu.itemAtIndex(at).expect("an item there");
                let Some(action) = item.action() else {
                    continue;
                };
                // SAFETY: NSObject's method, with its signature: a selector
                // in, a `BOOL` out.
                let answers: bool = unsafe { msg_send![target, respondsToSelector: action] };
                if answers {
                    // SAFETY: an item's target is weak, so the item never
                    // holds the view past its life.
                    unsafe { item.setTarget(Some(target)) };
                    aimed += 1;
                }
            }
        }
        aimed
    }

    /// The key codes of the keys the checks type, on this machine's
    /// layout.
    #[derive(Clone, Copy)]
    struct Keys {
        a: u16,
        c: u16,
        f: u16,
        j: u16,
        k: u16,
        m: u16,
        v: u16,
        w: u16,
        x: u16,
        z: u16,
        seven: u16,
        delete: u16,
        left: u16,
    }

    /// The Forward Delete key's code, the same on every layout.
    const FORWARD_DELETE: u16 = 117;

    impl Keys {
        /// Each key's code: the one whose typed key-down carries its
        /// character with Command held.
        fn find() -> Self {
            let code = |character: &str| {
                (0..=50)
                    .find(|&code| {
                        typed(code, CGEventFlags::MaskCommand)
                            .charactersIgnoringModifiers()
                            .is_some_and(|typed| typed.to_string() == character)
                    })
                    .unwrap_or_else(|| panic!("no key types {character:?} on this layout"))
            };
            Self {
                a: code("a"),
                c: code("c"),
                f: code("f"),
                j: code("j"),
                k: code("k"),
                m: code("m"),
                v: code("v"),
                w: code("w"),
                x: code("x"),
                z: code("z"),
                seven: code("7"),
                // The Delete key and the Left arrow are the same keys on
                // every layout.
                delete: 51,
                left: 123,
            }
        }
    }

    /// The key-down the key with `code` makes with `flags`, as AppKit makes
    /// one from the window server's `CGEvent` (kui-host's
    /// `tests/menu_bar.rs`): a menu passes such a key by a greyed item.
    fn typed(code: u16, flags: CGEventFlags) -> Retained<NSEvent> {
        key_down(code, flags, false)
    }

    /// A key-down of the key with `code` whose characters are `typed` and
    /// whose characters with no modifiers but Shift are `ignoring`, with
    /// `flags`: as a layout that changes them under Command makes one.
    fn strung(
        typed: &str,
        ignoring: &str,
        code: u16,
        flags: NSEventModifierFlags,
    ) -> Retained<NSEvent> {
        let typed = NSString::from_str(typed);
        let ignoring = NSString::from_str(ignoring);
        // SAFETY: NSEvent's class factory, with its signature: a key-down's
        // type (10), a point, flags, a time, a window number, a nil
        // context, two strings, a `BOOL` and a key code in, an event out.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: 10usize,
                location: objc2_foundation_03::NSPoint::new(0.0, 0.0),
                modifierFlags: flags,
                timestamp: 0.0f64,
                windowNumber: 0isize,
                context: std::ptr::null::<AnyObject>(),
                characters: &*typed,
                charactersIgnoringModifiers: &*ignoring,
                isARepeat: false,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    /// A held key's repeat of the key with `code`, typed with `flags`.
    fn repeated(code: u16, flags: CGEventFlags) -> Retained<NSEvent> {
        key_down(code, flags, true)
    }

    /// A key-down of the key with `code` typed with `flags`, a held key's
    /// repeat when `repeat`.
    fn key_down(code: u16, flags: CGEventFlags, repeat: bool) -> Retained<NSEvent> {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("a key event");
        CGEvent::set_flags(Some(&event), flags);
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::KeyboardEventAutorepeat,
            i64::from(repeat),
        );
        NSEvent::eventWithCGEvent(&event).expect("AppKit's key event")
    }
}
