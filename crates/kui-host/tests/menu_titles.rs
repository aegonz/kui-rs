//! The window's run-time menu titles as the text view shows them: Undo's
//! and Redo's action names and enabled bits, and a retitled item's title
//! (`kui_types::Item::retitled`), published by the window
//! (`MenuTitles::publish`, as kui-core's take hands them over) and read as
//! the menu opens.
//!
//! AppKit's menus and views are main-thread objects, so this test runs
//! without the test harness (`harness = false`), as `tests/menu_view.rs`
//! does: it makes the shared application but never runs it and opens no
//! window. The view is installed over a view in no window, the bar's items
//! are aimed at it, and a menu opens as `-[NSMenu update]` validates its
//! items; a typed chord is offered through the view's testing hook
//! (`TextView::offer_as_key`), under each arm the view fires an item by
//! (`menu_fire`). The counts are the menu side's own
//! (`menu_titles::counts`). It checks:
//! - `retitle_on_change_only`: a published "Categorize" shows as AppKit's
//!   formatter titles it ("Undo Categorize" in English) at the next open,
//!   with one lock and one `setTitle:`; a second open with no change makes
//!   none; an empty name shows the declared title ("Undo"), which no
//!   formatter makes;
//! - `retitle_follows_newest`: two publishes between opens show the
//!   second; an open in the middle of a publish (its entries written, its
//!   generation not yet bumped) shows the one before, and the next open
//!   the new one;
//! - `undo_enabled_follows_history`: at rest Undo and Redo each grey with
//!   nothing to undo or redo and enable with something;
//! - `offer_fails_open`: while the view offers Cmd-Z and Shift-Cmd-Z, Undo
//!   and Redo answer yes with bits that say nothing can be undone, and send
//!   their commands (the window's thread decides; it beeps when nothing
//!   can be undone). Each item's chords follow an open that greyed it: the
//!   route (`send`) mirrors no yes into the item (no `setEnabled:`,
//!   `menu_fire::flips`; the item stays greyed until the next open), the
//!   `item` arm one per open-then-chord cycle, as
//!   `performActionForItemAtIndex:` obeys it, and none for a second chord;
//! - `validation_after_act_never_retitles`: a validation of Undo that the
//!   chord's action sets off, after the view's `act` took the offered
//!   key-down and still inside the offer, makes no title call under any
//!   arm (the thread's offer depth); the same validation outside an offer
//!   retitles;
//! - `retitled_app_item`: a retitled item shows its title with its hint
//!   after it, and its declared title again for an empty one;
//! - `chord_never_retitles`: a chord offered after a title change, under
//!   each arm, loads no generation, takes no lock and calls no
//!   `setTitle:`, nor does AppKit's own search of the main menu; the next
//!   open retitles;
//! - `foreign_retitle_restored`: an item another responder retitled shows
//!   KUI's title again at the next open, with no lock and no title
//!   composed;
//! - `per_entry_titles`: a change to one retitled item retitles that item
//!   only, composing one title;
//! - `key_window_change`: two windows' titles, with equal stamps, each show
//!   as its window becomes key (an entry the other never set shows its
//!   declared title), with one lock per change of window;
//! - `contended_open_keeps_titles`: an open while another thread holds the
//!   window's slot (a publish in progress) waits for nothing: it takes no
//!   lock and keeps the titles shown, and the next open copies the change.
//!
//! The cost rows `menu/chord_no_retitle`, `menu/open_unchanged` and
//! `menu/open_changed` are the counts asserted above, and their timings
//! print as advisory lines (`advisory menu/...`): one validation of Undo
//! on the chord's path and at rest with nothing changed, each beside
//! Paste's (which reads no title) as today's, and one open of the Edit
//! menu with Undo's title changed. `menu/chord_no_retitle` counts no title
//! work on every arm, and on the route (`send`) no `setEnabled:` either:
//! its key press touches no AppKit state (`offer_fails_open`). Under the
//! `menu` arm AppKit's own `performKeyEquivalent:` updates the item, which
//! is AppKit's to do, not KUI's.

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
    use std::rc::Rc;
    use std::sync::LazyLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use kui_host::app::ime_slot::ime_slot;
    use kui_host::app::menu::{CommandWords, MenuBar};
    use kui_host::app::menu_chords;
    use kui_host::app::menu_fire::{self, Fire};
    use kui_host::app::menu_titles::{self, MenuTitles, TitleCounts};
    use kui_host::app::quit::QuitRequests;
    use kui_host::input::{KeyNotes, KeyTime, TextFrom, TextInputEvent};
    use kui_host::window::text_view::{TextHost, TextView, TextViewRef};
    use kui_types::{
        CheckedBar, Command, CommandId, CommandIndex, ImeSnapshot, Item, Menu, MenuText, TextEntry,
        assert_bar, plain,
    };
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, Sel};
    use objc2_06::{MainThreadMarker, MainThreadOnly, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSEvent, NSMenu, NSMenuItem, NSView};
    use objc2_core_graphics_03::{CGEvent, CGEventFlags};
    use objc2_foundation_03::{NSString, NSUndoManager};

    /// Retitled, with a hint.
    const TOTALS: CommandId = CommandId(1);
    /// Retitled.
    const SYNC: CommandId = CommandId(2);

    const BAR: CheckedBar = assert_bar(&[
        Menu::app(&[]),
        Menu::Edit,
        Menu::new(
            plain("View"),
            &[
                Item::new(plain("Show Totals"), TOTALS).hint("B").retitled(),
                Item::new(plain("Sync"), SYNC).retitled(),
            ],
        ),
    ]);

    /// The entries the window publishes.
    const UNDO: usize = CommandIndex::UNDO_TITLE;
    const REDO: usize = CommandIndex::REDO_TITLE;

    fn entry(id: CommandId) -> usize {
        BAR.index().title_entry(id).expect("a retitled item")
    }

    /// The window's titles, as its UI thread publishes them.
    static TITLES: LazyLock<MenuTitles> = LazyLock::new(MenuTitles::new);

    /// A second window's ([`SECOND`]).
    static TITLES_B: LazyLock<MenuTitles> = LazyLock::new(MenuTitles::new);

    /// The second window is key: the view reads its titles.
    static SECOND: AtomicBool = AtomicBool::new(false);

    /// The window's menu words: every item enabled.
    static WORDS: CommandWords = CommandWords::new();

    thread_local! {
        /// Each command the view sent, in order.
        static SENT: RefCell<Vec<Command>> = const { RefCell::new(Vec::new()) };
        /// Run as the window's side takes a command: inside the action the
        /// view ran, after its `act` took the offered key-down.
        static ON_COMMAND: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
    }

    /// The commands sent since the last look.
    fn sent() -> Vec<Command> {
        SENT.with(|sent| std::mem::take(&mut *sent.borrow_mut()))
    }

    /// The window's side: it notes the commands and holds the titles.
    struct Host;

    impl TextHost for Host {
        fn make_calls(&self) -> u32 {
            0
        }

        fn send(&self, _input: TextInputEvent, _from: TextFrom) -> TextEntry {
            TextEntry::fresh(1)
        }

        fn command(
            &self,
            command: Command,
            _text: String,
            _seen: u32,
            _repeat: bool,
            _key: Option<KeyTime>,
        ) {
            SENT.with(|sent| sent.borrow_mut().push(command));
            ON_COMMAND.with_borrow(|run| {
                if let Some(run) = run {
                    run();
                }
            });
        }

        fn read_clipboard(&self) -> Option<String> {
            None
        }

        fn menu_took(&self, _at: KeyTime) {}

        fn commands(&self) -> &CommandWords {
            &WORDS
        }

        fn titles(&self) -> &MenuTitles {
            if SECOND.load(Ordering::Relaxed) {
                &TITLES_B
            } else {
                &TITLES
            }
        }
    }

    /// The bar's menus and items the checks read, the view, and the stamps
    /// the window gives its writes.
    struct Fixture {
        main: Retained<NSMenu>,
        edit: Retained<NSMenu>,
        view_menu: Retained<NSMenu>,
        undo: Retained<NSMenuItem>,
        redo: Retained<NSMenuItem>,
        paste: Retained<NSMenuItem>,
        totals: Retained<NSMenuItem>,
        sync: Retained<NSMenuItem>,
        view: TextViewRef,
        /// The Z key's code on this machine's layout.
        z: u16,
        /// AppKit's formatter, as the bar's own composes the prefix.
        formatter: Retained<NSUndoManager>,
        /// The window's last stamp.
        stamp: u32,
    }

    impl Fixture {
        /// Publish the Edit pair's bits and `changed`, each entry with the
        /// window's next stamp, as the window's step does.
        fn publish(&mut self, edit: u8, changed: &[(usize, &str)]) {
            TITLES.publish_between(edit, self.stamped(changed), || {});
        }

        fn stamped(&mut self, changed: &[(usize, &str)]) -> Vec<(usize, MenuText, u32)> {
            changed
                .iter()
                .map(|&(entry, text)| {
                    self.stamp += 1;
                    (entry, MenuText::new(text), self.stamp)
                })
                .collect()
        }

        /// Open the bar's Edit and View menus: AppKit validates their
        /// items. The menu side's counts it took.
        fn open(&self) -> TitleCounts {
            let before = menu_titles::counts();
            self.edit.update();
            self.view_menu.update();
            menu_titles::counts() - before
        }

        /// Undo's title for the action `name`, as AppKit's formatter makes
        /// it (trimmed: it keeps the space before an empty name).
        fn undo_title(&self, name: &str) -> String {
            let name = NSString::from_str(name);
            let title = self.formatter.undoMenuTitleForUndoActionName(&name);
            title.to_string().trim().to_owned()
        }

        /// Redo's.
        fn redo_title(&self, name: &str) -> String {
            let name = NSString::from_str(name);
            let title = self.formatter.redoMenuTitleForUndoActionName(&name);
            title.to_string().trim().to_owned()
        }

        /// The view's offer of the Z key typed with `flags`, as
        /// `performKeyEquivalent:` offers it in a key window: whether the
        /// menu took it, and the menu side's counts it took.
        fn offer_z(&self, flags: CGEventFlags) -> (bool, TitleCounts) {
            let before = menu_titles::counts();
            let taken = self.view.offer_as_key(&typed(self.z, flags));
            (taken, menu_titles::counts() - before)
        }
    }

    /// No work on the menu side.
    const NONE: TitleCounts = TitleCounts {
        loads: 0,
        locks: 0,
        composed: 0,
        formatted: 0,
        set_titles: 0,
    };

    fn title(item: &NSMenuItem) -> String {
        item.title().to_string()
    }

    /// The view's `validateMenuItem:` of `item`, as AppKit asks it.
    fn validate(view: &TextView, item: &NSMenuItem) -> bool {
        let target: &AnyObject = view;
        // SAFETY: the view's `validateMenuItem:`, with its signature.
        unsafe { msg_send![target, validateMenuItem: item] }
    }

    /// The arms a chord may fire by.
    const ARMS: [Fire; 3] = [Fire::Menu, Fire::Item, Fire::Send];

    /// A published action name shows at the next open, once; an empty one
    /// shows the declared title.
    fn retitle_on_change_only(t: &mut Fixture) {
        let categorize = t.undo_title("Categorize");
        assert!(
            categorize.contains("Categorize"),
            "AppKit's formatter keeps the name: {categorize:?}"
        );
        println!("formatter: {categorize:?}, {:?}", t.undo_title(""));
        t.publish(0b01, &[(UNDO, "Categorize")]);
        let counts = t.open();
        assert_eq!(title(&t.undo), categorize);
        assert_eq!(
            counts,
            TitleCounts {
                loads: 4,
                locks: 1,
                composed: 1,
                formatted: 1,
                set_titles: 1,
            },
            "one load per retitled item, one lock, Undo's title alone"
        );
        let counts = t.open();
        assert_eq!(title(&t.undo), categorize, "kept");
        assert_eq!(
            counts,
            TitleCounts { loads: 4, ..NONE },
            "open_unchanged: no lock, no title call"
        );
        // An empty name shows the declared title, with no formatter's
        // title made: its "%@" left empty reads wrong where the name does
        // not come last.
        t.publish(0b01, &[(UNDO, "")]);
        let counts = t.open();
        assert_eq!(title(&t.undo), "Undo", "the declared title");
        assert_eq!(title(&t.redo), "Redo", "Redo's untouched");
        assert_eq!((counts.composed, counts.formatted), (1, 0));
        t.publish(0b11, &[(REDO, "Move")]);
        t.open();
        assert_eq!(title(&t.redo), t.redo_title("Move"));
        t.publish(0b11, &[(REDO, "")]);
        let counts = t.open();
        assert_eq!(title(&t.redo), "Redo", "an empty Redo name");
        assert_eq!((counts.composed, counts.formatted), (1, 0));
        t.publish(0b11, &[(REDO, "Categorize")]);
        t.open();
        assert_eq!(title(&t.redo), t.redo_title("Categorize"), "Redo's name");
    }

    /// The newest publish shows; an open inside a publish shows the one
    /// before, never a generation with entries older than it.
    fn retitle_follows_newest(t: &mut Fixture) {
        t.publish(0b01, &[(UNDO, "Move")]);
        t.publish(0b01, &[(UNDO, "Paint")]);
        t.open();
        assert_eq!(title(&t.undo), t.undo_title("Paint"), "the second");
        let erase = t.stamped(&[(UNDO, "Erase")]);
        let paint = t.undo_title("Paint");
        TITLES.publish_between(0b01, erase, || {
            t.open();
            assert_eq!(title(&t.undo), paint, "mid-publish: the one before");
        });
        t.open();
        assert_eq!(title(&t.undo), t.undo_title("Erase"), "then the new one");
    }

    /// At rest, Undo and Redo follow the window's history bits.
    fn undo_enabled_follows_history(t: &mut Fixture) {
        for (edit, undo, redo) in [
            (0b00, false, false),
            (0b01, true, false),
            (0b10, false, true),
            (0b11, true, true),
        ] {
            t.publish(edit, &[]);
            t.open();
            assert_eq!(
                (t.undo.isEnabled(), t.redo.isEnabled()),
                (undo, redo),
                "bits {edit:#04b}"
            );
            assert!(t.paste.isEnabled(), "Paste reads no history");
        }
    }

    /// Offered, Undo and Redo take their chords whatever the bits say.
    /// Each item's open-then-chord cycle starts from an open that greyed
    /// it: the route (`send`) flips no item's enabled state, the `item` arm
    /// flips it once and not again for a second chord, and the view leaves
    /// the `menu` arm's item to AppKit's own search.
    fn offer_fails_open(t: &mut Fixture) {
        let shift_cmd = CGEventFlags::MaskCommand | CGEventFlags::MaskShift;
        let (undo, redo) = (t.undo.clone(), t.redo.clone());
        let arm = menu_fire::fire();
        for fire in ARMS {
            assert!(menu_fire::set_fire(fire), "a testing build's switch");
            // One `setEnabled:` per open-then-chord cycle on the `item` arm
            // only.
            let flips = u32::from(fire == Fire::Item);
            let items = [
                (CGEventFlags::MaskCommand, Command::Undo, &undo, "Cmd-Z"),
                (shift_cmd, Command::Redo, &redo, "Shift-Cmd-Z"),
            ];
            for (flags, command, item, chord) in items {
                t.publish(0b00, &[]);
                t.open();
                assert!(!item.isEnabled(), "{fire:?}: the control: greyed at rest");
                for (again, flipped) in [("", flips), (" again", 0)] {
                    let (before, searches) = (menu_fire::flips(), menu_chords::main_searches());
                    let (taken, _) = t.offer_z(flags);
                    assert!(taken, "{fire:?}: {chord}{again} taken with no history");
                    assert_eq!(
                        menu_chords::main_searches() - searches,
                        u32::from(fire == Fire::Menu),
                        "{fire:?}: {chord}{again}: the menu's own search under `menu` only"
                    );
                    assert_eq!(
                        menu_fire::flips() - before,
                        flipped,
                        "{fire:?}: {chord}{again}'s setEnabled: calls"
                    );
                    assert_eq!(sent(), [command], "{fire:?}: {chord}{again}");
                }
                if fire == Fire::Send {
                    assert!(
                        !item.isEnabled(),
                        "the route: {chord}'s item untouched, greyed until the next open"
                    );
                }
                println!(
                    "{fire:?}: {chord}'s item after its chords: {}",
                    if item.isEnabled() { "on" } else { "greyed" }
                );
            }
        }
        menu_fire::set_fire(arm);
    }

    /// A validation the chord's action sets off, after the view's `act`
    /// took the offered key-down and still inside the offer (an action
    /// that validates as it runs: a key-window change, the bar's highlight
    /// of the item), makes no title call under any arm. The control: the
    /// same validation outside an offer retitles.
    fn validation_after_act_never_retitles(t: &mut Fixture) {
        t.publish(0b01, &[(UNDO, "Before")]);
        t.open();
        t.publish(0b01, &[(UNDO, "Rename")]);
        let before = t.undo_title("Before");
        let validated = Rc::new(Cell::new(None));
        let (view, undo, seen) = (t.view.clone(), t.undo.clone(), Rc::clone(&validated));
        ON_COMMAND.set(Some(Box::new(move || {
            seen.set(Some(validate(&view, &undo)));
        })));
        let arm = menu_fire::fire();
        for fire in ARMS {
            assert!(menu_fire::set_fire(fire), "a testing build's switch");
            let (taken, counts) = t.offer_z(CGEventFlags::MaskCommand);
            assert!(taken, "{fire:?}: Cmd-Z taken");
            assert_eq!(sent(), [Command::Undo], "{fire:?}");
            assert_eq!(
                validated.take(),
                Some(true),
                "{fire:?}: the action validated Undo, on"
            );
            assert_eq!(counts, NONE, "{fire:?}: a validation after act");
            assert_eq!(title(&t.undo), before, "{fire:?}: not retitled");
        }
        menu_fire::set_fire(arm);
        ON_COMMAND.set(None);
        let at = menu_titles::counts();
        assert!(validate(&t.view, &t.undo));
        let counts = menu_titles::counts() - at;
        assert_eq!(
            title(&t.undo),
            t.undo_title("Rename"),
            "the control: retitled outside an offer"
        );
        assert_eq!(counts.set_titles, 1, "the control");
    }

    /// A retitled item shows its title and its hint; an empty title shows
    /// the declared one.
    fn retitled_app_item(t: &mut Fixture) {
        assert_eq!(title(&t.totals), "Show Totals (B)", "declared, at first");
        t.publish(0, &[(entry(TOTALS), "Hide Totals")]);
        t.open();
        assert_eq!(title(&t.totals), "Hide Totals (B)", "with its hint");
        assert_eq!(title(&t.sync), "Sync", "the other untouched");
        t.publish(0, &[(entry(TOTALS), "")]);
        t.open();
        assert_eq!(title(&t.totals), "Show Totals (B)", "declared again");
    }

    /// A chord offered after a change makes no title work; the next open
    /// retitles.
    fn chord_never_retitles(t: &mut Fixture) {
        t.publish(0b01, &[(UNDO, "Before")]);
        t.open();
        t.publish(0b01, &[(UNDO, "Rename")]);
        let before = t.undo_title("Before");
        let arm = menu_fire::fire();
        for fire in ARMS {
            assert!(menu_fire::set_fire(fire), "a testing build's switch");
            let (taken, counts) = t.offer_z(CGEventFlags::MaskCommand);
            assert!(taken, "{fire:?}: Cmd-Z taken");
            assert_eq!(sent(), [Command::Undo], "{fire:?}");
            assert_eq!(counts, NONE, "{fire:?}: chord_no_retitle");
            assert_eq!(title(&t.undo), before, "{fire:?}: not retitled");
        }
        menu_fire::set_fire(arm);
        let before_search = menu_titles::counts();
        let cmd_z = typed(t.z, CGEventFlags::MaskCommand);
        assert!(
            t.main.performKeyEquivalent(&cmd_z),
            "AppKit's search: Cmd-Z"
        );
        assert_eq!(sent(), [Command::Undo], "AppKit's own search");
        assert_eq!(
            menu_titles::counts() - before_search,
            NONE,
            "AppKit's own search"
        );
        assert_eq!(title(&t.undo), before, "not retitled by AppKit's search");
        let counts = t.open();
        assert_eq!(title(&t.undo), t.undo_title("Rename"), "the next open");
        assert_eq!(counts.set_titles, 1);
    }

    /// An item another responder retitled shows KUI's title again at the
    /// next open, with the stamp unchanged: no lock, nothing composed.
    fn foreign_retitle_restored(t: &mut Fixture) {
        t.publish(0b01, &[(UNDO, "Categorize")]);
        t.open();
        let categorize = t.undo_title("Categorize");
        assert_eq!(title(&t.undo), categorize);
        t.undo.setTitle(&NSString::from_str("Undo Typing"));
        let counts = t.open();
        assert_eq!(title(&t.undo), categorize, "restored");
        assert_eq!(
            counts,
            TitleCounts {
                loads: 4,
                set_titles: 1,
                ..NONE
            },
            "one setTitle:, no lock, nothing composed"
        );
    }

    /// A change to one retitled item retitles that item only.
    fn per_entry_titles(t: &mut Fixture) {
        t.publish(
            0,
            &[(entry(TOTALS), "Hide Totals"), (entry(SYNC), "Sync Now")],
        );
        t.open();
        assert_eq!(title(&t.totals), "Hide Totals (B)");
        assert_eq!(title(&t.sync), "Sync Now");
        t.publish(0, &[(entry(SYNC), "Syncing")]);
        let counts = t.open();
        assert_eq!(title(&t.sync), "Syncing");
        assert_eq!(title(&t.totals), "Hide Totals (B)", "kept");
        assert_eq!(
            counts,
            TitleCounts {
                loads: 4,
                locks: 1,
                composed: 1,
                set_titles: 1,
                ..NONE
            },
            "open_changed: Sync's title alone"
        );
    }

    /// Each window's titles show as it becomes key, its stamps read as its
    /// own: the second window's equal stamp is a different title.
    fn key_window_change(t: &mut Fixture) {
        let stamp = t.stamp + 1;
        t.stamp += 2;
        let moved = [
            (UNDO, MenuText::new("Move"), stamp),
            (entry(SYNC), MenuText::new("Sync Now"), stamp + 1),
        ];
        TITLES.publish_between(0b01, moved, || {});
        TITLES_B.publish_between(0b01, [(UNDO, MenuText::new("Paint"), stamp)], || {});
        t.open();
        assert_eq!(title(&t.undo), t.undo_title("Move"), "the first window's");
        assert_eq!(title(&t.sync), "Sync Now");
        SECOND.store(true, Ordering::Relaxed);
        let counts = t.open();
        assert_eq!(title(&t.undo), t.undo_title("Paint"), "the second window's");
        assert_eq!(title(&t.sync), "Sync", "never set there: declared");
        assert_eq!(counts.locks, 1, "one lock for the change of window");
        SECOND.store(false, Ordering::Relaxed);
        let counts = t.open();
        assert_eq!(title(&t.undo), t.undo_title("Move"), "the first again");
        assert_eq!(title(&t.sync), "Sync Now");
        assert_eq!(counts.locks, 1, "one lock back");
    }

    /// An open while the window's slot is held on another thread (its
    /// publish) waits for nothing: no lock taken, the titles shown kept.
    /// The next open copies the change.
    fn contended_open_keeps_titles(t: &mut Fixture) {
        t.publish(0b01, &[(UNDO, "Before")]);
        t.open();
        let before = t.undo_title("Before");
        assert_eq!(title(&t.undo), before);
        t.publish(0b01, &[(UNDO, "After")]);
        let (held_tx, held_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let counts = std::thread::scope(|scope| {
            scope.spawn(move || {
                TITLES.holding(|| {
                    held_tx.send(()).expect("the main thread waits");
                    // Held until the open is done; a waiting open would
                    // get the lock only after this times out.
                    let _ = done_rx.recv_timeout(Duration::from_secs(10));
                });
            });
            held_rx.recv().expect("the slot held");
            let counts = t.open();
            let _ = done_tx.send(());
            counts
        });
        assert_eq!(title(&t.undo), before, "kept while the slot is held");
        assert_eq!(
            counts,
            TitleCounts { loads: 4, ..NONE },
            "no lock waited for, nothing composed"
        );
        let counts = t.open();
        assert_eq!(title(&t.undo), t.undo_title("After"), "the next open");
        assert_eq!((counts.locks, counts.set_titles), (1, 1));
    }

    /// The cost rows' advisory timings (a debug build's: the counts above
    /// are the gates).
    fn advisory_timings(t: &mut Fixture) {
        const RUNS: u32 = 2_000;
        let cmd_z = typed(t.z, CGEventFlags::MaskCommand);
        let per = |run: &mut dyn FnMut()| {
            let at = Instant::now();
            for _ in 0..RUNS {
                run();
            }
            at.elapsed().as_nanos() / u128::from(RUNS)
        };
        t.publish(0b01, &[(UNDO, "Steady")]);
        t.open();
        let view = &t.view;
        let before = menu_titles::counts();
        let chord_undo = per(&mut || assert!(view.validate_offering(&cmd_z, &t.undo)));
        let chord_paste = per(&mut || assert!(view.validate_offering(&cmd_z, &t.paste)));
        assert_eq!(menu_titles::counts() - before, NONE, "the chord's path");
        println!(
            "advisory menu/chord_no_retitle: Undo {chord_undo} ns, Paste {chord_paste} ns a validation"
        );
        let before = menu_titles::counts();
        let rest_undo = per(&mut || assert!(validate(view, &t.undo)));
        let rest_paste = per(&mut || assert!(validate(view, &t.paste)));
        let counts = menu_titles::counts() - before;
        assert_eq!((counts.locks, counts.set_titles), (0, 0), "unchanged");
        println!(
            "advisory menu/open_unchanged: Undo {rest_undo} ns, Paste {rest_paste} ns a validation"
        );
        let mut flip = false;
        let mut stamp = t.stamp;
        let changed = per(&mut || {
            flip = !flip;
            stamp += 1;
            let name = MenuText::from_static(if flip { "Left" } else { "Right" });
            TITLES.publish_between(0b01, [(UNDO, name, stamp)], || {});
            assert!(validate(view, &t.undo));
        });
        t.stamp = stamp;
        println!("advisory menu/open_changed: {changed} ns a changed item (publish included)");
    }

    /// A check, by its name.
    type Check = (&'static str, fn(&mut Fixture));

    const CHECKS: [Check; 12] = [
        ("retitle_on_change_only", retitle_on_change_only),
        ("retitle_follows_newest", retitle_follows_newest),
        ("undo_enabled_follows_history", undo_enabled_follows_history),
        ("offer_fails_open", offer_fails_open),
        (
            "validation_after_act_never_retitles",
            validation_after_act_never_retitles,
        ),
        ("retitled_app_item", retitled_app_item),
        ("chord_never_retitles", chord_never_retitles),
        ("foreign_retitle_restored", foreign_retitle_restored),
        ("per_entry_titles", per_entry_titles),
        ("key_window_change", key_window_change),
        ("contended_open_keeps_titles", contended_open_keeps_titles),
        ("advisory_timings", advisory_timings),
    ];

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let quit = QuitRequests::install(|_| {}).expect("installed on the main thread");
        let bar = MenuBar::install(&BAR, quit);
        let main = app.mainMenu().expect("the bar is the main menu");
        // SAFETY: NSView's initializer on a fresh allocation.
        let root: Retained<NSView> = unsafe { msg_send![NSView::alloc(mtm), init] };
        let (slot, _tx) = ime_slot(ImeSnapshot::NONE);
        let view = TextView::install_headless(&root, KeyNotes::new(), Box::new(Host), slot)
            .expect("on the main thread");
        let submenu = |title: &str| {
            main.itemWithTitle(&NSString::from_str(title))
                .and_then(|item| item.submenu())
                .unwrap_or_else(|| panic!("the bar's {title} menu"))
        };
        let edit = submenu("Edit");
        let view_menu = submenu("View");
        let by_action = |menu: &NSMenu, action: Sel| {
            (0..menu.numberOfItems())
                .filter_map(|at| menu.itemAtIndex(at))
                .find(|item| item.action() == Some(action))
                .expect("the item")
        };
        let undo = by_action(&edit, sel!(undo:));
        let redo = by_action(&edit, sel!(redo:));
        let paste = by_action(&edit, sel!(paste:));
        let totals = view_menu.itemAtIndex(0).expect("Show Totals");
        let sync = view_menu.itemAtIndex(1).expect("Sync");
        for menu in [&edit, &view_menu] {
            for at in 0..menu.numberOfItems() {
                let item = menu.itemAtIndex(at).expect("an item there");
                let target: &AnyObject = &view;
                // SAFETY: an item's target is weak, so the item never holds
                // the view past its life.
                unsafe { item.setTarget(Some(target)) };
            }
        }
        let mut t = Fixture {
            main,
            edit,
            view_menu,
            undo,
            redo,
            paste,
            totals,
            sync,
            view,
            z: z_key(),
            formatter: NSUndoManager::new(mtm),
            stamp: 0,
        };
        for (name, check) in CHECKS {
            autoreleasepool(|_| check(&mut t));
            assert!(sent().is_empty(), "{name}: every command read");
            println!("test menu_titles::{name} ... ok");
        }
        let passed = CHECKS.len();
        drop(t);
        drop(bar);
        drop(root);
        println!(
            "test result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
        );
    }

    /// The code of the key that types "z" with Command on this machine's
    /// layout.
    fn z_key() -> u16 {
        (0..=50)
            .find(|&code| {
                typed(code, CGEventFlags::MaskCommand)
                    .charactersIgnoringModifiers()
                    .is_some_and(|typed| typed.to_string() == "z")
            })
            .expect("a key types z on this layout")
    }

    /// The key-down the key with `code` makes with `flags`, as AppKit makes
    /// one from the window server's `CGEvent`.
    fn typed(code: u16, flags: CGEventFlags) -> Retained<NSEvent> {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("a key event");
        CGEvent::set_flags(Some(&event), flags);
        NSEvent::eventWithCGEvent(&event).expect("AppKit's key event")
    }
}
