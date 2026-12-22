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
//! - while a field, a password field too, has the focus, a typed Cmd-Delete
//!   and Cmd-Return pass the menu by, though Remove (Cmd-Backspace) and
//!   Send (Cmd-Return) hold them; the open menu shows both on, and a click
//!   sends their commands; with no field the keys do too; Keep (Cmd-K)
//!   sends its own in both;
//! - a password field greys Cut and Copy, even with a selection, and
//!   leaves Paste on, which carries the owed calls' number too;
//! - the window's menu words grey any of the app's items, whose typed
//!   chord the menu then passes by, and set its check mark;
//! - a click on an item the words disabled after the menu validated it (a
//!   menu left open across the change) sends nothing, and the same click
//!   while they enable it sends its command;
//! - the app menu's own item, after About, carries its place in its tag,
//!   shows its hint after its title with no key equivalent, is greyed by
//!   the words and sends its command when on;
//! - the window's Minimize and Close are greyed in a view with no window;
//! - with debug events on, a search's debug line carries its stamps (the
//!   key-down to the search, the search to the action, the action, and
//!   the action to the return), which add up to the search's time, the
//!   view's validations (which set no check mark), the chord's
//!   characters, the action, what the view decided and the item's title, a
//!   held app chord's swallowed repeat's too, and an Edit chord's offer
//!   (Copy); with them off, no line;
//! - the view searches the menu only for a chord its live items could take
//!   (F-564): a chord no item holds is passed by with no search, held or
//!   repeated, and so is one held only by an app's item the view validates
//!   off (the window disabled it, or a field keeps its chord); a bar's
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
//!   search after it, which add up, the view's part at least its pass or
//!   search line's time), passed by, passed by and skipped, or, with the
//!   prefilter switched off, searched; a chord the offer took, and a
//!   different key-down, log none; the view's own pass and search lines
//!   are timed apart (`log_micros`) and left out of its part and of the
//!   whole (each line made to take 2 ms);
//! - text with no UTF-8 form (a lone UTF-16 surrogate, F-754) reaches a
//!   field through `insertText:`, plain or attributed, and
//!   `setMarkedText:` with U+FFFD in the surrogate's place, one unit as it
//!   was, so the mark's length and selection stay AppKit's; a key-down whose
//!   strings have none is searched and logs them empty in the view's
//!   search and dispatch lines, and an item titled with none logs its
//!   title empty;
//! - a key-down, key-up or Cmd-period whose strings have no UTF-8 form
//!   reaches winit's view as a copy winit reads with U+FFFD in each lone
//!   surrogate's place, through winit's own objc2 line as winit 0.30 reads
//!   it (F-769), its other fields kept; Cmd-period's as a key-down; a key
//!   whose strings read reaches it uncopied;
//! - the main menu skips its own search of a key-down the view passed by
//!   on fixed keys (Cmd-Left and its repeat, Cmd-Right, Cmd-Delete in a
//!   field): neither the view nor the main menu searches, and the key
//!   reaches `keyDown:`; a held chord is still taken, the view's own search
//!   running through the main menu's override;
//! - the mark answers only the key-down the view passed by: a fresh
//!   key-down of the same chord is searched until the view passes it, a
//!   mark nobody took skips no later key-down, and `keyDown:` and the
//!   view's next `performKeyEquivalent:` drop it;
//! - the view's own search is never skipped: a mark the same key-down
//!   left at an earlier entry is dropped before the view searches it
//!   (the focus left the field, or the app became active, between the
//!   entries), and the search runs through the main menu;
//! - no mark for a chord the view searched (taken or declined) or did not
//!   offer, nor for a letter chord (Cmd-J), nor for a key-down whose string
//!   is empty or two units (those are searched);
//! - a key-down the view passes by with a fixed key in one of its strings
//!   only (Control-Cmd-M types Return but is `m` with no modifiers; a
//!   layout's arrow on a letter key, or a letter on an arrow key) is never
//!   marked, and the main menu searches it: the skip needs both strings;
//! - the dev switch: off, the view and the main menu both search; table,
//!   only the main menu; shadow, the main menu still searches, and warns
//!   when it took a chord the skip would have lost (a delegate set on a
//!   walked menu after its walk, which the skip does lose);
//! - a menu whose delegate answers for its items, and a menu with no
//!   delegate that adds its item as a search updates it, open the table:
//!   their fixed-key chord is searched and taken, never skipped; so do a
//!   menu whose class overrides only `numberOfItems`, `itemArray` or
//!   `itemAtIndex:`, and the main menu's own delegate: an unheld fixed
//!   chord is then searched by the view and the main menu;
//! - the app becoming active walks the menu again after the next search;
//! - the fire switch's arms that find the item (F-563): `item` and `send`
//!   take the bar's chords and send the same commands as the menu's own
//!   search, Caps Lock's included, with no search of the main menu, `item`
//!   with the menu's did-send notice and `send` without it; an item the
//!   view validates off is declined, and AppKit's search after it declines
//!   it too; the search line names the arm, the find's time and the
//!   key-down's own time, a repeat's too, and a key whose Command layer
//!   types another character falls back to the menu's search;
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
    use std::ptr::NonNull;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use kui_host::app::ime_slot::{ImeSlotTx, ime_slot};
    use kui_host::app::menu::{CommandWords, ItemTag, MenuBar};
    use kui_host::app::menu_chords::{self, Mode};
    use kui_host::app::menu_fire::{self, Fire};
    use kui_host::app::menu_titles::MenuTitles;
    use kui_host::app::quit::QuitRequests;
    use kui_host::input::{KeyNote, KeyNotes, KeyTime, TextFrom, TextInputEvent};
    use kui_host::window::text_view::{TextHost, TextView, TextViewRef, menu_searches};
    use kui_types::{
        CheckedBar, Command, CommandId, ImeMode, ImeSnapshot, ImeSnapshotLocal, Item, Menu,
        Modifiers, NamedKey, Rect, TextEntry, Utf16Range, assert_bar, plain,
    };
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::{AnyObject, NSObject};
    use objc2_06::{
        AnyThread, ClassType, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel,
    };
    use objc2_app_kit_03::{
        NSApplication, NSApplicationDidBecomeActiveNotification, NSControlStateValueOff,
        NSControlStateValueOn, NSEvent, NSEventModifierFlags, NSEventType, NSMenu,
        NSMenuDidSendActionNotification, NSMenuItem, NSResponder, NSView,
    };
    use objc2_core_graphics_03::{CGEvent, CGEventField, CGEventFlags};
    use objc2_foundation_03::{
        NSAttributedString, NSNotFound, NSNotification, NSNotificationCenter, NSRange, NSString,
    };

    const PRIMARY: Modifiers = Modifiers::PRIMARY;
    const REMOVE: CommandId = CommandId(1);
    const KEEP: CommandId = CommandId(2);
    const ARM: CommandId = CommandId(3);
    const FETCH: CommandId = CommandId(4);
    const SEND: CommandId = CommandId(5);

    /// An app's bar with Edit: in the app menu Arm, hinted; then Remove and
    /// Send, whose chords a field keeps, and Keep, the control, before Edit.
    const BAR: CheckedBar = assert_bar(&[
        Menu::app(&[Item::new(plain("Arm"), ARM).hint("A")]),
        Menu::new(
            plain("Back"),
            &[
                Item::new(plain("Remove"), REMOVE).named(NamedKey::Backspace, PRIMARY),
                Item::new(plain("Keep"), KEEP).key('k', PRIMARY),
                Item::new(plain("Send"), SEND).named(NamedKey::Enter, PRIMARY),
            ],
        ),
        Menu::Edit,
        Menu::Window,
    ]);

    /// The items of [`BAR`] the view answers: Arm, Remove, Keep, Send, the six
    /// Edit items, Minimize and Close.
    const ANSWERED: usize = 12;

    /// A second bar, which replaces the first for one check: Fetch on
    /// Cmd-J, and no Keep.
    const BAR2: CheckedBar = assert_bar(&[
        Menu::app(&[]),
        Menu::new(
            plain("Get"),
            &[Item::new(plain("Fetch"), FETCH).key('j', PRIMARY)],
        ),
        Menu::Edit,
        Menu::Window,
    ]);

    /// The Return key's code, the same on every layout.
    const RETURN: u16 = 36;

    thread_local! {
        /// The commands the view sent, each with whether a key stamped it.
        static SENT: RefCell<Vec<(Command, bool)>> = const { RefCell::new(Vec::new()) };
        /// The text inputs the view sent.
        static TOLD: Cell<u64> = const { Cell::new(0) };
        /// The last text input the view sent.
        static INPUT: RefCell<Option<TextInputEvent>> = const { RefCell::new(None) };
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
        /// The actions an item on an earlier item's chord ran
        /// ([`System`]'s `otherAction:`).
        static OTHER: Cell<u32> = const { Cell::new(0) };
        /// The key-downs the view forwarded to the root (winit's view).
        static FORWARDED: Cell<u32> = const { Cell::new(0) };
        /// The keys the view forwarded to the root, as winit reads them.
        static WINIT_READ: RefCell<Vec<WinitRead>> = const { RefCell::new(Vec::new()) };
        /// [`System`]'s receiver, for the menus that fill themselves.
        static SYSTEM_TARGET: Cell<*mut AnyObject> = const { Cell::new(std::ptr::null_mut()) };
        /// A delay each line [`captured`] keeps waits, so a debug line's
        /// own time has a known length.
        static SLOW_LINE: Cell<Option<Duration>> = const { Cell::new(None) };
        /// The menus' did-send notices heard ([`sends_noticed`]).
        static NOTICES: Cell<u32> = const { Cell::new(0) };
    }

    define_class!(
        /// The view the text view is installed over, in winit's view's
        /// place: it counts the key-downs forwarded to it (NSView's own
        /// would beep, having no responder after it), and reads each key
        /// forwarded to it as winit does ([`WinitRead`]).
        #[unsafe(super(NSView, NSResponder, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct Root;

        impl Root {
            #[unsafe(method(keyDown:))]
            fn key_down(&self, event: &NSEvent) {
                FORWARDED.set(FORWARDED.get() + 1);
                WINIT_READ.with_borrow_mut(|read| read.push(WinitRead::of("keyDown:", event)));
            }

            #[unsafe(method(keyUp:))]
            fn key_up(&self, event: &NSEvent) {
                WINIT_READ.with_borrow_mut(|read| read.push(WinitRead::of("keyUp:", event)));
            }

            /// As winit's: the key is the current event.
            #[unsafe(method(cancelOperation:))]
            fn cancel_operation(&self, _sender: Option<&AnyObject>) {
                let key = NSApplication::sharedApplication(MainThreadMarker::from(self))
                    .currentEvent()
                    .expect("winit's reads a current event");
                WINIT_READ.with_borrow_mut(|read| {
                    read.push(WinitRead::of("cancelOperation:", &key));
                });
            }
        }
    );

    /// A key the view forwarded to the root, as winit 0.30 reads it.
    #[derive(Debug, PartialEq)]
    struct WinitRead {
        /// The selector it came in.
        sel: &'static str,
        /// The event's address.
        event: usize,
        /// Its two strings as winit reads them ([`winit_reads`]); `None`
        /// when either has no UTF-8 form, where winit's read slices NULL.
        strings: Option<[String; 2]>,
        /// The fields winit reads besides: the type, key code, flags,
        /// repeat, time and window number.
        fields: (usize, u16, usize, bool, u64, isize),
    }

    impl WinitRead {
        fn of(sel: &'static str, event: &NSEvent) -> Self {
            Self {
                sel,
                event: std::ptr::from_ref(event) as usize,
                strings: winit_reads(event),
                fields: fields_of(event),
            }
        }
    }

    /// The fields of the key `event` that winit reads besides its strings.
    fn fields_of(event: &NSEvent) -> (usize, u16, usize, bool, u64, isize) {
        (
            event.r#type().0,
            event.keyCode(),
            event.modifierFlags().0,
            event.isARepeat(),
            event.timestamp().to_bits(),
            event.windowNumber(),
        )
    }

    /// The two strings of the key `event` as winit 0.30 reads them, through
    /// its own objc2 line (0.5 and AppKit 0.2), with its own expression
    /// (its `platform_impl/macos/event.rs`, `create_key_event` and
    /// `get_logical_key_char`); `None`, not read, when either has no UTF-8
    /// form: there that read slices a NULL `UTF8String` (a dev build
    /// aborts).
    fn winit_reads(event: &NSEvent) -> Option<[String; 2]> {
        let strings = [event.characters(), event.charactersIgnoringModifiers()];
        // A UTF-8 length of 0 with a UTF-16 length that is not: the
        // UTF-8 length itself, not `is_empty`.
        let unreadable = |string: &Option<Retained<NSString>>| {
            string.as_deref().is_some_and(|string| {
                let bytes = string.len();
                bytes == 0 && string.length() > 0
            })
        };
        if strings.iter().any(unreadable) {
            return None;
        }
        // SAFETY: the same Objective-C object as winit's line's type: both
        // crates' `NSEvent` are a transparent wrapper of the object.
        let ns_event: &objc2_app_kit_02::NSEvent =
            unsafe { &*std::ptr::from_ref(event).cast::<objc2_app_kit_02::NSEvent>() };
        // SAFETY: NSEvent's getters on a key event, as winit calls them.
        let characters = unsafe { ns_event.characters() }
            .map(|s| s.to_string())
            .unwrap_or_default();
        // SAFETY: as above.
        let ignoring = unsafe { ns_event.charactersIgnoringModifiers() }
            .map(|s| s.to_string())
            .unwrap_or_default();
        Some([characters, ignoring])
    }

    /// The keys the root got since `start`, taken.
    fn winit_read_since(start: usize) -> Vec<WinitRead> {
        WINIT_READ.with_borrow_mut(|read| read.split_off(start.min(read.len())))
    }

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

            #[unsafe(method(otherAction:))]
            fn other_action(&self, _sender: Option<&AnyObject>) {
                OTHER.set(OTHER.get() + 1);
            }
        }
    );

    define_class!(
        /// A menu's delegate that answers for its items in a search, as a
        /// menu its delegate fills does: Cmd-Down runs `systemAction:` on
        /// [`System`].
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct Answering;

        impl Answering {
            #[unsafe(method(menuHasKeyEquivalent:forEvent:target:action:))]
            fn has_key_equivalent(
                &self,
                _menu: &NSMenu,
                event: &NSEvent,
                target: *mut *mut AnyObject,
                // A `SEL *`: objc2 encodes no pointer to a selector, so its
                // address as a word.
                action: *mut usize,
            ) -> bool {
                let down = event
                    .modifierFlags()
                    .contains(NSEventModifierFlags::Command)
                    && event
                        .charactersIgnoringModifiers()
                        .is_some_and(|chars| chars.to_string() == "\u{f701}");
                if down {
                    // SAFETY: AppKit's out-parameters, valid for the call;
                    // the target outlives the menu (the fixture keeps it).
                    unsafe {
                        *target = SYSTEM_TARGET.get();
                        action
                            .cast::<objc2_06::runtime::Sel>()
                            .write(sel!(systemAction:));
                    }
                }
                down
            }
        }
    );

    define_class!(
        /// A menu with no delegate that fills itself as a search updates
        /// it: its one item, Cmd-Down, added at the first `update`, runs
        /// `systemAction:` on [`System`].
        #[unsafe(super(NSMenu, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct LazyMenu;

        impl LazyMenu {
            #[unsafe(method(update))]
            fn update(&self) {
                if self.numberOfItems() == 0 {
                    let mtm = MainThreadMarker::from(self);
                    // SAFETY: AppKit's initializer, with a fresh allocation
                    // and non-nil strings; `systemAction:` is an action
                    // method of the target's, taking the sender and
                    // returning nothing.
                    let item = unsafe {
                        NSMenuItem::initWithTitle_action_keyEquivalent(
                            mtm.alloc(),
                            &NSString::from_str("Lazy"),
                            Some(sel!(systemAction:)),
                            &NSString::from_str("\u{f701}"),
                        )
                    };
                    item.setKeyEquivalentModifierMask(NSEventModifierFlags::Command);
                    // SAFETY: an item's target is weak; the fixture keeps
                    // the target past the item's life.
                    unsafe { item.setTarget(SYSTEM_TARGET.get().as_ref()) };
                    self.addItem(&item);
                }
                // SAFETY: NSMenu's method, with its signature.
                let () = unsafe { msg_send![super(self), update] };
            }
        }
    );

    define_class!(
        /// A menu whose class overrides `numberOfItems` alone, calling
        /// `NSMenu`'s: a method a search may read or fill the items by.
        #[unsafe(super(NSMenu, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct CountingMenu;

        impl CountingMenu {
            #[unsafe(method(numberOfItems))]
            fn number_of_items(&self) -> isize {
                // SAFETY: NSMenu's method, with its signature.
                unsafe { msg_send![super(self), numberOfItems] }
            }
        }
    );

    define_class!(
        /// A menu whose class overrides `itemArray` alone, calling
        /// `NSMenu`'s.
        #[unsafe(super(NSMenu, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct ArrayMenu;

        impl ArrayMenu {
            #[unsafe(method_id(itemArray))]
            fn item_array(&self) -> Retained<AnyObject> {
                // SAFETY: NSMenu's method, with its signature: its items'
                // array out.
                unsafe { msg_send![super(self), itemArray] }
            }
        }
    );

    define_class!(
        /// A menu whose class overrides `itemAtIndex:` alone, calling
        /// `NSMenu`'s.
        #[unsafe(super(NSMenu, NSObject))]
        #[thread_kind = MainThreadOnly]
        struct IndexMenu;

        impl IndexMenu {
            #[unsafe(method_id(itemAtIndex:))]
            fn item_at_index(&self, index: isize) -> Option<Retained<NSMenuItem>> {
                // SAFETY: NSMenu's method, with its signature: an index in,
                // the item there (or nil) out.
                unsafe { msg_send![super(self), itemAtIndex: index] }
            }
        }
    );

    define_class!(
        /// A menu's delegate that hears only `menuNeedsUpdate:`, as a menu
        /// its delegate fills before each search does; it adds nothing.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        struct Updating;

        impl Updating {
            #[unsafe(method(menuNeedsUpdate:))]
            fn menu_needs_update(&self, _menu: &NSMenu) {}
        }
    );

    /// The window's menu words, as its UI thread publishes them.
    static WORDS: CommandWords = CommandWords::new();

    /// The window's run-time menu titles: none set, with something to
    /// undo and to redo, so the menu's own search takes Undo's and Redo's
    /// chords at rest as the view's offer does (`tests/menu_titles.rs`
    /// checks the titles and the history bits).
    static TITLES: std::sync::LazyLock<MenuTitles> = std::sync::LazyLock::new(|| {
        let titles = MenuTitles::new();
        titles.publish_between(0b11, [], || {});
        titles
    });

    /// Item `id`'s bit in each word, placed by the bar.
    const fn on(id: CommandId) -> u64 {
        1 << ItemTag::of(id, BAR.index()).bit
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
    /// fields, ` name=value` apiece. No line is missed for another thread
    /// having reached it first ([`kui_host::testing::hold_interest`]).
    fn captured(level: tracing::Level, run: impl FnOnce()) -> Vec<String> {
        kui_host::testing::hold_interest();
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
            if let Some(delay) = SLOW_LINE.get() {
                std::thread::sleep(delay);
            }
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

        fn send(&self, input: TextInputEvent, _: TextFrom) -> TextEntry {
            INPUT.set(Some(input));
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

        fn titles(&self) -> &MenuTitles {
            &TITLES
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
        /// The notes the view leaves for the translator.
        notes: KeyNotes,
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

        /// `event`'s dispatch ([`Self::dispatch`]), counted: whether the
        /// menu took it, the view's searches for it, and the main menu's own
        /// searches for it (the view's, which runs through the main menu's
        /// override, included); a skipped search counts none.
        fn dispatch_counted(&self, event: &NSEvent) -> (bool, u32, u32) {
            let (view, main) = (menu_searches(), menu_chords::main_searches());
            let taken = self.dispatch(event);
            (
                taken,
                menu_searches() - view,
                menu_chords::main_searches() - main,
            )
        }

        /// The main menu's own search of `event`, as AppKit asks it after
        /// the view: whether it took it, and whether it searched (0 when it
        /// skipped).
        fn main_counted(&self, event: &NSEvent) -> (bool, u32) {
            let main = menu_chords::main_searches();
            let taken = self.main.performKeyEquivalent(event);
            (taken, menu_chords::main_searches() - main)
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
            let quit = QuitRequests::install(|_| {}).expect("the old bar's requests are gone");
            self.bar = Some(MenuBar::install(bar, quit));
            self.main = NSApplication::sharedApplication(mtm)
                .mainMenu()
                .expect("the bar is the main menu");
            assert_eq!(aim(&self.main, &self.view), aimed, "the items aimed");
        }

        /// The bar's Window menu.
        fn window_menu(&self) -> Retained<NSMenu> {
            (0..self.main.numberOfItems())
                .filter_map(|at| self.main.itemAtIndex(at))
                .find(|item| item.title().to_string() == "Window")
                .and_then(|item| item.submenu())
                .expect("the bar's Window menu")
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
            let window = self.window_menu();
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
        /// snapshot. The snapshot answers every text input the view sent
        /// (`seq`), as the UI thread's does once it has dispatched them, so
        /// no input a check sent stays in flight over a later check's field
        /// (the second arm's pass runs every check again).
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
                seq: TOLD.get(),
                ..ImeSnapshot::NONE
            });
            self.view.sync();
        }
    }

    /// A check, by its name.
    type Check = (&'static str, fn(&mut Fixture));

    /// The checks, run in this order on one fixture: a constant, since as a
    /// function the list alone is longer than clippy's line cap.
    const CHECKS: [Check; 44] = [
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
            "a_field_keeps_its_chords_and_the_menu_stays_lit",
            a_field_keeps_its_chords_and_the_menu_stays_lit,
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
        (
            "a_chord_appkit_may_match_otherwise_is_left_to_its_search",
            a_chord_appkit_may_match_otherwise_is_left_to_its_search,
        ),
        (
            "an_unheld_chord_in_a_wild_bar_is_searched_with_no_find",
            an_unheld_chord_in_a_wild_bar_is_searched_with_no_find,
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
        // Before a delegate that reads a key-down's strings is set.
        (
            "text_with_no_utf8_form_reaches_the_field_lossy",
            text_with_no_utf8_form_reaches_the_field_lossy,
        ),
        (
            "a_key_with_no_utf8_form_logs_its_strings_empty",
            a_key_with_no_utf8_form_logs_its_strings_empty,
        ),
        (
            "a_key_winit_cannot_read_reaches_it_lossy",
            a_key_winit_cannot_read_reaches_it_lossy,
        ),
        (
            "the_view_s_log_lines_are_left_out_of_its_part",
            the_view_s_log_lines_are_left_out_of_its_part,
        ),
        (
            "each_line_names_its_modifiers",
            each_line_names_its_modifiers,
        ),
        (
            "a_passed_fixed_key_skips_every_search",
            a_passed_fixed_key_skips_every_search,
        ),
        (
            "a_mark_answers_only_its_own_key_down",
            a_mark_answers_only_its_own_key_down,
        ),
        (
            "the_view_s_own_search_is_never_skipped",
            the_view_s_own_search_is_never_skipped,
        ),
        (
            "no_mark_for_a_searched_or_unoffered_chord",
            no_mark_for_a_searched_or_unoffered_chord,
        ),
        (
            "a_letter_chord_is_never_skipped",
            a_letter_chord_is_never_skipped,
        ),
        (
            "a_fixed_key_in_one_string_is_never_skipped",
            a_fixed_key_in_one_string_is_never_skipped,
        ),
        ("the_dev_switch_s_four_modes", the_dev_switch_s_four_modes),
        (
            "shadow_mode_reads_a_chord_the_skip_would_lose",
            shadow_mode_reads_a_chord_the_skip_would_lose,
        ),
        (
            "a_delegate_menu_s_fixed_key_is_searched",
            a_delegate_menu_s_fixed_key_is_searched,
        ),
        (
            "a_menu_filled_in_update_is_searched",
            a_menu_filled_in_update_is_searched,
        ),
        (
            "an_override_or_the_root_s_delegate_opens_the_table",
            an_override_or_the_root_s_delegate_opens_the_table,
        ),
        (
            "activation_walks_the_menu_again",
            activation_walks_the_menu_again,
        ),
        (
            "the_no_flash_arms_fire_the_same_chords",
            the_no_flash_arms_fire_the_same_chords,
        ),
        (
            "a_no_flash_arm_declines_an_item_validated_off",
            a_no_flash_arm_declines_an_item_validated_off,
        ),
        (
            "a_field_s_chord_held_outside_the_bar_too_stays_the_field_s",
            a_field_s_chord_held_outside_the_bar_too_stays_the_field_s,
        ),
        ("a_no_flash_arm_logs_its_line", a_no_flash_arm_logs_its_line),
        (
            "a_click_obeys_the_words_not_the_open_menu",
            a_click_obeys_the_words_not_the_open_menu,
        ),
        (
            "the_app_menu_places_greys_and_hints_its_item",
            the_app_menu_places_greys_and_hints_its_item,
        ),
        // Last: it shuts the view.
        (SHUTS_THE_VIEW, a_shut_view_greys_every_item),
    ];

    /// The check that shuts the view, last in [`CHECKS`].
    const SHUTS_THE_VIEW: &str = "a_shut_view_greys_every_item";

    /// The main menu's searches of a chord the view's find takes: one
    /// under the menu's own arm, whose search runs through the main menu,
    /// none under an arm that finds the item itself.
    fn by_menu() -> u32 {
        u32::from(menu_fire::fire() == Fire::Menu)
    }

    /// The view's walks of the main menu for a chord it would find: none
    /// under the menu's own arm, one under an arm that finds the item.
    fn by_find() -> u32 {
        u32::from(menu_fire::fire() != Fire::Menu)
    }

    pub(super) fn run() {
        let mtm = MainThreadMarker::new().expect("the test's main is the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let quit = QuitRequests::install(|_| {}).expect("installed on the main thread");
        let bar = MenuBar::install(&BAR, quit);
        // SAFETY: NSView's initializer on a fresh allocation.
        let root: Retained<Root> = unsafe { msg_send![Root::alloc(mtm), init] };
        let (slot, tx) = ime_slot(ImeSnapshot::NONE);
        let notes = KeyNotes::new();
        let mut t = Fixture {
            main: app.mainMenu().expect("the bar is the main menu"),
            view: TextView::install_headless(&root, notes.clone(), Box::new(Host), slot)
                .expect("on the main thread"),
            tx,
            keys: Keys::find(),
            bar: Some(bar),
            // SAFETY: NSObject's initializer on a fresh allocation.
            system: unsafe { msg_send![System::alloc(mtm), init] },
            notes,
        };
        assert_eq!(
            aim(&t.main, &t.view),
            ANSWERED,
            "the items the view answers"
        );
        SYSTEM_TARGET.set(Retained::as_ptr(&t.system).cast_mut().cast());
        // Release builds' mode, whatever the shell set.
        menu_chords::set_mode(Mode::Skip);
        // Every check runs once per arm a chord may fire by: the menu's own
        // search, then the route (`menu_fire::ROUTE`, F-563), so a reversal
        // of the route keeps every check. A check that counts the main
        // menu's searches of a chord the view's find takes expects one
        // under the menu's arm and none under the route ([`by_menu`]). The
        // last check shuts the view: it runs in the last pass only.
        let arms: &[Fire] = if menu_fire::ROUTE == Fire::Menu {
            &[Fire::Menu]
        } else {
            &[Fire::Menu, menu_fire::ROUTE]
        };
        let mut passed = 0;
        for (pass, &arm) in arms.iter().enumerate() {
            let last = pass + 1 == arms.len();
            assert!(menu_fire::set_fire(arm), "a testing build's switch");
            // Counted per arm: one arm's keys must not stand in for the
            // other's.
            let mut winit_read = 0;
            for (name, check) in CHECKS {
                if !last && name == SHUTS_THE_VIEW {
                    continue;
                }
                autoreleasepool(|_| check(&mut t));
                let read = WINIT_READ.take();
                let unread: Vec<_> = read.iter().filter(|key| key.strings.is_none()).collect();
                assert!(unread.is_empty(), "{name}: winit cannot read {unread:?}");
                winit_read += read.len();
                assert!(sent().is_empty(), "{name}: every command read");
                pasted_after_the_owed_calls(name, 0);
                assert!(took().is_empty(), "{name}: every press told read");
                assert_eq!(SYSTEM.get(), 0, "{name}: every system action read");
                assert_eq!(
                    menu_chords::mode(),
                    Mode::Skip,
                    "{name}: the switch put back"
                );
                assert_eq!(menu_fire::fire(), arm, "{name}: the arm put back");
                println!("test menu_view::{name} ({}) ... ok", arm.name());
                passed += 1;
            }
            assert!(
                winit_read > 10,
                "anchor ({}): the checks forwarded keys to winit",
                arm.name()
            );
        }
        drop(t);
        drop(root);
        println!(
            "test result: ok. {passed} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out"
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
    /// is over. Remove, whose chord a field keeps, stays declined inside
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
        assert!(
            !t.offer(t.keys.delete),
            "Remove takes no typed key in a field"
        );
        t.tx.store(ImeSnapshot {
            seq: TOLD.get(),
            ..ImeSnapshot::NONE
        });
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

    /// While a field has the focus, the menu passes a typed Cmd-Delete and
    /// Cmd-Return by, on its own search and on the view's offer alike; the
    /// open menu shows Remove and Send on, and a click on each sends its
    /// command. With no field the keys send them. Keep sends its own in
    /// both.
    fn a_field_keeps_its_chords_and_the_menu_stays_lit(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        let (back, _) = keep_item(&t.main);
        let [remove, send] = [0, 2].map(|at| back.itemAtIndex(at).expect("Back's item"));
        for mode in [ImeMode::Text, ImeMode::Password] {
            t.focus(mode, false);
            for (code, item) in [(delete, &remove), (RETURN, &send)] {
                assert!(!t.cmd(code), "{mode:?}: the field's, {code}");
                assert!(!t.offer(code), "{mode:?}: offered too, {code}");
                back.update();
                assert!(item.isEnabled(), "{mode:?}: the open menu shows it on");
            }
            assert!(t.cmd(k), "{mode:?}: Keep on");
            assert_eq!(sent(), [(Command::App(KEEP), false)], "{mode:?}");
            click(&t.view, &remove);
            click(&t.view, &send);
            let clicked = [REMOVE, SEND].map(|id| (Command::App(id), false));
            assert_eq!(sent(), clicked, "{mode:?}: a click runs them");
        }
        t.focus(ImeMode::Disabled, false);
        for code in [delete, RETURN, k] {
            assert!(t.cmd(code), "taken, {code}");
        }
        let commands = [REMOVE, SEND, KEEP].map(|id| (Command::App(id), false));
        assert_eq!(sent(), commands);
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
    /// shows a check mark once the menu validates it. Remove, whose bits
    /// stand, keeps its answer, and greys and checks by its own when they
    /// change. The words back as they started, Keep sends again, offered
    /// too, and shows no mark.
    fn the_window_s_words_grey_and_check_an_item(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        t.focus(ImeMode::Disabled, false);
        let (back, keep) = keep_item(&t.main);
        assert_eq!(keep.state(), NSControlStateValueOff, "no mark at first");
        let remove = back.itemAtIndex(0).expect("Back's first item");
        WORDS.publish(!on(KEEP), on(KEEP));
        assert!(!t.cmd(k), "Keep greyed: Cmd-K passed by");
        assert!(!t.offer(k), "and the offer declines it");
        assert!(sent().is_empty(), "nothing sent");
        assert!(took().is_empty(), "a declined press is not told");
        assert!(t.cmd(delete), "Remove on");
        assert_eq!(sent(), [(Command::App(REMOVE), false)]);
        back.update();
        assert!(!keep.isEnabled(), "greyed as the menu shows it");
        assert_eq!(keep.state(), NSControlStateValueOn, "checked");
        assert!(remove.isEnabled(), "Remove stays on");
        assert_eq!(remove.state(), NSControlStateValueOff, "and unchecked");
        WORDS.publish(!on(REMOVE), on(REMOVE));
        back.update();
        assert!(!remove.isEnabled(), "Remove greys too");
        assert_eq!(remove.state(), NSControlStateValueOn, "and checks");
        assert!(keep.isEnabled(), "Keep is back on");
        assert_eq!(keep.state(), NSControlStateValueOff, "and unchecked");
        assert!(!t.cmd(delete), "Remove's typed chord is passed by");
        assert!(sent().is_empty(), "nothing sent");
        WORDS.publish(u64::MAX, 0);
        assert!(t.cmd(k), "Keep on again");
        assert_eq!(sent(), [(Command::App(KEEP), false)]);
        assert!(t.offer(k), "the offer takes it");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1, "the press told");
        back.update();
        assert!(keep.isEnabled());
        assert!(remove.isEnabled());
        assert_eq!(remove.state(), NSControlStateValueOff, "unchecked");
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
    /// tag names its command and its place, the bar's first, its title
    /// carries its hint, it has no key equivalent and sends `kuiCommand:`.
    /// The window's words grey it as the menu validates it; on, a click
    /// sends its command.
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
        assert_eq!(tag, ItemTag { id: ARM, bit: 0 });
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
    /// least), the chord's characters, the action Keep sent, what the view
    /// decided and Keep's title. The press sets no check mark, though the
    /// words just checked Keep: the menu shows it as it opens. A held
    /// Cmd-K's repeat, which the menu takes and the view swallows, logs its
    /// line too, with the action that decided `Nothing`, its spans adding
    /// up too. With debug events off
    /// (the control) the same press logs no line. That the view then
    /// stamps nothing is not checked here: its stamps and clock reads sit
    /// behind the same check as the line, which a release build compiles
    /// out.
    fn a_search_logs_its_stamps_with_debug_events_on(t: &mut Fixture) {
        let k = t.keys.k;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, on(KEEP));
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
        let (back, keep) = keep_item(&t.main);
        assert_eq!(keep.state(), NSControlStateValueOff, "a chord sets no mark");
        back.update();
        assert_eq!(keep.state(), NSControlStateValueOn, "the open menu does");
        WORDS.publish(u64::MAX, 0);
        back.update();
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
    /// which add up to the search's time.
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
    /// by with no search: Keep while the window's words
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

    /// The route's find leaves to the menu's own search (inside the view's
    /// offer, so the press is told) a chord whose item AppKit may match by
    /// other rules, so the item AppKit fires is the one that runs: a digit
    /// AppKit localizes to the layout (Cmd-7), and a hidden item it still
    /// matches (`allowsKeyEquivalentWhenHidden`) ahead of a shown one on the
    /// same chord (Cmd-F), and a mirrored pair (Cmd-Right) in a menu laid
    /// out right to left. The main menu searches each such press under
    /// every arm. The controls: the digit, not localized, and Cmd-Right in
    /// a menu laid out left to right go by the arm. A first press after an
    /// item is added may prime (a localizable item walks the table again),
    /// so the second press is the one counted. The localized digit is left
    /// to the menu's search with no walk of the bar, as no item opted out
    /// of localization; the control, not localized, opts out, and the
    /// route walks the bar for it.
    fn a_chord_appkit_may_match_otherwise_is_left_to_its_search(t: &mut Fixture) {
        let Keys {
            f, k, seven, right, ..
        } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        for (localize, main, walks) in [(true, 1, 0), (false, by_menu(), by_find())] {
            let (window, item) = t.add_item("7", NSEventModifierFlags::Command, localize);
            for press in 0..2 {
                let finds = menu_fire::finds();
                let (taken, view, searched) = t.dispatch_counted(&typed(seven, cmd));
                let what = format!("Cmd-7, localized {localize}, press {press}");
                assert!(taken && view == 1, "{what}");
                if press == 1 {
                    assert_eq!(searched, main, "{what}: the main menu's searches");
                    assert_eq!(
                        menu_fire::finds() - finds,
                        walks,
                        "{what}: the find's walks"
                    );
                }
                assert_eq!(SYSTEM.replace(0), 1, "{what}: its action ran once");
                assert_eq!(took().len(), 1, "{what}: the press told");
            }
            window.removeItem(&item);
        }
        let (window, hidden) = t.add_item("f", NSEventModifierFlags::Command, true);
        hidden.setHidden(true);
        // SAFETY: NSMenuItem's setter (macOS 10.13 and later): a `BOOL` in,
        // nothing out.
        let () = unsafe { msg_send![&*hidden, setAllowsKeyEquivalentWhenHidden: true] };
        let (_, shown) = t.add_item("f", NSEventModifierFlags::Command, true);
        // SAFETY: an action method of the item's target ([`System`]): the
        // sender in, nothing out.
        unsafe { shown.setAction(Some(sel!(otherAction:))) };
        for press in 0..2 {
            let (taken, view, searched) = t.dispatch_counted(&typed(f, cmd));
            let what = format!("Cmd-F, press {press}");
            assert!(taken && view == 1, "{what}");
            if press == 1 {
                assert_eq!(searched, 1, "{what}: the menu's own search");
            }
            assert_eq!(SYSTEM.replace(0), 1, "{what}: the hidden item's action");
            assert_eq!(OTHER.replace(0), 0, "{what}: not the shown one's");
            assert_eq!(took().len(), 1, "{what}: the press told");
        }
        window.removeItem(&hidden);
        window.removeItem(&shown);
        let (window, item) = t.add_item("\u{f703}", NSEventModifierFlags::Command, true);
        for direction in [0_isize, 1] {
            // SAFETY: NSMenu's property setter (macOS 10.11 and later): an
            // `NSInteger` in (1, right to left), nothing out.
            let () = unsafe { msg_send![&*window, setUserInterfaceLayoutDirection: direction] };
            for press in 0..2 {
                let (taken, view, searched) = t.dispatch_counted(&typed(right, cmd));
                let what = format!("Cmd-Right, direction {direction}, press {press}");
                assert_eq!(view, 1, "{what}: searched by the view");
                if press == 1 && direction == 0 {
                    assert_eq!((taken, searched), (true, by_menu()), "{what}: by the arm");
                }
                if press == 1 && direction == 1 {
                    assert!(searched > 0, "{what}: left to the menu's search");
                }
                SYSTEM.set(0);
                let _ = took();
            }
        }
        // SAFETY: as above; back to left to right.
        let () = unsafe { msg_send![&*window, setUserInterfaceLayoutDirection: 0_isize] };
        window.removeItem(&item);
    }

    /// A bar that holds a localizable chord (Cmd-7, as an app's Settings…
    /// on Cmd-comma) is wild: the table cannot pass an unheld character
    /// chord by, so the view searches it. The table holds no item on
    /// Cmd-J by its key alone, so the view's find would miss: the view
    /// fires it by the menu's own search, once, with no walk of the bar,
    /// under every arm, and its line says so (`held=false`, `fire=menu`).
    /// The control, Cmd-K (Keep), held: the route walks the bar for it.
    fn an_unheld_chord_in_a_wild_bar_is_searched_with_no_find(t: &mut Fixture) {
        let Keys { j, k, seven, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let (window, item) = t.add_item("7", NSEventModifierFlags::Command, true);
        // The first press after the item is added may prime: the bar is
        // current after two.
        for _ in 0..2 {
            assert!(t.dispatch(&typed(seven, cmd)), "Cmd-7 taken");
            assert_eq!(SYSTEM.replace(0), 1);
            assert_eq!(took().len(), 1);
        }
        assert!(menu_chords::wild(), "a localizable chord: the bar is wild");
        for press in 0..2 {
            let what = format!("Cmd-J, press {press}");
            let (finds, main) = (menu_fire::finds(), menu_chords::main_searches());
            let (taken, view) = t.offer_counted(j, cmd);
            assert_eq!((taken, view), (false, 1), "{what}: searched by the view");
            assert_eq!(
                menu_chords::main_searches() - main,
                1,
                "{what}: by the menu's search, once"
            );
            assert_eq!(menu_fire::finds(), finds, "{what}: no find");
        }
        // Dispatched whole, so the declined key-down reaches `keyDown:` and
        // leaves no declined stamp behind for a later check.
        let lines = captured(tracing::Level::DEBUG, || {
            let (taken, view, _) = t.dispatch_counted(&typed(j, cmd));
            assert_eq!((taken, view), (false, 1), "Cmd-J, logged");
        });
        let line = search_line(&lines);
        for field in [
            " taken=false",
            " fire=menu",
            " fell_back=false",
            " held=false",
        ] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        assert!(!line.contains(" find_micros="), "no find: {line:?}");
        let finds = menu_fire::finds();
        assert!(t.offer(k), "Cmd-K taken");
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        assert_eq!(menu_fire::finds() - finds, by_find(), "Cmd-K: the find");
        window.removeItem(&item);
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
        t.install(&BAR, ANSWERED);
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
        t.install(&BAR, ANSWERED);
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
    /// search after it add up to it, and the view's part is at least the
    /// time its own pass line or search line gives (the line's write is
    /// left out of both and given apart, `log_micros`). Cmd-J, which no
    /// item holds, is passed by (`how=Passed(Unheld)`) and searched by the
    /// main menu (`skipped=false`: a letter); Cmd-Left is passed by and
    /// skipped (`skipped=true`); with the prefilter switched off (the A arm
    /// of the window's A/B) the view searches Cmd-J (`how=Searched`).
    /// Cmd-K, which the offer takes, logs none, and neither does a key-down
    /// other than the one declined. Each declined key-down still reaches
    /// winit's view.
    fn a_declined_chord_s_whole_dispatch_is_logged(t: &mut Fixture) {
        let Keys { j, k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let forwarded = FORWARDED.get();
        let before = menu_searches();
        let passed = captured(tracing::Level::DEBUG, || {
            assert!(!t.dispatch(&typed(j, cmd)), "Cmd-J passed by");
        });
        let skipped = captured(tracing::Level::DEBUG, || {
            assert!(!t.dispatch(&typed(left, cmd)), "Cmd-Left passed by");
        });
        assert_eq!(menu_searches(), before, "no search by the view");
        menu_chords::set_mode(Mode::Off);
        let searched = captured(tracing::Level::DEBUG, || {
            assert!(!t.dispatch(&typed(j, cmd)), "Cmd-J searched");
        });
        menu_chords::set_mode(Mode::Skip);
        assert_eq!(menu_searches(), before + 1, "one search, prefilter off");
        let others = captured(tracing::Level::DEBUG, || {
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
            4,
            "each declined key-down forwarded"
        );
        let dispatches = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .filter(|line| line.contains("a chord the view declined reached keyDown:"))
                .cloned()
                .collect()
        };
        assert_eq!(
            dispatches(&others),
            Vec::<String>::new(),
            "one line per declined chord: {others:?}"
        );
        for (lines, how, skip, chars, own) in [
            (
                &passed,
                "Passed(Unheld)",
                false,
                "j",
                "the menu prefilter passed a chord by",
            ),
            (
                &skipped,
                "Passed(Unheld)",
                true,
                "\u{f702}",
                "the menu prefilter passed a chord by",
            ),
            (
                &searched,
                "Searched",
                false,
                "j",
                "the menu's key-equivalent search returned",
            ),
        ] {
            let found = dispatches(lines);
            assert_eq!(found.len(), 1, "one line per declined chord: {lines:?}");
            let line = &found[0];
            for field in [
                format!(" how={how}"),
                format!(" skipped={skip}"),
                format!(" chars={chars}"),
                " offers=1".to_owned(),
            ] {
                assert!(line.contains(&field), "{field:?} in {line:?}");
            }
            let whole = field(line, "dispatch_micros");
            let parts = field(line, "view_micros") + field(line, "after_view_micros");
            assert!(
                parts <= whole && parts + 1 >= whole,
                "{how}: the parts add up to {parts} us, the dispatch took {whole} us: {line:?}"
            );
            let _ = field(line, "log_micros");
            let own: Vec<_> = lines.iter().filter(|line| line.contains(own)).collect();
            assert_eq!(own.len(), 1, "{how}: the view's own line: {lines:?}");
            assert!(
                field(line, "view_micros") >= field(own[0], "micros"),
                "{how}: the view's part covers its own line's time: {line:?} {own:?}"
            );
        }
    }

    /// Text with no UTF-8 form (a lone UTF-16 surrogate, which an input
    /// method may send; F-754) reaches the field lossy: `insertText:` with
    /// U+D800, plain and inside an attributed string, inserts U+FFFD, and
    /// with `a`, U+D800, `b` inserts `a`, U+FFFD, `b`; `setMarkedText:`
    /// with U+D800, plain and attributed, marks U+FFFD, its selection
    /// AppKit's, and the marked range the view answers (from the field's
    /// text) is one unit long, as AppKit counts the string, until
    /// `unmarkText`. The unchecked conversion sliced the string's NULL
    /// `UTF8String` (an abort); the checked one dropped the text, and the
    /// mark's length then disagreed with the field's.
    fn text_with_no_utf8_form_reaches_the_field_lossy(t: &mut Fixture) {
        t.focus(ImeMode::Text, false);
        let lone = lone();
        let view: &AnyObject = &t.view;
        let nowhere = NSRange::new(NSNotFound as usize, 0);
        for (string, expected) in [
            (Retained::into_super(lone.clone()), "\u{FFFD}"),
            (
                Retained::into_super(NSAttributedString::from_nsstring(&lone)),
                "\u{FFFD}",
            ),
            (
                Retained::into_super(units(&[0x61, 0xD800, 0x62])),
                "a\u{FFFD}b",
            ),
        ] {
            // SAFETY: NSTextInputClient's method, with its signature: a
            // string or an attributed string and a range in, nothing out.
            let () = unsafe { msg_send![view, insertText: &*string, replacementRange: nowhere] };
            let input = INPUT.take();
            assert!(
                matches!(&input, Some(TextInputEvent::Insert { text, .. }) if text == expected),
                "an insert of {expected:?}: {input:?}"
            );
        }
        for string in [
            Retained::into_super(lone.clone()),
            Retained::into_super(NSAttributedString::from_nsstring(&lone)),
        ] {
            // SAFETY: NSTextInputClient's method, with its signature: a
            // string or an attributed string and two ranges in, nothing out.
            let () = unsafe {
                msg_send![
                    view,
                    setMarkedText: &*string,
                    selectedRange: NSRange::new(1, 0),
                    replacementRange: nowhere
                ]
            };
            let input = INPUT.take();
            assert!(
                matches!(
                    &input,
                    Some(TextInputEvent::Mark { text, selected, .. })
                        if text == "\u{FFFD}" && *selected == Utf16Range::new(1, 1)
                ),
                "a mark of U+FFFD, its selection AppKit's: {input:?}"
            );
            // SAFETY: NSTextInputClient's methods: nothing in, a `BOOL` or
            // a range out.
            let (has, marked): (bool, NSRange) =
                unsafe { (msg_send![view, hasMarkedText], msg_send![view, markedRange]) };
            assert!(
                has && marked.length == 1,
                "one unit marked: {has} {marked:?}"
            );
            // SAFETY: NSTextInputClient's method: nothing in, nothing out.
            let () = unsafe { msg_send![view, unmarkText] };
            assert_eq!(INPUT.take(), Some(TextInputEvent::Unmark));
            // SAFETY: as above.
            let has: bool = unsafe { msg_send![view, hasMarkedText] };
            assert!(!has, "nothing marked after unmarkText");
        }
        // The UI side catches up: the view holds none of these inputs past
        // a snapshot stamped with the last, so a later check's field has
        // its own selection (F-767).
        t.focus(ImeMode::Text, true);
        let view: &AnyObject = &t.view;
        // SAFETY: NSTextInputClient's method: nothing in, a range out.
        let selected: NSRange = unsafe { msg_send![view, selectedRange] };
        assert_eq!(
            (selected.location, selected.length),
            (0, 1),
            "the field's own selection"
        );
    }

    /// A key-down whose strings have no UTF-8 form (each a lone surrogate,
    /// which a keyboard layout or a posted event can type; F-754) is
    /// searched (a foreign unit), and logs them empty in the view's search
    /// line and, declined, in its dispatch line as it reaches `keyDown:`.
    /// Keep retitled to a lone surrogate logs the search line's `item`
    /// empty as Cmd-K takes it (its `chars`, `k`, the control). The
    /// unchecked conversions sliced the strings' NULL `UTF8String`: an
    /// abort. The pass line and the shadow warning, which the gate never
    /// gives such a key-down, are fed one by kui-host's unit tests.
    fn a_key_with_no_utf8_form_logs_its_strings_empty(t: &mut Fixture) {
        let Keys { j, k, .. } = t.keys;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let lone = lone();
        let key = strung_ns(&lone, &lone, j, NSEventModifierFlags::Command);
        assert_lone(key.characters().as_deref(), "the key-down's characters");
        assert_lone(
            key.charactersIgnoringModifiers().as_deref(),
            "its characters with no modifiers",
        );
        let before = menu_searches();
        let lines = captured(tracing::Level::DEBUG, || {
            assert!(!t.dispatch(&key), "declined");
        });
        assert_eq!(menu_searches(), before + 1, "searched by the view");
        let search = search_line(&lines);
        assert!(empty(search, "chars"), "{search:?}");
        let dispatches: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("a chord the view declined reached keyDown:"))
            .collect();
        assert_eq!(dispatches.len(), 1, "one dispatch line: {lines:?}");
        assert!(
            empty(dispatches[0], "chars") && dispatches[0].contains(" how=Searched "),
            "{dispatches:?}"
        );
        let (_, keep) = keep_item(&t.main);
        keep.setTitle(&lone);
        assert_lone(Some(&keep.title()), "Keep's title");
        let taken = captured(tracing::Level::DEBUG, || {
            assert!(t.offer(k), "Cmd-K taken");
        });
        keep.setTitle(&NSString::from_str("Keep"));
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        let search = search_line(&taken);
        assert!(empty(search, "item"), "{search:?}");
        assert!(search.contains(" chars=k "), "the control: {search:?}");
    }

    /// A key-down or key-up whose strings have no UTF-8 form (a lone
    /// surrogate in either, which a keyboard layout or a posted event can
    /// type) reaches winit's view as a copy winit 0.30 reads with U+FFFD
    /// in each lone surrogate's place (F-769): read through winit's own
    /// objc2 line with winit's own expression ([`winit_reads`]), where the
    /// key as typed would slice NULL (its strings checked here first: the
    /// read would abort this test). The copy keeps the type, key code,
    /// flags, repeat, time and window number. Cmd-period's goes to winit's
    /// `keyDown:` as a copy too (winit's `cancelOperation:` reads the
    /// current event, which the view cannot replace); one whose strings
    /// read goes to its `cancelOperation:`. Either way it leaves the
    /// translator a cancel note for its key, so it is reported as Escape. A key whose strings read
    /// reaches winit uncopied. The current event is left an
    /// application-defined one, so no later check reads a key-down.
    fn a_key_winit_cannot_read_reaches_it_lossy(t: &mut Fixture) {
        t.focus(ImeMode::Disabled, false);
        let (lone, a) = (lone(), NSString::from_str("a"));
        let split = units(&[0x61, 0xDC00, 0x62]);
        let view: &AnyObject = &t.view;
        // Shift with its left key's device bit, which winit reads.
        let shift = NSEventModifierFlags(NSEventModifierFlags::Shift.0 | 0x2);
        let cases: [(&NSString, &NSString, [&str; 2]); 3] = [
            (&lone, &lone, ["\u{FFFD}", "\u{FFFD}"]),
            (&a, &lone, ["a", "\u{FFFD}"]),
            (&split, &a, ["a\u{FFFD}b", "a"]),
        ];
        for (typed, ignoring, read) in cases {
            for (sel, kind) in [("keyDown:", KEY_DOWN), ("keyUp:", KEY_UP)] {
                let key = keyed(kind, typed, ignoring, t.keys.j, shift, kind == KEY_DOWN);
                assert_eq!(winit_reads(&key), None, "anchor: winit cannot read it");
                let start = WINIT_READ.with_borrow(Vec::len);
                // SAFETY: the view's responder methods, with their
                // signature: an event in, nothing out.
                if kind == KEY_DOWN {
                    let () = unsafe { msg_send![view, keyDown: &*key] };
                } else {
                    let () = unsafe { msg_send![view, keyUp: &*key] };
                }
                let got = winit_read_since(start);
                assert_eq!(got.len(), 1, "{sel} {read:?}: forwarded once: {got:?}");
                assert_eq!(got[0].sel, sel);
                assert_ne!(got[0].event, std::ptr::from_ref(&*key) as usize, "a copy");
                assert_eq!(got[0].strings, Some(read.map(str::to_owned)), "{sel}");
                assert_eq!(got[0].fields, fields_of(&key), "{sel} {read:?}");
            }
        }
        let key = keyed(KEY_DOWN, &a, &a, t.keys.a, shift, false);
        let start = WINIT_READ.with_borrow(Vec::len);
        // SAFETY: as above.
        let () = unsafe { msg_send![view, keyDown: &*key] };
        let got = winit_read_since(start);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].event, std::ptr::from_ref(&*key) as usize, "itself");
        assert_eq!(got[0].strings, Some(["a".to_owned(), "a".to_owned()]));
        // Cmd-period: the key-down made current as AppKit makes one, by
        // taking it from the queue.
        let app = NSApplication::sharedApplication(MainThreadMarker::new().expect("main"));
        let escape = NSString::from_str("\u{1b}");
        for (typed, sel, read) in [
            (&lone, "keyDown:", "\u{FFFD}"),
            (&escape, "cancelOperation:", "\u{1b}"),
        ] {
            let key = keyed(
                KEY_DOWN,
                typed,
                typed,
                ESCAPE,
                NSEventModifierFlags::empty(),
                false,
            );
            make_current(&app, &key);
            let start = WINIT_READ.with_borrow(Vec::len);
            // SAFETY: NSResponder's action, with its signature: a sender
            // in, nothing out.
            let () = unsafe { msg_send![view, cancelOperation: None::<&AnyObject>] };
            let got = winit_read_since(start);
            assert_eq!(got.len(), 1, "{sel}: forwarded once: {got:?}");
            assert_eq!(got[0].sel, sel);
            assert_eq!(
                t.notes.take(|code| code == u32::from(ESCAPE)),
                Some(KeyNote::cancel(u32::from(ESCAPE))),
                "{sel}: the cancel note"
            );
            assert!(t.notes.is_empty(), "{sel}: one note");
            assert_eq!(got[0].strings, Some([read.to_owned(), read.to_owned()]));
            assert_eq!(got[0].fields, fields_of(&key), "{sel}");
        }
        make_current(&app, &app_defined());
        assert!(
            app.currentEvent()
                .is_some_and(|event| event.r#type() != NSEventType::KeyDown),
            "no key-down left current"
        );
    }

    /// The key-down and key-up event types.
    const KEY_DOWN: usize = 10;
    const KEY_UP: usize = 11;

    /// The masks of a key-down (1 << 10) and an application-defined event
    /// (1 << 15).
    const KEY_DOWN_OR_APP_DEFINED: u64 = (1 << 10) | (1 << 15);

    /// The Escape key's code, the same on every layout.
    const ESCAPE: u16 = 53;

    /// Make `event` (a key-down or an application-defined event) the app's
    /// current event, as AppKit does: post it and take it from the queue
    /// (AppKit hands back its own copy, of the same type and fields). The
    /// app's current event then stays set for the later checks.
    fn make_current(app: &NSApplication, event: &NSEvent) {
        app.postEvent_atStart(event, true);
        // SAFETY: NSApplication's method, with its signature: a mask, a
        // nil date (do not wait), a run-loop mode and a `BOOL` in, an
        // event out.
        let taken: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                app,
                nextEventMatchingMask: KEY_DOWN_OR_APP_DEFINED,
                untilDate: std::ptr::null::<AnyObject>(),
                inMode: &*NSString::from_str("kCFRunLoopDefaultMode"),
                dequeue: true
            ]
        };
        let taken = taken.expect("the posted event");
        assert_eq!(taken.r#type(), event.r#type(), "the event posted");
        let current = app.currentEvent().expect("the event taken is current");
        assert_eq!(
            std::ptr::from_ref(&*current),
            std::ptr::from_ref(&*taken),
            "current"
        );
    }

    /// An application-defined event (type 15).
    fn app_defined() -> Retained<NSEvent> {
        // SAFETY: NSEvent's class factory, with its signature: the type, a
        // point, flags, a time, a window number, a nil context, a subtype
        // and two data words in, an event out.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                otherEventWithType: 15usize,
                location: objc2_foundation_03::NSPoint::new(0.0, 0.0),
                modifierFlags: NSEventModifierFlags::empty(),
                timestamp: 0.0f64,
                windowNumber: 0isize,
                context: std::ptr::null::<AnyObject>(),
                subtype: 0i16,
                data1: 0isize,
                data2: 0isize
            ]
        };
        event.expect("an application-defined event")
    }

    /// One lone UTF-16 surrogate, U+D800: a string with no UTF-8 form.
    fn lone() -> Retained<NSString> {
        units(&[0xD800])
    }

    /// Asserts that `string`, as read back from the AppKit object a check
    /// put it in, is one lone surrogate still: one UTF-16 unit and no UTF-8
    /// length. A check that logs it empty would pass with the view's check
    /// gone if the object had dropped it to empty instead.
    fn assert_lone(string: Option<&NSString>, what: &str) {
        let string = string.unwrap_or_else(|| panic!("{what}: no string"));
        assert_eq!(
            (string.length(), string.len()),
            (1, 0),
            "{what}: a lone surrogate still"
        );
    }

    /// `units` as an NSString, unit for unit: a lone surrogate stays one.
    fn units(units: &[u16]) -> Retained<NSString> {
        // SAFETY: NSString's initializer on a fresh allocation, which
        // copies `units.len()` UTF-16 units from a live slice.
        unsafe {
            NSString::initWithCharacters_length(
                NSString::alloc(),
                NonNull::from(units).cast(),
                units.len(),
            )
        }
    }

    /// Whether the debug line `line` holds the field `name` empty.
    fn empty(line: &str, name: &str) -> bool {
        let field = format!("{name}=");
        line.split(' ').any(|word| word == field)
    }

    /// The view's own debug lines (its pass line, its search line) are
    /// timed apart (`log_micros`) and left out of `view_micros` and
    /// `dispatch_micros` (c1's bias fix; review-opus n1): with each line
    /// made to take 20 ms, a passed Cmd-Left and, with the prefilter
    /// switched off, a searched Cmd-J each log at least 20 ms in
    /// `log_micros` and less than 20 ms in the other two. 20 ms, not 2:
    /// the view's own part is 40-200 us headless, so a stall of about
    /// 2 ms no longer fails the check, only one near 20 ms (council c1
    /// recheck, review-opus N5). A stop of the test process inside the
    /// view's own part lands in it too, so a try with a part at or over
    /// 20 ms is made again; a view that timed its lines into its part
    /// fails every try.
    fn the_view_s_log_lines_are_left_out_of_its_part(t: &mut Fixture) {
        /// Tries made before the last one's parts are judged.
        const TRIES: u32 = 5;
        const DISPATCH: &str = "a chord the view declined reached keyDown:";
        let Keys { j, k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let slow = Duration::from_millis(20);
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let slow_us = u64::try_from(slow.as_micros()).expect("20 ms in us");
        let within = |lines: &[String]| {
            lines
                .iter()
                .filter(|line| line.contains(DISPATCH))
                .all(|line| {
                    ["view_micros", "dispatch_micros"]
                        .iter()
                        .all(|part| field(line, part) < slow_us)
                })
        };
        SLOW_LINE.set(Some(slow));
        let mut tries = 0;
        let (passed, searched) = loop {
            tries += 1;
            let passed = captured(tracing::Level::DEBUG, || {
                assert!(!t.dispatch(&typed(left, cmd)), "Cmd-Left passed by");
            });
            menu_chords::set_mode(Mode::Off);
            let searched = captured(tracing::Level::DEBUG, || {
                assert!(!t.dispatch(&typed(j, cmd)), "Cmd-J searched");
            });
            menu_chords::set_mode(Mode::Skip);
            if tries == TRIES || (within(&passed) && within(&searched)) {
                break (passed, searched);
            }
        };
        SLOW_LINE.set(None);
        let slow = slow_us;
        for (what, lines) in [("passed", &passed), ("searched", &searched)] {
            let found: Vec<_> = lines
                .iter()
                .filter(|line| line.contains(DISPATCH))
                .collect();
            assert_eq!(found.len(), 1, "{what}: one dispatch line: {lines:?}");
            let line = found[0];
            assert!(
                field(line, "log_micros") >= slow,
                "{what}: the view's line's time in log_micros: {line:?}"
            );
            for part in ["view_micros", "dispatch_micros"] {
                assert!(
                    field(line, part) < slow,
                    "{what}: the view's line's time not in {part}: {line:?}"
                );
            }
        }
    }

    /// Each of the view's three debug lines (its pass line, its search line
    /// and the whole dispatch's line) names the chord's modifiers (`mods`;
    /// council c1, review-opus N3), so two chords on one key read apart:
    /// Ctrl-Cmd-Left (`cmd+ctrl`, the window run's App Shortcut) is not
    /// Cmd-Left (`cmd`), though both have the characters U+F702. Passed by
    /// (the prefilter on), each chord logs a pass line and a dispatch line;
    /// searched (the prefilter off, the A arm), a search line and a
    /// dispatch line. Opt-Shift-Cmd-Left names the other two modifiers.
    fn each_line_names_its_modifiers(t: &mut Fixture) {
        let Keys { k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let ctrl_cmd = cmd | CGEventFlags::MaskControl;
        let opt_shift_cmd = cmd | CGEventFlags::MaskAlternate | CGEventFlags::MaskShift;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let forwarded = FORWARDED.get();
        let chords = [
            (left, cmd, "cmd"),
            (left, ctrl_cmd, "cmd+ctrl"),
            (left, opt_shift_cmd, "cmd+opt+shift"),
        ];
        for (mode, own) in [
            (Mode::Skip, "the menu prefilter passed a chord by"),
            (Mode::Off, "the menu's key-equivalent search returned"),
        ] {
            menu_chords::set_mode(mode);
            for (code, flags, mods) in chords {
                let lines = captured(tracing::Level::DEBUG, || {
                    assert!(!t.dispatch(&typed(code, flags)), "{mode:?} {mods}");
                });
                for kind in [own, "a chord the view declined reached keyDown:"] {
                    let found: Vec<_> = lines.iter().filter(|line| line.contains(kind)).collect();
                    assert_eq!(found.len(), 1, "{mode:?} {mods}: one {kind:?}: {lines:?}");
                    assert!(
                        found[0].contains(&format!(" mods={mods} ")),
                        "{mode:?}: {kind:?} names {mods}: {:?}",
                        found[0]
                    );
                }
            }
        }
        menu_chords::set_mode(Mode::Skip);
        assert_eq!(FORWARDED.get() - forwarded, 6, "each chord forwarded");
    }

    /// The main menu skips its own search of a key-down the view passed by
    /// on fixed keys (F-564): Cmd-Left, its repeat and Cmd-Right, which no
    /// item holds, make no search by the view or by the main menu, and
    /// each reaches `keyDown:` (winit's view), with `skipped=true` on its
    /// dispatch line; Cmd-Delete in a field (the field's there) is passed
    /// by and skipped too. A held chord is still taken: Cmd-K and Remove's
    /// Cmd-Delete with no field, each searched once by the view, and that
    /// search runs through the main menu's own override (the bar's root is
    /// `KuiMainMenu`).
    fn a_passed_fixed_key_skips_every_search(t: &mut Fixture) {
        let Keys {
            delete,
            k,
            left,
            right,
            ..
        } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let main: &AnyObject = &t.main;
        assert_eq!(
            main.class().name().to_str(),
            Ok("KuiMainMenu"),
            "the bar's root"
        );
        let forwarded = FORWARDED.get();
        let lines = captured(tracing::Level::DEBUG, || {
            assert_eq!(
                t.dispatch_counted(&typed(left, cmd)),
                (false, 0, 0),
                "Cmd-Left: no search"
            );
            assert_eq!(
                t.dispatch_counted(&repeated(left, cmd)),
                (false, 0, 0),
                "its repeat"
            );
            assert_eq!(
                t.dispatch_counted(&typed(right, cmd)),
                (false, 0, 0),
                "Cmd-Right"
            );
        });
        assert_eq!(FORWARDED.get() - forwarded, 3, "each reached keyDown:");
        let dispatches: Vec<_> = lines
            .iter()
            .filter(|line| line.contains("a chord the view declined reached keyDown:"))
            .collect();
        assert_eq!(dispatches.len(), 3, "{lines:?}");
        for line in dispatches {
            assert!(
                line.contains(" how=Passed(Unheld)") && line.contains(" skipped=true"),
                "{line:?}"
            );
        }
        assert!(!menu_chords::marked(), "each mark taken");
        // Cmd-Delete and Cmd-Return in a field: Remove and Send, text chords,
        // take no typed key there.
        t.focus(ImeMode::Text, false);
        let delete_down = typed(delete, cmd);
        assert_eq!(
            t.offer_event(&delete_down),
            (false, 0),
            "Cmd-Delete passed by"
        );
        assert_eq!(t.main_counted(&delete_down), (false, 0), "and skipped");
        let return_down = typed(RETURN, cmd);
        assert_eq!(t.offer_event(&return_down), (false, 0), "Cmd-Return too");
        assert_eq!(t.main_counted(&return_down), (false, 0), "and skipped");
        t.focus(ImeMode::Disabled, false);
        assert_eq!(
            t.dispatch_counted(&typed(k, cmd)),
            (true, 1, by_menu()),
            "Keep: the view's search, through the main menu under its arm"
        );
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        assert_eq!(
            t.dispatch_counted(&typed(delete, cmd)),
            (true, 1, by_menu()),
            "Remove, no field: held, searched, taken"
        );
        assert_eq!(sent(), [(Command::App(REMOVE), true)]);
        assert_eq!(took().len(), 1);
    }

    /// The mark answers only the key-down the view passed by, by pointer:
    /// a fresh key-down of the same chord reaching the main menu is
    /// searched until the view passes it; a mark the main menu never took
    /// (another responder took its key-down) skips no later key-down;
    /// `keyDown:` and the view's `performKeyEquivalent:` for another
    /// key-down (here a key with no Command) drop it, so the same key-down
    /// asked again after either is searched; and the same key-down entering
    /// the view again (as another window's view, which does not offer it)
    /// keeps it.
    fn a_mark_answers_only_its_own_key_down(t: &mut Fixture) {
        let Keys { k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let first = typed(left, cmd);
        assert_eq!(t.offer_event(&first), (false, 0), "passed by");
        assert!(menu_chords::marked(), "marked");
        let fresh = typed(left, cmd);
        assert_eq!(
            t.main_counted(&fresh),
            (false, 1),
            "a fresh key-down: searched"
        );
        assert_eq!(t.offer_event(&fresh), (false, 0), "the view passes it by");
        assert_eq!(
            t.main_counted(&first),
            (false, 1),
            "the first: its mark replaced"
        );
        assert_eq!(t.main_counted(&fresh), (false, 0), "the fresh one: skipped");
        assert!(!menu_chords::marked(), "taken");
        let elsewhere = typed(left, cmd);
        assert_eq!(t.offer_event(&elsewhere), (false, 0));
        assert!(menu_chords::marked(), "a mark the main menu never took");
        assert_eq!(
            t.main_counted(&typed(left, cmd)),
            (false, 1),
            "the next key-down: searched"
        );
        let view: &AnyObject = &t.view;
        // SAFETY: the view's responder method: an event in, nothing out.
        let () = unsafe { msg_send![view, keyDown: &*elsewhere] };
        assert!(!menu_chords::marked(), "keyDown: dropped the mark");
        assert_eq!(
            t.main_counted(&elsewhere),
            (false, 1),
            "searched after keyDown:"
        );
        let held = typed(left, cmd);
        assert_eq!(t.offer_event(&held), (false, 0));
        // SAFETY: the view's method: an event in, a `BOOL` out.
        let again: bool = unsafe { msg_send![view, performKeyEquivalent: &*held] };
        assert!(!again, "not offered: headless, the window is not key");
        assert!(
            menu_chords::marked(),
            "the same key-down entering again: the mark kept"
        );
        assert_eq!(t.main_counted(&held), (false, 0), "and skipped");
        let held = typed(left, cmd);
        assert_eq!(t.offer_event(&held), (false, 0));
        assert!(menu_chords::marked());
        assert!(
            !t.view.offer_as_key(&typed(left, CGEventFlags::empty())),
            "a key with no Command"
        );
        assert!(
            !menu_chords::marked(),
            "the view's performKeyEquivalent: dropped the mark"
        );
        assert_eq!(t.main_counted(&held), (false, 1), "searched after it");
    }

    /// The view's own search of a key-down is never skipped (council c1,
    /// C1): a mark the same key-down left at an earlier entry, when the
    /// view passed it by, is dropped before the view searches it.
    /// Cmd-Delete in a field is passed by (the field's there) and
    /// marked; the focus leaves the field; the same key-down entering the
    /// view again (its mark kept, as for another window's view) is
    /// searched through the main menu and taken by Remove. Cmd-Left,
    /// passed by and marked, entering again after the app became active,
    /// primes: its search runs through the main menu, then the walk.
    fn the_view_s_own_search_is_never_skipped(t: &mut Fixture) {
        let Keys {
            delete, k, left, ..
        } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        t.focus(ImeMode::Text, false);
        let first = typed(delete, cmd);
        assert_eq!(
            t.offer_event(&first),
            (false, 0),
            "Cmd-Delete in a field: passed by"
        );
        assert!(menu_chords::marked(), "Cmd-Delete marked");
        t.focus(ImeMode::Disabled, false);
        let main = menu_chords::main_searches();
        assert_eq!(
            t.offer_event(&first),
            (true, 1),
            "the same key-down, no field: the view's search takes it"
        );
        assert_eq!(
            menu_chords::main_searches() - main,
            by_menu(),
            "the view's search ran (through the main menu under its arm), not skipped"
        );
        assert_eq!(sent(), [(Command::App(REMOVE), true)]);
        assert_eq!(took().len(), 1, "the press told");
        assert!(!menu_chords::marked(), "no mark left");
        let second = typed(left, cmd);
        assert_eq!(t.offer_event(&second), (false, 0), "Cmd-Left: passed by");
        assert!(menu_chords::marked(), "Cmd-Left marked");
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: AppKit's immutable notification name; the object is the
        // application, as AppKit posts it.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
        }
        let main = menu_chords::main_searches();
        assert_eq!(
            t.offer_event(&second),
            (false, 1),
            "the same key-down after activation: primed"
        );
        assert_eq!(
            menu_chords::main_searches() - main,
            1,
            "the priming search ran through the main menu, not skipped"
        );
        assert!(!menu_chords::marked(), "no mark left");
    }

    /// No mark for a chord the view searched, taken (Remove's Cmd-Delete
    /// with no field) or declined (an item outside the bar on Cmd-Up with
    /// no action, greyed, so held but declined), nor for one it did not
    /// offer (its window is not key: headless, it is in none). AppKit's own
    /// search of each still runs.
    fn no_mark_for_a_searched_or_unoffered_chord(t: &mut Fixture) {
        let Keys {
            delete,
            k,
            left,
            up,
            ..
        } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(delete, cmd), (true, 1), "Remove");
        assert_eq!(sent(), [(Command::App(REMOVE), true)]);
        assert_eq!(took().len(), 1);
        assert!(!menu_chords::marked(), "searched and taken: no mark");
        let (window, greyed) = t.add_item("\u{f700}", NSEventModifierFlags::Command, false);
        // SAFETY: no action: AppKit greys the item, which then sends nothing.
        unsafe { greyed.setAction(None) };
        let up_down = typed(up, cmd);
        assert_eq!(
            t.offer_event(&up_down),
            (false, 1),
            "Cmd-Up: held, declined"
        );
        assert!(!menu_chords::marked(), "searched and declined: no mark");
        assert_eq!(
            t.main_counted(&up_down),
            (false, 1),
            "AppKit's own search runs"
        );
        window.removeItem(&greyed);
        let unoffered = typed(left, cmd);
        let view: &AnyObject = &t.view;
        // SAFETY: the view's method: an event in, a `BOOL` out.
        let taken: bool = unsafe { msg_send![view, performKeyEquivalent: &*unoffered] };
        assert!(!taken, "not offered");
        assert!(!menu_chords::marked(), "not offered: no mark");
        assert_eq!(t.main_counted(&unoffered), (false, 1), "searched");
        // Cmd-Up stays held until the next walk: a fresh bar.
        t.install(&BAR, ANSWERED);
    }

    /// A chord the view passes by on a letter (Cmd-J) is never skipped:
    /// AppKit's own search after the view runs. A key-down whose string is
    /// empty (a dead key) or two units, with a fixed key in the other, is
    /// searched by the view and never marked.
    fn a_letter_chord_is_never_skipped(t: &mut Fixture) {
        let Keys { j, k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let lines = captured(tracing::Level::DEBUG, || {
            assert_eq!(
                t.dispatch_counted(&typed(j, cmd)),
                (false, 0, 1),
                "Cmd-J: passed by, AppKit's own search runs"
            );
        });
        assert!(
            lines
                .iter()
                .any(|line| line.contains("reached keyDown:") && line.contains(" skipped=false")),
            "{lines:?}"
        );
        let arrow = "\u{f702}";
        for (typed_chars, ignoring) in [("", arrow), (arrow, ""), ("\u{f702}\u{f702}", arrow)] {
            let event = strung(typed_chars, ignoring, left, NSEventModifierFlags::Command);
            let (_, searches) = t.offer_event(&event);
            assert_eq!(
                searches, 1,
                "{typed_chars:?} typed, {ignoring:?} ignoring modifiers: searched"
            );
            assert!(
                !menu_chords::marked(),
                "{typed_chars:?}, {ignoring:?}: no mark"
            );
            // AppKit's matcher may take a key-down made by hand with an
            // empty string (by its key code): read and drop what it did.
            sent();
            took();
            SYSTEM.set(0);
        }
    }

    /// The skip needs a fixed key in both of a key-down's strings, as the
    /// gate reads them (`fixed_keys(ignoring, typed)`), end to end: a
    /// key-down the view passes by with a fixed key in one string only is
    /// never marked, and the main menu searches it. Control-Cmd-M types
    /// Return (U+000D) but is `m` with no modifiers, as Control-Cmd-C, H,
    /// I, Y and [ type other fixed characters; a layout may type an arrow
    /// on a letter key, or a letter on an arrow key. Were the gate to read
    /// one string twice, or either string alone, AppKit's own search of
    /// such a chord would be skipped (council c1, B1).
    fn a_fixed_key_in_one_string_is_never_skipped(t: &mut Fixture) {
        let Keys { j, k, m, left, .. } = t.keys;
        let cmd = NSEventModifierFlags::Command;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let arrow = "\u{f702}";
        for (typed_chars, ignoring, code, flags) in [
            ("\r", "m", m, cmd | NSEventModifierFlags::Control),
            (arrow, "j", j, cmd),
            ("j", arrow, left, cmd),
        ] {
            let event = strung(typed_chars, ignoring, code, flags);
            assert_eq!(
                t.offer_event(&event),
                (false, 0),
                "{typed_chars:?} typed, {ignoring:?} ignoring modifiers: passed by"
            );
            assert!(
                !menu_chords::marked(),
                "{typed_chars:?} typed, {ignoring:?} ignoring modifiers: one fixed string, no mark"
            );
            assert_eq!(
                t.main_counted(&event),
                (false, 1),
                "{typed_chars:?} typed, {ignoring:?} ignoring modifiers: the main menu searches"
            );
        }
    }

    /// The dev switch (dev builds only): off, the view searches Cmd-Left and
    /// so does the main menu after it; table, only the main menu searches;
    /// shadow, the main menu still searches the key-down it would skip
    /// (and the mark is taken); skip, nobody searches.
    fn the_dev_switch_s_four_modes(t: &mut Fixture) {
        let Keys { k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        for (mode, searches) in [
            (Mode::Off, (1, 2)),
            (Mode::Table, (0, 1)),
            (Mode::Shadow, (0, 1)),
            (Mode::Skip, (0, 0)),
        ] {
            menu_chords::set_mode(mode);
            let counted = t.dispatch_counted(&typed(left, cmd));
            menu_chords::set_mode(Mode::Skip);
            assert_eq!(
                counted,
                (false, searches.0, searches.1),
                "{mode:?}: the view's and the main menu's searches"
            );
            assert!(!menu_chords::marked(), "{mode:?}: no mark left");
        }
    }

    /// Shadow mode reads a chord the skip would lose. A delegate set on the
    /// walked Window menu after its walk (no notice is posted for it)
    /// answers for Cmd-Down, which the table does not hold: the view passes
    /// it by on fixed keys. In shadow mode the main menu still searches it,
    /// the delegate's action runs, and one warning names the chord. In
    /// skip mode the same chord is lost: the residual shadow mode is there
    /// to find.
    fn shadow_mode_reads_a_chord_the_skip_would_lose(t: &mut Fixture) {
        let Keys { down, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let window = t.window_menu();
        // SAFETY: NSObject's initializer on a fresh allocation.
        let delegate: Retained<Answering> = unsafe { msg_send![Answering::alloc(mtm), init] };
        // SAFETY: NSMenu's setter: an object (the delegate, held weakly and
        // kept by this check past its use) in, nothing out.
        let () = unsafe { msg_send![&*window, setDelegate: &*delegate] };
        menu_chords::set_mode(Mode::Shadow);
        let lines = captured(tracing::Level::WARN, || {
            let counted = t.dispatch_counted(&typed(down, cmd));
            menu_chords::set_mode(Mode::Skip);
            assert_eq!(
                counted,
                (true, 0, 1),
                "shadow: the main menu's search took it"
            );
        });
        assert_eq!(SYSTEM.replace(0), 1, "the delegate's action ran once");
        assert!(took().is_empty(), "not the view's offer");
        assert_eq!(lines.len(), 1, "one warning: {lines:?}");
        assert!(
            lines[0].contains("the skip would have lost") && lines[0].contains(" chars=\u{f701}"),
            "{lines:?}"
        );
        assert_eq!(
            t.dispatch_counted(&typed(down, cmd)),
            (false, 0, 0),
            "skip: the same chord lost"
        );
        assert_eq!(SYSTEM.get(), 0);
        // SAFETY: NSMenu's setter: nil in, nothing out.
        let () = unsafe { msg_send![&*window, setDelegate: std::ptr::null::<AnyObject>()] };
        drop(delegate);
    }

    /// A menu whose delegate answers for its items (m2, F-564 council)
    /// opens the table as it is added: its fixed-key chord (Cmd-Down) is
    /// searched by the view and taken, never passed by and skipped.
    fn a_delegate_menu_s_fixed_key_is_searched(t: &mut Fixture) {
        let Keys { down, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        // SAFETY: NSObject's initializer on a fresh allocation.
        let delegate: Retained<Answering> = unsafe { msg_send![Answering::alloc(mtm), init] };
        let filled = NSMenu::new(mtm);
        // SAFETY: NSMenu's setter: the delegate (held weakly, kept by this
        // check past the menu's use) in, nothing out.
        let () = unsafe { msg_send![&*filled, setDelegate: &*delegate] };
        let opener = NSMenuItem::new(mtm);
        opener.setTitle(&NSString::from_str("Filled"));
        opener.setSubmenu(Some(&filled));
        t.main.addItem(&opener);
        for press in ["first", "second"] {
            assert_eq!(
                t.dispatch_counted(&typed(down, cmd)),
                (true, 1, 1),
                "{press} Cmd-Down: searched by the view, taken"
            );
            assert_eq!(SYSTEM.replace(0), 1, "{press}: its action ran once");
            assert_eq!(took().len(), 1, "{press}: the press told");
            let (_, open) = menu_chords::state();
            assert!(open, "{press}: the table is open");
        }
        t.main.removeItem(&opener);
        drop(delegate);
        t.install(&BAR, ANSWERED);
    }

    /// A menu with no delegate that fills itself as a search updates it
    /// (an `NSMenu` subclass adding its item in `update`; the skeptic's
    /// 2.1) opens the table as it is added: before any search it has no
    /// item, and its fixed-key chord (Cmd-Down) is searched by the view,
    /// and so added and taken, never passed by and skipped. Headless,
    /// AppKit's search updates the menu only for a key-down made by hand
    /// (`keyEventWithType:...`, with an arrow's Function and keypad
    /// flags), not for one made from a `CGEvent` (probed 2026-12-01), so
    /// the check types the hand-made one, where the fill happens.
    fn a_menu_filled_in_update_is_searched(t: &mut Fixture) {
        let Keys { down, k, .. } = t.keys;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        // SAFETY: NSMenu's initializer on a fresh allocation of the
        // subclass, which adds no ivars.
        let lazy: Retained<LazyMenu> = unsafe { msg_send![LazyMenu::alloc(mtm), init] };
        let opener = NSMenuItem::new(mtm);
        opener.setTitle(&NSString::from_str("Lazy"));
        opener.setSubmenu(Some(&lazy));
        t.main.addItem(&opener);
        assert_eq!(lazy.numberOfItems(), 0, "no item before a search");
        let arrow = NSEventModifierFlags::Command
            | NSEventModifierFlags::Function
            | NSEventModifierFlags::NumericPad;
        for press in ["first", "second"] {
            let event = strung("\u{f701}", "\u{f701}", down, arrow);
            assert_eq!(
                t.dispatch_counted(&event),
                (true, 1, 1),
                "{press} Cmd-Down: searched by the view, taken"
            );
            assert_eq!(SYSTEM.replace(0), 1, "{press}: its action ran once");
            assert_eq!(took().len(), 1, "{press}: the press told");
        }
        assert_eq!(lazy.numberOfItems(), 1, "filled by the search");
        t.main.removeItem(&opener);
        t.install(&BAR, ANSWERED);
    }

    /// A menu whose class overrides only `numberOfItems`, only `itemArray`
    /// or only `itemAtIndex:` (each calling `NSMenu`'s), added to the bar,
    /// and a delegate set on the main menu itself (one that hears only
    /// `menuNeedsUpdate:`; no notice is posted for it, so the app becomes
    /// active to have the menu walked again) each open the table
    /// (review-opus n3): a search may read or fill the menu's items
    /// through either, so the walk cannot know them. Cmd-Left, which no
    /// item holds, passed by and skipped before, is then searched by the
    /// view and by the main menu, press after press: nothing is skipped.
    fn an_override_or_the_root_s_delegate_opens_the_table(t: &mut Fixture) {
        let mtm = MainThreadMarker::new().expect("the main thread");
        // SAFETY: NSMenu's initializer on fresh allocations of the
        // subclasses, which add no ivars.
        let (counting, array, index): (
            Retained<CountingMenu>,
            Retained<ArrayMenu>,
            Retained<IndexMenu>,
        ) = unsafe {
            (
                msg_send![CountingMenu::alloc(mtm), init],
                msg_send![ArrayMenu::alloc(mtm), init],
                msg_send![IndexMenu::alloc(mtm), init],
            )
        };
        for (what, menu) in [
            ("numberOfItems", Retained::into_super(counting)),
            ("itemArray", Retained::into_super(array)),
            ("itemAtIndex:", Retained::into_super(index)),
        ] {
            walked_and_skipping(t, what);
            let opener = NSMenuItem::new(mtm);
            opener.setTitle(&NSString::from_str(what));
            opener.setSubmenu(Some(&menu));
            t.main.addItem(&opener);
            nothing_skipped(t, &format!("a menu overriding {what} alone"));
            t.main.removeItem(&opener);
            t.install(&BAR, ANSWERED);
        }
        walked_and_skipping(t, "the main menu's delegate");
        // SAFETY: NSObject's initializer on a fresh allocation.
        let delegate: Retained<Updating> = unsafe { msg_send![Updating::alloc(mtm), init] };
        // SAFETY: NSMenu's setter: the delegate (held weakly, kept by this
        // check past the menu's use) in, nothing out.
        let () = unsafe { msg_send![&*t.main, setDelegate: &*delegate] };
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: AppKit's immutable notification name; the object is the
        // application, as AppKit posts it.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
        }
        nothing_skipped(t, "the main menu's delegate");
        // SAFETY: NSMenu's setter: nil in, nothing out.
        let () = unsafe { msg_send![&*t.main, setDelegate: std::ptr::null::<AnyObject>()] };
        drop(delegate);
        t.install(&BAR, ANSWERED);
    }

    /// The menu walked (Cmd-K primes it, or is taken) and Cmd-Left, which
    /// no item holds, passed by and skipped: the control for `what`.
    fn walked_and_skipping(t: &mut Fixture, what: &str) {
        let Keys { k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "{what}: walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(
            t.dispatch_counted(&typed(left, cmd)),
            (false, 0, 0),
            "{what}, before: Cmd-Left passed by and skipped"
        );
        assert!(!menu_chords::state().1, "{what}, before: the table is shut");
    }

    /// Cmd-Left, which no item holds, is searched by the view and then by
    /// the main menu, twice (the first press may prime), and the table is
    /// open: `what` skips nothing.
    fn nothing_skipped(t: &Fixture, what: &str) {
        let cmd = CGEventFlags::MaskCommand;
        for press in ["first", "second"] {
            assert_eq!(
                t.dispatch_counted(&typed(t.keys.left, cmd)),
                (false, 1, 2),
                "{what}, {press} Cmd-Left: searched by the view and the main menu"
            );
            assert!(
                menu_chords::state().1,
                "{what}, {press} Cmd-Left: the table is open"
            );
            assert!(!menu_chords::marked(), "{what}, {press}: no mark");
        }
    }

    /// The app becoming active (`NSApplicationDidBecomeActiveNotification`)
    /// walks the menu again after the next search: Cmd-Left, passed by
    /// before, is searched once (no mark), then passed by again. That
    /// search, the prime, is the menu's own under every arm, so AppKit
    /// fills its lazy menus (Services, Window) before the walk: Cmd-K,
    /// which the route's find takes, primes through the main menu, and only
    /// the next press goes by the arm.
    fn activation_walks_the_menu_again(t: &mut Fixture) {
        let Keys { k, left, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        assert_eq!(t.offer_counted(left, cmd), (false, 0), "passed by");
        let app = NSApplication::sharedApplication(mtm);
        // SAFETY: AppKit's immutable notification name; the object is the
        // application, as AppKit posts it.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
        }
        assert_eq!(
            t.offer_counted(left, cmd),
            (false, 1),
            "after activation: searched, then walked"
        );
        assert!(!menu_chords::marked(), "a primed chord: no mark");
        assert_eq!(t.offer_counted(left, cmd), (false, 0), "passed by again");
        // SAFETY: as above.
        unsafe {
            NSNotificationCenter::defaultCenter()
                .postNotificationName_object(NSApplicationDidBecomeActiveNotification, Some(&app));
        }
        for (main, what) in [
            (1, "the prime: the menu's own search"),
            (by_menu(), "the arm"),
        ] {
            assert_eq!(
                t.dispatch_counted(&typed(k, cmd)),
                (true, 1, main),
                "Keep, {what}"
            );
            assert_eq!(sent(), [(Command::App(KEEP), true)], "{what}");
            assert_eq!(took().len(), 1, "{what}: the press told");
        }
    }

    /// The menus' did-send notices posted while `run` runs.
    fn sends_noticed(run: impl FnOnce()) -> u32 {
        let block = block2_06::RcBlock::new(|_: NonNull<NSNotification>| {
            NOTICES.set(NOTICES.get() + 1);
        });
        let center = NSNotificationCenter::defaultCenter();
        // SAFETY: AppKit's immutable notification name; with no queue the
        // block runs where the notice posts (this thread), and captures
        // nothing; the center copies it.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSMenuDidSendActionNotification),
                None,
                None,
                &block,
            )
        };
        NOTICES.set(0);
        run();
        let token: &AnyObject = observer.as_ref();
        // SAFETY: the token the center returned, removed once.
        unsafe { center.removeObserver(token) };
        NOTICES.replace(0)
    }

    /// The arms that find the item fire the bar's chords as the menu's own
    /// search does, with no search of the main menu (F-563's arm): Keep
    /// (an app item) and each Edit chord, Shift-Cmd-Z's Redo by its
    /// upper-case letter among them and Cmd-Z and Shift-Cmd-Z with Caps
    /// Lock on, send their commands stamped by the key, and each press is
    /// told. `item` asks the item's menu to send the action (one did-send
    /// notice per chord), `send` the application (none). The control, the
    /// menu's own search: the same Keep press searches the main menu once,
    /// and the Caps Lock chords send what the arms sent.
    fn the_no_flash_arms_fire_the_same_chords(t: &mut Fixture) {
        let Keys {
            a, c, k, v, x, z, ..
        } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let shift_cmd = cmd | CGEventFlags::MaskShift;
        let caps = CGEventFlags::MaskAlphaShift;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let arm = menu_fire::fire();
        for (fire, notices) in [(Fire::Item, 1), (Fire::Send, 0)] {
            menu_fire::set_fire(fire);
            t.focus(ImeMode::Disabled, false);
            let mut counted = (false, 0, 0);
            let heard = sends_noticed(|| counted = t.dispatch_counted(&typed(k, cmd)));
            assert_eq!(counted, (true, 1, 0), "{fire:?}: Keep, no main-menu search");
            assert_eq!(heard, notices, "{fire:?}: the did-send notices");
            assert_eq!(sent(), [(Command::App(KEEP), true)], "{fire:?}");
            assert_eq!(took().len(), 1, "{fire:?}: the press told");
            t.focus(ImeMode::Text, true);
            for (code, flags, command) in [
                (z, cmd, Command::Undo),
                (z, shift_cmd, Command::Redo),
                (z, cmd | caps, Command::Undo),
                (z, shift_cmd | caps, Command::Redo),
                (c, cmd, Command::Copy),
                (x, cmd, Command::Cut),
                (v, cmd, Command::Paste),
                (a, cmd, Command::SelectAll),
            ] {
                let counted = t.dispatch_counted(&typed(code, flags));
                assert_eq!(counted, (true, 1, 0), "{fire:?}: {command:?}");
                assert_eq!(sent(), [(command, true)], "{fire:?}: {command:?} once");
                assert_eq!(took().len(), 1, "{fire:?}: {command:?} told");
                let pastes = u32::from(command == Command::Paste);
                pasted_after_the_owed_calls(&format!("{fire:?}: {command:?}"), pastes);
            }
        }
        menu_fire::set_fire(Fire::Menu);
        t.focus(ImeMode::Disabled, false);
        assert_eq!(
            t.dispatch_counted(&typed(k, cmd)),
            (true, 1, 1),
            "the menu's own search"
        );
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        t.focus(ImeMode::Text, true);
        for (flags, command) in [
            (cmd | caps, Command::Undo),
            (shift_cmd | caps, Command::Redo),
        ] {
            let counted = t.dispatch_counted(&typed(z, flags));
            assert_eq!(counted, (true, 1, 1), "the menu's own: {command:?}");
            assert_eq!(sent(), [(command, true)], "the menu's own: {command:?}");
            assert_eq!(took().len(), 1, "the menu's own: {command:?} told");
        }
        menu_fire::set_fire(arm);
    }

    /// A no-flash arm declines an item the view validates off, as the
    /// menu's search does: with the prefilter off (so the view searches a
    /// chord the gate would pass by) and Keep disabled by the window's
    /// words, the arm finds Keep, its validation says no, and the view
    /// falls back to the menu's search inside its offer (AppKit may go on
    /// to a later item on the chord), which declines Cmd-K; AppKit's own
    /// search after the view declines it too, and the key reaches
    /// `keyDown:`. The control: Keep enabled, the arm takes it.
    fn a_no_flash_arm_declines_an_item_validated_off(t: &mut Fixture) {
        let k = t.keys.k;
        let cmd = CGEventFlags::MaskCommand;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        menu_chords::set_mode(Mode::Off);
        let arm = menu_fire::fire();
        for fire in [Fire::Item, Fire::Send] {
            menu_fire::set_fire(fire);
            WORDS.publish(!on(KEEP), 0);
            let forwarded = FORWARDED.get();
            assert_eq!(
                t.dispatch_counted(&typed(k, cmd)),
                (false, 1, 2),
                "{fire:?}: declined by the view's arm, by the menu's search it falls back to, \
                 then by AppKit's search"
            );
            assert_eq!(FORWARDED.get(), forwarded + 1, "{fire:?}: on to keyDown:");
            assert!(sent().is_empty(), "{fire:?}: nothing sent");
            assert!(took().is_empty(), "{fire:?}: nothing told");
            WORDS.publish(u64::MAX, 0);
            assert_eq!(
                t.dispatch_counted(&typed(k, cmd)),
                (true, 1, 0),
                "{fire:?}: the control, enabled"
            );
            assert_eq!(sent(), [(Command::App(KEEP), true)], "{fire:?}");
            assert_eq!(took().len(), 1, "{fire:?}");
        }
        menu_fire::set_fire(arm);
        menu_chords::set_mode(Mode::Skip);
    }

    /// A focused field keeps its Cmd-Delete also when a menu outside the bar
    /// (a pop-up's) holds the chord too: the table cannot name the app's
    /// item then, so the view searches, and the arm that finds Remove asks
    /// it itself, outside any search of the menu. It answers no, as in the
    /// menu's search that follows, so nothing runs. The control: with no
    /// field Remove runs.
    fn a_field_s_chord_held_outside_the_bar_too_stays_the_field_s(t: &mut Fixture) {
        let Keys { delete, k, .. } = t.keys;
        let cmd = CGEventFlags::MaskCommand;
        let mtm = MainThreadMarker::new().expect("the main thread");
        t.focus(ImeMode::Disabled, false);
        assert!(t.offer(k), "walked");
        assert_eq!((sent().len(), took().len()), (1, 1));
        let outside = NSMenu::new(mtm);
        // SAFETY: AppKit's initializer, with a fresh allocation and
        // non-nil strings; the item has no action.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str("Delete"),
                None,
                &NSString::from_str("\u{8}"),
            )
        };
        outside.addItem(&item);
        let arm = menu_fire::fire();
        for fire in [Fire::Item, Fire::Send] {
            menu_fire::set_fire(fire);
            t.focus(ImeMode::Text, false);
            assert_eq!(
                t.offer_counted(delete, cmd),
                (false, 1),
                "{fire:?}: searched, and declined"
            );
            assert!(sent().is_empty(), "{fire:?}: Remove does not run");
            assert!(took().is_empty(), "{fire:?}: nothing told");
            t.focus(ImeMode::Disabled, false);
            assert_eq!(
                t.offer_counted(delete, cmd),
                (true, 1),
                "{fire:?}: no field"
            );
            assert_eq!(sent(), [(Command::App(REMOVE), true)], "{fire:?}");
            assert_eq!(took().len(), 1, "{fire:?}");
        }
        menu_fire::set_fire(arm);
        t.install(&BAR, ANSWERED);
    }

    /// With debug events on, a no-flash arm's search line names the arm
    /// (`fire=item`), says it found its item (`fell_back=false`), gives the
    /// find's time inside `search_to_action` and the key-down's own time
    /// (`key_at`), and keeps the action's stamps, which add up (the host
    /// holds the action 2 ms), and Keep's validation; a held
    /// repeat's line too, with the action that decided `Nothing`. Two
    /// presses 150 ms apart on the event clock log their own times. A key
    /// whose Command layer types another character (a layout that types
    /// `c` under Command on the `k` key, Keep's) falls back to the menu's
    /// search (`fell_back=true`): AppKit may match it by the `c`; its
    /// find, a miss, is timed too (`find_micros`). The control, the menu's
    /// arm: `fire=menu`, no find's time.
    fn a_no_flash_arm_logs_its_line(t: &mut Fixture) {
        let k = t.keys.k;
        t.focus(ImeMode::Disabled, false);
        WORDS.publish(u64::MAX, 0);
        assert!(t.offer(k), "walked");
        assert_eq!(sent().len(), 1);
        assert_eq!(took().len(), 1);
        let arm = menu_fire::fire();
        menu_fire::set_fire(Fire::Item);
        SLOW.set(Some(Duration::from_millis(2)));
        let lines = captured(tracing::Level::DEBUG, || {
            assert!(t.offer(k), "the arm takes Cmd-K");
        });
        SLOW.set(None);
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        let line = search_line(&lines);
        for field in [
            " taken=true",
            " fire=item",
            " fell_back=false",
            " held=true",
            " find_micros=",
            " key_at=",
            " validations=1",
            " action=kuiCommand:",
            " act=Send { command: App(CommandId(2)), commit: false }",
            " item=Keep",
        ] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        assert!(
            field(line, "find_micros") <= field(line, "search_to_action"),
            "the find inside the span before the action: {line:?}"
        );
        assert!(
            field(line, "action_micros") >= 2000,
            "the host's 2 ms inside the action: {line:?}"
        );
        spans_add_up("the arm's press", line);
        let lines = captured(tracing::Level::DEBUG, || {
            let repeat = repeated(k, CGEventFlags::MaskCommand);
            assert!(t.view.offer_as_key(&repeat), "the arm takes the repeat");
        });
        assert_eq!(sent(), [], "a held app chord's repeat sends nothing");
        assert_eq!(took().len(), 1, "the repeat told");
        let line = search_line(&lines);
        for field in [" fire=item", " repeat=true", " act=Nothing", " item=Keep"] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        spans_add_up("the arm's repeat", line);
        let mut times = [0; 2];
        for (time, nanos) in times.iter_mut().zip([5_000_000_000, 5_150_000_000]) {
            let event = typed_at(k, CGEventFlags::MaskCommand, nanos);
            let lines = captured(tracing::Level::DEBUG, || {
                assert!(t.view.offer_as_key(&event), "the arm takes Cmd-K");
            });
            assert_eq!(sent(), [(Command::App(KEEP), true)]);
            assert_eq!(took().len(), 1);
            let line = search_line(&lines);
            let at = Duration::from_secs_f64(event.timestamp()).as_micros();
            *time = field(line, "key_at");
            assert_eq!(u128::from(*time), at, "the key-down's time: {line:?}");
        }
        assert!(
            times[1].abs_diff(times[0]).abs_diff(150_000) <= 1,
            "150 ms apart: {times:?}"
        );
        let cmd = NSEventModifierFlags::Command;
        let lines = captured(tracing::Level::DEBUG, || {
            let (_, searches) = t.offer_event(&strung("c", "k", k, cmd));
            assert_eq!(searches, 1, "searched: the typed c is held");
        });
        // AppKit's matcher on this layout may or may not take it: read and
        // drop what it did.
        sent();
        took();
        let line = search_line(&lines);
        for field in [" fire=item", " fell_back=true", " find_micros="] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        menu_fire::set_fire(Fire::Menu);
        let lines = captured(tracing::Level::DEBUG, || {
            assert!(t.offer(k), "the menu's search takes Cmd-K");
        });
        assert_eq!(sent(), [(Command::App(KEEP), true)]);
        assert_eq!(took().len(), 1);
        let line = search_line(&lines);
        for field in [" fire=menu", " fell_back=false", " key_at="] {
            assert!(line.contains(field), "{field:?} in {line:?}");
        }
        assert!(!line.contains(" find_micros="), "the menu's arm: {line:?}");
        spans_add_up("the menu's press", line);
        menu_fire::set_fire(arm);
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
        right: u16,
        down: u16,
        up: u16,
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
                // The Delete key and the arrows are the same keys on every
                // layout.
                delete: 51,
                left: 123,
                right: 124,
                down: 125,
                up: 126,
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
        strung_ns(&typed, &ignoring, code, flags)
    }

    /// [`strung`] with AppKit's strings, which may have no UTF-8 form.
    fn strung_ns(
        typed: &NSString,
        ignoring: &NSString,
        code: u16,
        flags: NSEventModifierFlags,
    ) -> Retained<NSEvent> {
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
                characters: typed,
                charactersIgnoringModifiers: ignoring,
                isARepeat: false,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    /// A key event of type `kind` ([`KEY_DOWN`], [`KEY_UP`]) of the key
    /// with `code`, with the strings `typed` and `ignoring` and `flags`, a
    /// held key's repeat when `repeat`; its place, time and window number
    /// are not 0, so a copy that lost them shows.
    fn keyed(
        kind: usize,
        typed: &NSString,
        ignoring: &NSString,
        code: u16,
        flags: NSEventModifierFlags,
        repeat: bool,
    ) -> Retained<NSEvent> {
        // SAFETY: NSEvent's class factory, with its signature: a key
        // event's type, a point, flags, a time, a window number, a nil
        // context, two strings, a `BOOL` and a key code in, an event out.
        let event: Option<Retained<NSEvent>> = unsafe {
            msg_send![
                NSEvent::class(),
                keyEventWithType: kind,
                location: objc2_foundation_03::NSPoint::new(4.5, 6.0),
                modifierFlags: flags,
                timestamp: 7.25f64,
                windowNumber: 3isize,
                context: std::ptr::null::<AnyObject>(),
                characters: typed,
                charactersIgnoringModifiers: ignoring,
                isARepeat: repeat,
                keyCode: code
            ]
        };
        event.expect("a key event")
    }

    /// A key-down of the key with `code` typed with `flags` at `nanos` on
    /// the event clock.
    fn typed_at(code: u16, flags: CGEventFlags, nanos: u64) -> Retained<NSEvent> {
        let event = CGEvent::new_keyboard_event(None, code, true).expect("a key event");
        CGEvent::set_flags(Some(&event), flags);
        CGEvent::set_timestamp(Some(&event), nanos);
        NSEvent::eventWithCGEvent(&event).expect("AppKit's key event")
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
