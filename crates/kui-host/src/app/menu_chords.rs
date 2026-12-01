//! The chords the live main menu holds, so the text view asks the menu
//! only about a key-down it could take (F-564).
//!
//! A Command key-down reaches the key window's text view before the menu,
//! and the view offers it to the main menu itself
//! ([`crate::window::text_view`]). AppKit's search of the menu
//! (`NSMenu.performKeyEquivalent:`) cost 64-68 us in a window for a chord
//! no item takes (Cmd-Left in a field, each of its repeats too), and AppKit
//! searches the menu again after the view declines. The view first asks
//! this table, and skips its own search when no item of the live menu can
//! take the chord. AppKit's own search after the view is untouched, so a
//! chord the table misses still reaches the menu: the table only decides
//! whether the view's offer (which takes the latest snapshot first, keeps
//! the key-down for the action and tells the window the menu took the
//! press) or AppKit's own search takes it.
//!
//! **What is cached:** a set of chords, each a folded key-equivalent unit
//! with the item's Command, Option and Control bits, built by walking the
//! live main menu, with every item AppKit or the user added to it: the
//! Services menu's items, the Window menu's Fill, Center, Move & Resize and
//! Enter Full Screen, a user's App Shortcuts (AppKit writes those into the
//! items' own key equivalents). Each chord keeps what holds it: one of the
//! app's items (by its tag, and whether a text field types its chord), or
//! anything else. Items without Command are left out: AppKit matches
//! Command, Option and Control exactly, and the view offers only key-downs
//! with Command.
//!
//! **Superset, never subset.** Every rule leans to a search:
//! - a typed chord is looked up by both its characters: those with no
//!   modifiers but Shift (`charactersIgnoringModifiers`) and those its
//!   modifiers type (`characters`), and passed by only when both miss.
//!   AppKit may match either: a layout that changes letters under Command
//!   (Dvorak - QWERTY Command types `c` where it otherwise types `j`), and a
//!   digit held with Shift that an item names as the digit;
//! - Shift and the function and keypad flags are ignored, on both sides;
//!   letters fold to lower case, the Delete key's U+007F, the Backspace
//!   U+0008 AppKit matches it to and the Forward Delete key's U+F728 (which
//!   an item names as U+007F) to one, the keypad's Enter to Return,
//!   Shift-Tab to Tab, and each mirrored pair (the arrows Left and Right,
//!   `[]`, `{}`, `()`, `<>`) to one, so a right-to-left layout's mirroring
//!   is covered;
//! - a typed character outside ASCII in either string (a non-Latin layout,
//!   a dead key, a layout's own letters, most letters with Option) is
//!   searched: AppKit may match it through another layout;
//! - while the menu holds a key equivalent other than a letter or a
//!   layout-independent key (a digit, punctuation, a character outside
//!   ASCII) that AppKit may localize to the layout
//!   (`allowsAutomaticKeyEquivalentLocalization`), every typed character
//!   key is searched (letters too): the key it is localized to is not
//!   knowable here. Only the layout-independent keys (the arrows, Delete,
//!   Return, Tab, Escape, Space, the function keys) stay exact. AppKit's
//!   standard bar holds letters only;
//! - a key equivalent of more than one unit, or a menu whose delegate
//!   answers for its items (`menuHasKeyEquivalent:...`,
//!   `numberOfItemsInMenu:`, `menuNeedsUpdate:`), opens the table: every
//!   chord is searched.
//!
//! A bar with one digit or punctuation chord (Cmd-comma for Settings,
//! Cmd-1 to 9) makes every letter chord searched: only the fixed keys
//! (the arrows, Delete, Return, Tab, Escape, Space, the function keys) are
//! then passed by. The walk's debug line says so (`wild`).
//!
//! **When it is rebuilt:** walked again after a search whenever the main
//! menu is not the one walked (a new bar, the first key-down), or when a
//! change could not be merged. The first search of a new menu comes before
//! its walk: AppKit fills the Services and Window menus lazily, at the
//! first search. Between walks, an observer of every menu's
//! `NSMenuDidAddItemNotification` and `NSMenuDidChangeItemNotification`
//! merges the added or changed item (and its submenu) into the table, so
//! a key equivalent AppKit or the user adds or changes is held from that
//! moment. A removed item's chord stays held (searched, never wrongly
//! skipped) until the next walk. The observer hears every menu of the
//! process, context and pop-up menus too: a merge that would open the
//! table or make it wild walks the main menu again instead (after the
//! next search), so a menu outside the bar cannot turn the prefilter off
//! for the session.
//!
//! **Residuals** (a chord the view passes by that AppKit's own search
//! still takes, without the view's offer: no snapshot first, no
//! `MenuTook`, no stopped key-up; nothing is dropped): a Services
//! shortcut assigned in System Settings while the app runs, until its
//! first press's refresh adds it; a layout whose Command layer AppKit
//! matches by a character neither of the key-down's strings carries.
//!
//! **Disabled items (PR 5 route item 9).** A chord held only by one of the
//! app's items that the view would validate off (the window's enabled bit
//! clear, or a chord a text field types while a field has the focus) is
//! skipped too: AppKit would grey the item and decline it.
//!
//! **Cost, per Command key-down offered** (main thread): the main menu's
//! read and the walked menu's weak load (two retains), the key-down's two
//! strings and flags (six messages), two relaxed loads, a borrow and up to
//! two binary searches of a few dozen chords; for a held app item, its
//! validation (relaxed loads). No allocation. About 1 us headless
//! (2026-12-01, `target/f564/DESIGN.md`). A walk (about 90 us headless,
//! with the Services and Window menus AppKit fills) runs after a search,
//! only when the menu changed.

use super::menu::ItemTag;

/// Command, Option and Control, the modifiers a chord is compared by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChordMods(u8);

impl ChordMods {
    /// Command, Option and Control as held.
    pub const fn new(command: bool, option: bool, control: bool) -> Self {
        Self(command as u8 | (option as u8) << 1 | (control as u8) << 2)
    }

    /// Command is held.
    pub const fn command(self) -> bool {
        self.0 & 1 == 1
    }
}

/// What holds a chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// One of the app's items, by its tag; `text_chord`: a text field types
    /// its chord ([`crate::window::menu_actions::types_in_text`]).
    App {
        /// The item's tag.
        tag: ItemTag,
        /// A text field types the item's chord.
        text_chord: bool,
    },
    /// Anything else: an Edit or window item, AppKit's own, a service, or
    /// more than one item.
    Other,
}

/// What the table says of a typed chord ([`ChordTable::find`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Found {
    /// No item holds it: the menu would decline it.
    None,
    /// The table cannot tell: search.
    Unknown,
    /// Held.
    Held(Holder),
}

/// The live menu's chords (module doc).
#[derive(Debug, Default)]
pub struct ChordTable {
    /// Each chord's key ([`chord_key`]) and holder, sorted by key.
    entries: Vec<(u32, Holder)>,
    /// A key equivalent AppKit may localize (not a letter, not a fixed
    /// key) is held under Command: every typed character key is searched.
    wild: bool,
    /// Every chord is searched.
    open: bool,
}

/// How a key-equivalent or typed unit is classed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    /// An ASCII letter: AppKit localizes no letter key equivalent.
    Letter,
    /// A key the same on every layout: a control character, Space, Delete
    /// and AppKit's function keys (the arrows, F1 to F35, Home, End...).
    Fixed,
    /// ASCII digits and punctuation: a localized key equivalent may land
    /// on one.
    Symbol,
    /// Outside ASCII: another layout may match it.
    Foreign,
}

/// `unit`'s class.
const fn class(unit: u16) -> Class {
    match unit {
        0x41..=0x5A | 0x61..=0x7A => Class::Letter,
        0x00..=0x20 | 0x7F | 0xF700..=0xF8FF => Class::Fixed,
        0x21..=0x7E => Class::Symbol,
        _ => Class::Foreign,
    }
}

/// `unit` as the table holds it: letters in lower case, the keys AppKit
/// matches to one another as one, each mirrored pair as one.
pub const fn fold(unit: u16) -> u16 {
    match unit {
        0x41..=0x5A => unit + 0x20,
        // NSDeleteCharacter, which a typed Delete carries and AppKit
        // matches to an item's NSBackspaceCharacter, and
        // NSDeleteFunctionKey, which a typed Forward Delete carries and
        // AppKit matches to an item's NSDeleteCharacter: all three as one.
        0x7F | 0xF728 => 0x08,
        // The keypad's Enter to Return; Shift-Tab's backtab to Tab.
        0x03 => 0x0D,
        0x19 => 0x09,
        // Right arrow to Left; `]` `}` `)` `>` to `[` `{` `(` `<`.
        0xF703 => 0xF702,
        0x5D => 0x5B,
        0x7D => 0x7B,
        0x29 => 0x28,
        0x3E => 0x3C,
        _ => unit,
    }
}

/// The table's key for `unit` under `mods`.
const fn chord_key(unit: u16, mods: ChordMods) -> u32 {
    (fold(unit) as u32) << 3 | mods.0 as u32
}

impl ChordTable {
    /// No chord held.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            wild: false,
            open: false,
        }
    }

    /// Hold an item's key equivalent `key` (its UTF-16 units) under
    /// `mods`, for `holder`; `localizable`: AppKit may localize it to the
    /// layout. An item without Command, or with no key equivalent, holds
    /// nothing; one of more than one unit opens the table.
    pub fn add(&mut self, key: &[u16], mods: ChordMods, holder: Holder, localizable: bool) {
        if !mods.command() {
            return;
        }
        let &[unit] = key else {
            self.open |= !key.is_empty();
            return;
        };
        self.wild |= localizable && matches!(class(unit), Class::Symbol | Class::Foreign);
        let key = chord_key(unit, mods);
        match self.entries.binary_search_by_key(&key, |&(key, _)| key) {
            Ok(at) => {
                let held = &mut self.entries[at].1;
                if *held != holder {
                    *held = Holder::Other;
                }
            }
            Err(at) => self.entries.insert(at, (key, holder)),
        }
    }

    /// Search every chord from now on.
    pub const fn open(&mut self) {
        self.open = true;
    }

    /// Whether every chord is searched.
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// What holds the typed chord whose key-down carries `unit` (its
    /// characters with no modifiers but Shift, when they are one unit;
    /// `None` otherwise) under `mods`.
    pub fn find(&self, unit: Option<u16>, mods: ChordMods) -> Found {
        let Some(unit) = unit.filter(|_| !self.open) else {
            return Found::Unknown;
        };
        let class = class(unit);
        if class == Class::Foreign {
            return Found::Unknown;
        }
        let key = chord_key(unit, mods);
        if let Ok(at) = self.entries.binary_search_by_key(&key, |&(key, _)| key) {
            return Found::Held(self.entries[at].1);
        }
        if class != Class::Fixed && self.wild {
            return Found::Unknown;
        }
        Found::None
    }

    /// What holds the typed chord whose key-down carries `ignoring` (its
    /// characters with no modifiers but Shift) and `typed` (the characters
    /// its modifiers type), each when it is one unit (`None` otherwise),
    /// under `mods`: a chord is unheld only when both miss, and held by
    /// one app item only when nothing else holds either.
    pub fn find_typed(&self, ignoring: Option<u16>, typed: Option<u16>, mods: ChordMods) -> Found {
        match (self.find(ignoring, mods), self.find(typed, mods)) {
            (Found::Unknown, _) | (_, Found::Unknown) => Found::Unknown,
            (Found::None, Found::None) => Found::None,
            (Found::Held(holder), Found::None) | (Found::None, Found::Held(holder)) => {
                Found::Held(holder)
            }
            (Found::Held(one), Found::Held(other)) => {
                Found::Held(if one == other { one } else { Holder::Other })
            }
        }
    }

    /// Whether every typed character key is searched ([`Self::add`]).
    pub const fn is_wild(&self) -> bool {
        self.wild
    }

    /// The number of chords held.
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no chord is held.
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// What the view does with an offered chord ([`gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    /// Search the menu.
    Search,
    /// Search the menu, then walk it ([`walked`]): the menu is not the one
    /// walked, or a change could not be merged.
    Prime,
    /// Pass the chord by with no search, for `Pass`'s reason.
    Pass(Pass),
}

/// Why a chord is passed by with no search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pass {
    /// No item of the live menu holds it.
    Unheld,
    /// Held only by one of the app's items the view would validate off.
    Disabled,
}

/// The gate's answer for `found`: `on` says whether the view would
/// validate an app item on, given its tag and whether a text field types
/// its chord.
pub fn decide(found: Found, on: impl FnOnce(ItemTag, bool) -> bool) -> Gate {
    match found {
        Found::None => Gate::Pass(Pass::Unheld),
        Found::Unknown | Found::Held(Holder::Other) => Gate::Search,
        Found::Held(Holder::App { tag, text_chord }) => {
            if on(tag, text_chord) {
                Gate::Search
            } else {
                Gate::Pass(Pass::Disabled)
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::{gate, prefilter, walked};
#[cfg(all(target_os = "macos", feature = "testing"))]
pub use mac::{set_prefilter, state};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    use block2_06::RcBlock;
    use objc2_06::rc::{Retained, Weak};
    use objc2_06::runtime::{NSObjectProtocol, ProtocolObject, Sel};
    use objc2_06::{MainThreadMarker, sel};
    use objc2_app_kit_03::{
        NSEvent, NSEventModifierFlags, NSMenu, NSMenuDidAddItemNotification,
        NSMenuDidChangeItemNotification, NSMenuItem,
    };
    use objc2_foundation_03::{
        NSNotification, NSNotificationCenter, NSNumber, NSString, ns_string,
    };

    use super::{ChordMods, ChordTable, Gate, Holder, ItemTag, decide};
    use crate::window::menu_actions::types_in_text;

    /// The table, for the menu it walked.
    struct Live {
        /// The chords.
        table: RefCell<ChordTable>,
        /// The main menu the table walked, held weakly: one dropped since
        /// loads as none, so a later menu at its address is walked again.
        walked: RefCell<Option<Weak<NSMenu>>>,
        /// A change could not be merged: walk again after the next search.
        dirty: Cell<bool>,
        /// A walk is running: a change meanwhile marks the table dirty.
        walking: Cell<bool>,
        /// The menus' observers, for the process's life.
        observers: OnceCell<[Retained<ProtocolObject<dyn NSObjectProtocol>>; 2]>,
    }

    thread_local! {
        /// The main thread's table: the menus are its objects.
        static LIVE: Live = const {
            Live {
                table: RefCell::new(ChordTable::new()),
                walked: RefCell::new(None),
                dirty: Cell::new(false),
                walking: Cell::new(false),
                observers: OnceCell::new(),
            }
        };
    }

    /// A menu changed off the main thread (AppKit forbids it, but it is
    /// not the table's to trust): walk again.
    static CHANGED_OFF_MAIN: AtomicBool = AtomicBool::new(false);

    /// The prefilter's switch ([`prefilter`]): not read yet, on, or off.
    static PREFILTER: AtomicU8 = AtomicU8::new(UNREAD);
    const UNREAD: u8 = 0;
    const ON: u8 = 1;
    const OFF: u8 = 2;

    /// Whether the view asks the table before it searches the menu.
    ///
    /// On unless `KUI_MENU_PREFILTER=off` is set as the process starts
    /// (read at the first Command key-down), so one build reads a chord's
    /// whole dispatch with the prefilter and without it (F-564's window
    /// A/B). Off, the view searches the menu for every chord it offers, as before
    /// F-564, and nothing is walked. One relaxed load once read.
    pub fn prefilter() -> bool {
        match PREFILTER.load(Ordering::Relaxed) {
            ON => true,
            OFF => false,
            _ => {
                let on = std::env::var_os("KUI_MENU_PREFILTER").is_none_or(|value| value != "off");
                PREFILTER.store(if on { ON } else { OFF }, Ordering::Relaxed);
                tracing::debug!(on, "the menu prefilter's switch (KUI_MENU_PREFILTER)");
                on
            }
        }
    }

    /// Turn the prefilter on or off, for tests ([`prefilter`]).
    #[cfg(feature = "testing")]
    pub fn set_prefilter(on: bool) {
        PREFILTER.store(if on { ON } else { OFF }, Ordering::Relaxed);
    }

    /// What the view does with `event`, a key-down with Command it offers
    /// to `menu`, the main menu ([`Gate`]).
    ///
    /// The chord is looked up by both its strings
    /// ([`ChordTable::find_typed`]). `on` validates an app item as the view
    /// would.
    pub fn gate(menu: &NSMenu, event: &NSEvent, on: impl FnOnce(ItemTag, bool) -> bool) -> Gate {
        let flags = event.modifierFlags();
        let mods = ChordMods::new(
            flags.contains(NSEventModifierFlags::Command),
            flags.contains(NSEventModifierFlags::Option),
            flags.contains(NSEventModifierFlags::Control),
        );
        let one = |chars: Option<Retained<NSString>>| {
            chars
                .filter(|chars| chars.length() == 1)
                .map(|chars| chars.characterAtIndex(0))
        };
        let ignoring = one(event.charactersIgnoringModifiers());
        let typed = one(event.characters());
        let found = LIVE.with(|live| {
            let current = live
                .walked
                .borrow()
                .as_ref()
                .and_then(Weak::load)
                .is_some_and(|walked| std::ptr::eq(Retained::as_ptr(&walked), menu));
            let stale = !current
                || live.dirty.get()
                || CHANGED_OFF_MAIN.load(Ordering::Relaxed)
                || live.walking.get();
            (!stale).then(|| {
                live.table
                    .try_borrow()
                    .map(|table| table.find_typed(ignoring, typed, mods))
            })
        });
        match found {
            Some(Ok(found)) => decide(found, on),
            _ => Gate::Prime,
        }
    }

    /// Walk `menu`, the main menu, after a search ([`Gate::Prime`]).
    ///
    /// The table holds its chords from now on, and an observer merges each
    /// item added or changed later. With debug events on, one line: the
    /// chords held, whether the table is open, whether it is wild (every
    /// typed character key searched: [`ChordTable::add`]), and the walk's
    /// time.
    pub fn walked(menu: &NSMenu) {
        let start = tracing::enabled!(tracing::Level::DEBUG).then(std::time::Instant::now);
        let (held, open, wild) = LIVE.with(|live| {
            if live.walking.replace(true) {
                return (0, false, false);
            }
            live.dirty.set(false);
            CHANGED_OFF_MAIN.store(false, Ordering::Relaxed);
            observe(live);
            let mut table = ChordTable::new();
            walk(menu, &mut table, 0);
            let state = (table.len(), table.is_open(), table.is_wild());
            if let Ok(mut held) = live.table.try_borrow_mut() {
                *held = table;
                *live.walked.borrow_mut() = Some(Weak::new(menu));
            } else {
                live.dirty.set(true);
            }
            live.walking.set(false);
            state
        });
        if let Some(start) = start {
            tracing::debug!(
                held,
                open,
                wild,
                micros = u64::try_from(start.elapsed().as_micros()).unwrap_or(u64::MAX),
                "the menu prefilter walked the main menu"
            );
        }
    }

    /// The deepest menu walked; a deeper one opens the table.
    const DEPTH: u8 = 16;

    /// Hold every item of `menu` and of its submenus in `table`.
    fn walk(menu: &NSMenu, table: &mut ChordTable, depth: u8) {
        if depth > DEPTH || answers(menu) {
            table.open();
            return;
        }
        for at in 0..menu.numberOfItems() {
            if let Some(item) = menu.itemAtIndex(at) {
                hold(&item, table, depth);
            }
        }
    }

    /// Whether `menu`'s delegate answers for its items in a search.
    fn answers(menu: &NSMenu) -> bool {
        // The delegate methods that answer for a menu's items in a search.
        let answering: [Sel; 3] = [
            sel!(menuHasKeyEquivalent:forEvent:target:action:),
            sel!(numberOfItemsInMenu:),
            sel!(menuNeedsUpdate:),
        ];
        menu.delegate().is_some_and(|delegate| {
            answering
                .into_iter()
                .any(|sel| delegate.respondsToSelector(sel))
        })
    }

    /// Hold `item`'s chord and its submenu's in `table`.
    fn hold(item: &NSMenuItem, table: &mut ChordTable, depth: u8) {
        let key = item.keyEquivalent();
        let len = key.length();
        if len > 0 {
            let mask = item.keyEquivalentModifierMask();
            let (command, option, control) = (
                mask.contains(NSEventModifierFlags::Command),
                mask.contains(NSEventModifierFlags::Option),
                mask.contains(NSEventModifierFlags::Control),
            );
            let mods = ChordMods::new(command, option, control);
            let first = key.characterAtIndex(0);
            let holder = if item.action() == Some(sel!(kuiCommand:))
                && let Some(tag) = ItemTag::from_tag(item.tag())
            {
                Holder::App {
                    tag,
                    text_chord: types_in_text(first, command, option, control),
                }
            } else {
                Holder::Other
            };
            // More than one unit opens the table; the second is not read.
            let units = [first, 0];
            table.add(
                &units[..len.min(2)],
                mods,
                holder,
                item.allowsAutomaticKeyEquivalentLocalization(),
            );
        }
        if let Some(submenu) = item.submenu() {
            walk(&submenu, table, depth + 1);
        }
    }

    /// Observe every menu's added and changed items, once.
    fn observe(live: &Live) {
        live.observers.get_or_init(|| {
            let block = RcBlock::new(|note: NonNull<NSNotification>| {
                // SAFETY: the center passes a live notification for the
                // block's call.
                changed(unsafe { note.as_ref() });
            });
            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: AppKit's immutable notification names; with no queue
            // the block runs where the menu posts, and captures nothing; the
            // center copies it.
            unsafe {
                [
                    NSMenuDidAddItemNotification,
                    NSMenuDidChangeItemNotification,
                ]
                .map(|name| {
                    center.addObserverForName_object_queue_usingBlock(
                        Some(name),
                        None,
                        None,
                        &block,
                    )
                })
            }
        });
    }

    /// A menu added or changed the item its notification `note` names:
    /// merge it into the table, or walk again after the next search when
    /// that cannot be done, or when the merge opened the table or made it
    /// wild (the menu may be outside the bar: the walk rebuilds from the
    /// main menu alone). The main thread's table torn down (the process
    /// exiting), nothing.
    fn changed(note: &NSNotification) {
        if MainThreadMarker::new().is_none() {
            CHANGED_OFF_MAIN.store(true, Ordering::Relaxed);
            return;
        }
        let item = note
            .object()
            .and_then(|menu| menu.downcast::<NSMenu>().ok())
            .and_then(|menu| {
                let index = note
                    .userInfo()?
                    .objectForKey(ns_string!("NSMenuItemIndex"))
                    .and_then(|index| index.downcast::<NSNumber>().ok())?
                    .integerValue();
                (0..menu.numberOfItems())
                    .contains(&index)
                    .then(|| menu.itemAtIndex(index))
                    .flatten()
            });
        let _ = LIVE.try_with(|live| {
            let merged = item.is_some_and(|item| {
                !live.walking.get()
                    && live.table.try_borrow_mut().is_ok_and(|mut table| {
                        let before = (table.is_open(), table.is_wild());
                        hold(&item, &mut table, 0);
                        let after = (table.is_open(), table.is_wild());
                        if after != before {
                            tracing::debug!(
                                open = after.0,
                                wild = after.1,
                                "a merged menu item opened the menu prefilter's table: walk again"
                            );
                        }
                        after == before
                    })
            });
            if !merged {
                live.dirty.set(true);
            }
        });
    }

    /// The table's state, for tests: the chords held and whether it is
    /// open.
    #[cfg(feature = "testing")]
    pub fn state() -> (usize, bool) {
        LIVE.with(|live| {
            live.table
                .try_borrow()
                .map_or((0, true), |table| (table.len(), table.is_open()))
        })
    }
}

#[cfg(test)]
mod tests {
    use kui_types::CommandId;

    use super::{ChordMods, ChordTable, Found, Gate, Holder, Pass, decide, fold};
    use crate::app::menu::ItemTag;

    const CMD: ChordMods = ChordMods::new(true, false, false);
    const OPT_CMD: ChordMods = ChordMods::new(true, true, false);
    const CTRL_CMD: ChordMods = ChordMods::new(true, false, true);

    const fn app(id: u16) -> Holder {
        Holder::App {
            tag: ItemTag {
                id: CommandId(id),
                gated: Some(0),
                checkable: None,
            },
            text_chord: false,
        }
    }

    /// The typed chord's unit for `c`, as a key-down carries it.
    fn unit(c: char) -> Option<u16> {
        u16::try_from(u32::from(c)).ok()
    }

    /// A chord is held by its folded unit and its Command, Option and
    /// Control bits: a letter in either case (Shift ignored), and not
    /// under other modifiers.
    #[test]
    fn a_chord_is_held_by_its_letter_and_modifiers() {
        let mut table = ChordTable::new();
        table.add(&['k' as u16], CMD, app(1), true);
        table.add(&['Z' as u16], CMD, Holder::Other, true);
        assert_eq!(table.find(unit('k'), CMD), Found::Held(app(1)));
        assert_eq!(table.find(unit('K'), CMD), Found::Held(app(1)), "Shift");
        assert_eq!(table.find(unit('z'), CMD), Found::Held(Holder::Other));
        assert_eq!(table.find(unit('k'), OPT_CMD), Found::None, "Option");
        assert_eq!(table.find(unit('k'), CTRL_CMD), Found::None, "Control");
        assert_eq!(table.find(unit('j'), CMD), Found::None, "unheld");
        assert_eq!(table.len(), 2);
    }

    /// An item without Command holds nothing (the view offers only
    /// Command key-downs), and neither does an empty key equivalent.
    #[test]
    fn an_item_without_command_holds_nothing() {
        let mut table = ChordTable::new();
        table.add(
            &['f' as u16],
            ChordMods::new(false, false, true),
            Holder::Other,
            true,
        );
        table.add(&[], CMD, Holder::Other, true);
        assert!(table.is_empty());
        assert_eq!(table.find(unit('f'), CTRL_CMD), Found::None);
    }

    /// The keys AppKit matches to one another fold to one: a typed Delete
    /// (U+007F) to an item's Backspace (U+0008), the keypad's Enter to
    /// Return, Shift-Tab to Tab; mirrored pairs fold together.
    #[test]
    fn matched_keys_and_mirrored_pairs_fold_to_one() {
        let mut table = ChordTable::new();
        table.add(&[0x08], CMD, app(1), true);
        table.add(&[0x0D], CMD, Holder::Other, true);
        table.add(&[0x09], CMD, Holder::Other, true);
        table.add(&[0xF702], CMD, Holder::Other, false);
        table.add(&['[' as u16], CMD, Holder::Other, false);
        assert_eq!(table.find(Some(0x7F), CMD), Found::Held(app(1)), "Delete");
        assert_eq!(table.find(Some(0x03), CMD), Found::Held(Holder::Other));
        assert_eq!(table.find(Some(0x19), CMD), Found::Held(Holder::Other));
        assert_eq!(table.find(Some(0xF703), CMD), Found::Held(Holder::Other));
        assert_eq!(table.find(unit(']'), CMD), Found::Held(Holder::Other));
        assert_eq!(table.find(Some(0xF700), CMD), Found::None, "Up: unheld");
        for (a, b) in [('{', '}'), ('(', ')'), ('<', '>')] {
            assert_eq!(fold(a as u16), fold(b as u16), "{a}{b}");
        }
        assert_ne!(fold('a' as u16), fold('b' as u16));
    }

    /// Forward Delete, which an item names as U+007F (Apple's spelling)
    /// and a typed key-down carries as U+F728, folds with Delete and
    /// Backspace: an item on either is held for all three typed keys.
    #[test]
    fn forward_delete_folds_with_delete() {
        let mut table = ChordTable::new();
        table.add(&[0x7F], CTRL_CMD, Holder::Other, true);
        let fd = Some(0xF728);
        assert_eq!(
            table.find_typed(fd, fd, CTRL_CMD),
            Found::Held(Holder::Other)
        );
        assert_eq!(table.find(Some(0x7F), CTRL_CMD), Found::Held(Holder::Other));
        let mut forward = ChordTable::new();
        forward.add(&[0xF728], CMD, app(1), false);
        assert_eq!(forward.find(Some(0x7F), CMD), Found::Held(app(1)));
        assert_eq!(fold(0x7F), fold(0xF728));
        assert_eq!(fold(0x08), fold(0xF728));
        assert_ne!(fold(0xF728), fold(0xF702), "an arrow stays apart");
    }

    /// A typed chord is looked up by both its strings and passed by only
    /// when both miss: a layout that types `c` under Command where it
    /// otherwise types `j` (Dvorak - QWERTY Command) finds Copy's Cmd-C, a
    /// digit held with Shift (`3` typed, `#` ignoring modifiers) finds an
    /// item named by the digit, either string outside ASCII or not one unit
    /// is searched, and two holders make the chord anyone's.
    #[test]
    fn the_typed_characters_are_looked_up_too() {
        let mut table = ChordTable::new();
        table.add(&['c' as u16], CMD, Holder::Other, true);
        table.add(&['3' as u16], CTRL_CMD, app(1), false);
        table.add(&['k' as u16], CMD, app(2), true);
        assert_eq!(
            table.find_typed(unit('j'), unit('c'), CMD),
            Found::Held(Holder::Other),
            "Dvorak - QWERTY Command"
        );
        assert_eq!(
            table.find_typed(unit('#'), unit('3'), CTRL_CMD),
            Found::Held(app(1)),
            "a digit held with Shift"
        );
        assert_eq!(table.find_typed(unit('j'), unit('j'), CMD), Found::None);
        assert_eq!(
            table.find_typed(unit('j'), Some(0x0A), CTRL_CMD),
            Found::None,
            "Control's character, both unheld"
        );
        assert_eq!(
            table.find_typed(unit('j'), unit('∆'), OPT_CMD),
            Found::Unknown
        );
        assert_eq!(table.find_typed(unit('j'), None, CMD), Found::Unknown);
        assert_eq!(table.find_typed(None, unit('j'), CMD), Found::Unknown);
        assert_eq!(
            table.find_typed(unit('k'), unit('k'), CMD),
            Found::Held(app(2)),
            "one holder twice"
        );
        assert_eq!(
            table.find_typed(unit('k'), unit('c'), CMD),
            Found::Held(Holder::Other),
            "two holders"
        );
        assert_eq!(
            table.find_typed(Some(0xF702), Some(0xF702), CMD),
            Found::None,
            "an arrow"
        );
    }

    /// A typed character outside ASCII, or none (a dead key), is searched:
    /// AppKit may match it through another layout.
    #[test]
    fn a_foreign_or_dead_key_is_searched() {
        let table = ChordTable::new();
        assert_eq!(table.find(unit('с'), CMD), Found::Unknown, "Cyrillic");
        assert_eq!(table.find(unit('é'), CMD), Found::Unknown);
        assert_eq!(table.find(None, CMD), Found::Unknown, "dead key");
        assert_eq!(table.find(Some(0xF704), CMD), Found::None, "F1 is fixed");
    }

    /// A key equivalent AppKit may localize, other than a letter or a
    /// fixed key, makes every typed character key searched, letters too;
    /// the fixed keys stay exact, and one AppKit keeps as it is changes
    /// nothing; nor does a localizable letter.
    #[test]
    fn a_localizable_symbol_makes_character_keys_searched() {
        let mut table = ChordTable::new();
        table.add(&[',' as u16], CMD, Holder::Other, false);
        assert_eq!(table.find(unit('1'), CMD), Found::None, "not localized");
        table.add(&[',' as u16], CMD, Holder::Other, true);
        assert_eq!(table.find(unit('1'), CMD), Found::Unknown);
        assert_eq!(table.find(unit(';'), OPT_CMD), Found::Unknown);
        assert_eq!(table.find(unit('j'), CMD), Found::Unknown, "a letter");
        assert_eq!(table.find(Some(0xF702), CMD), Found::None, "an arrow");
        assert_eq!(table.find(Some(0x7F), CMD), Found::None, "Delete");
        assert_eq!(table.find(unit(' '), CMD), Found::None, "Space");
        let mut letters = ChordTable::new();
        letters.add(&['k' as u16], CMD, Holder::Other, true);
        letters.add(&[0xF702], CMD, Holder::Other, true);
        assert_eq!(letters.find(unit('1'), CMD), Found::None, "a letter's");
        assert_eq!(letters.find(unit('j'), CMD), Found::None);
        let mut foreign = ChordTable::new();
        foreign.add(&['ö' as u16], CMD, Holder::Other, true);
        assert_eq!(foreign.find(unit('j'), CMD), Found::Unknown, "ö too");
    }

    /// A key equivalent of more than one unit opens the table: every chord
    /// is searched.
    #[test]
    fn a_long_key_equivalent_opens_the_table() {
        let mut table = ChordTable::new();
        table.add(&[0xD83D, 0xDE00], CMD, Holder::Other, true);
        assert!(table.is_open());
        assert_eq!(table.find(unit('j'), CMD), Found::Unknown);
        let mut open = ChordTable::new();
        open.open();
        assert_eq!(open.find(Some(0xF702), CMD), Found::Unknown);
    }

    /// The same app item held again stays the app's; a second item on
    /// its chord, of the app's or not, makes it anyone's.
    #[test]
    fn a_shared_chord_is_anyone_s() {
        let mut table = ChordTable::new();
        table.add(&['k' as u16], CMD, app(1), true);
        table.add(&['k' as u16], CMD, app(1), true);
        assert_eq!(table.find(unit('k'), CMD), Found::Held(app(1)), "again");
        table.add(&['k' as u16], CMD, app(2), true);
        assert_eq!(table.find(unit('k'), CMD), Found::Held(Holder::Other));
        table.add(&['l' as u16], CMD, app(3), true);
        table.add(&['l' as u16], CMD, Holder::Other, true);
        assert_eq!(table.find(unit('l'), CMD), Found::Held(Holder::Other));
    }

    /// The gate searches what the table cannot tell and what anyone but
    /// the app holds, passes by what nobody holds, and asks the view about
    /// an app item: on, searched; off, passed by.
    #[test]
    fn the_gate_asks_the_view_about_an_app_item() {
        let never = |_: ItemTag, _: bool| -> bool { panic!("not an app item") };
        assert_eq!(decide(Found::None, never), Gate::Pass(Pass::Unheld));
        assert_eq!(decide(Found::Unknown, never), Gate::Search);
        assert_eq!(decide(Found::Held(Holder::Other), never), Gate::Search);
        let Holder::App { tag, .. } = app(1) else {
            unreachable!()
        };
        let held = Found::Held(Holder::App {
            tag,
            text_chord: true,
        });
        assert_eq!(
            decide(held, |asked, text| {
                assert_eq!((asked, text), (tag, true));
                true
            }),
            Gate::Search
        );
        assert_eq!(decide(held, |_, _| false), Gate::Pass(Pass::Disabled));
    }
}
