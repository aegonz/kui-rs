//! The chords the live main menu holds, so the text view asks the menu
//! only about a key-down it could take, and the main menu skips its own
//! search of a fixed key the view passed by (F-564).
//!
//! A Command key-down reaches the key window's text view before the menu,
//! and the view offers it to the main menu itself
//! ([`crate::window::text_view`]); when the view declines, AppKit searches
//! the main menu again. A fresh key-down's first search is the dear one:
//! 64-68 us in a window for a chord no item takes (Cmd-Left in a field,
//! each of its repeats too), 24-25 us headless, where a second search of
//! the same key-down costs about 0.6 us. Skipping only the view's search
//! saves nothing (AppKit's then becomes the first, measured headless), so
//! both halves go:
//! - the view first asks this table, and skips its own search when no item
//!   of the live menu can take the chord ([`gate`]);
//! - when the view in the key window passed a chord by whose two strings
//!   are both fixed keys ([`skippable`]: the arrows and AppKit's other
//!   function keys, Delete, Backspace, Return, Tab, Escape), it marks that
//!   key-down ([`pass`]), and the main menu (`KuiMainMenu`,
//!   [`crate::app::menu`]) answers no for it with no search ([`skips`]).
//!
//! Everything else AppKit does for the key-down still runs: the Apple
//! menu's search, the other windows, menu-bar navigation, status items,
//! symbolic hot keys (after the main menu), the window's `sendEvent:`, the
//! view's `keyDown:` and input methods.
//!
//! **The contract.** A skipped key-down is not searched later, by anyone:
//! a table miss on a skipped chord loses the chord. So the skip is limited
//! to the fixed keys, the same on every layout and in every input source,
//! where the table is exact and no text service, localized key equivalent
//! or layout residual lands in practice. A chord the view passes by on a
//! letter, a digit, a symbol or Space is never skipped: AppKit's own search
//! after the view still sees it, and a table miss there is searched late
//! (the residuals below), never lost. Widening the skip needs its own data
//! (shadow mode, below) and the Services rule below.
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
//!   digit held with Shift that an item names as the digit; a string that
//!   is empty (a dead key) or longer than one unit is searched;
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
//! - a key equivalent of more than one unit, or a menu that fills itself
//!   inside a search, opens the table: every chord is searched. A menu
//!   fills itself when its delegate answers for its items
//!   (`menuHasKeyEquivalent:...`, `numberOfItemsInMenu:`,
//!   `menuNeedsUpdate:`) or its class overrides one of `NSMenu`'s methods a
//!   search calls to read or fill its items (`update`, `numberOfItems`,
//!   `itemArray`, `itemAtIndex:`, and below the main menu
//!   `performKeyEquivalent:`): its items as walked may not be all a search
//!   sees, and an item it adds there on a fixed key would otherwise be
//!   skipped, so lost.
//!
//! A bar with one digit or punctuation chord (Cmd-comma for Settings,
//! Cmd-1 to 9) makes every letter chord searched: only the fixed keys
//! (the arrows, Delete, Return, Tab, Escape, Space, the function keys) are
//! then passed by. The walk's debug line says so (`wild`).
//!
//! **When it is rebuilt:** walked again after a search whenever the main
//! menu is not the one walked (a new bar, the first key-down), when a
//! change could not be merged, and after the app becomes active
//! (`NSApplicationDidBecomeActiveNotification`): a Services shortcut or an
//! App Shortcut can only be changed in another app (System Settings), so
//! the first Command chord after a switch back searches the menu, which
//! refreshes Services, and walks it again. The first search of a new menu
//! comes before its walk: AppKit fills the Services and Window menus
//! lazily, at the first search. Between walks, an observer of every menu's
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
//! **Residuals.** A chord the view passes by on a letter, a digit or a
//! symbol that AppKit's own search still takes, without the view's offer
//! (no snapshot first, no `MenuTook`, no stopped key-up; nothing is
//! dropped): a Services shortcut that appears while the app stays in front
//! (a service installed in the background), until its first press's
//! refresh adds it; a layout whose Command layer AppKit matches by a
//! character neither of the key-down's strings carries. On a fixed key the
//! same misses would lose the chord, as would a delegate set on a walked
//! menu after its walk (no notice is posted for it; KUI's bar sets none).
//! A user's App Shortcut on a fixed key is not rare: since macOS 15 the
//! Window menu holds tiling items (Move & Resize), which users bind to
//! arrow chords. One set before launch should be in its item's key
//! equivalent as the menu is walked. Headless, a user key equivalent given
//! as a launch argument (`NSUserKeyEquivalents`) is, as the F-564
//! council's skeptic read; one set in System Settings is not read yet. One
//! set in System Settings while the app runs is read by the walk after the
//! switch back, if AppKit has re-read it by then: when AppKit re-reads App
//! Shortcuts, and whether it posts a menu notice for them, is not known.
//! F-591's window check reads the first (a shortcut set before launch); for
//! the second the owner's ruling (2026-12-01) is to assume macOS applies a
//! change made while the app runs only after a restart. The dev builds'
//! shadow mode reads whether any of these happens.
//!
//! **Services.** The Services menu lists only the services the responder
//! chain can send to, and AppKit fills it inside a search. Today the text
//! view sends no type (nothing in KUI answers
//! `validRequestorForSendType:returnType:`), so the list does not move with
//! the selection. Once the text field supports Services, a text service
//! appears with a selection, inside a search, and its shortcuts are
//! letters: were the skip ever widened to letters, a passed chord would
//! skip the very search that adds the service, and its shortcut would be
//! lost until some other search ran with the same selection (the
//! activation walk does not help: the app never left the front). So before
//! the skip covers letters, Services support must mark the table stale on
//! each selection change, or letters must stay searched.
//!
//! **Disabled items (PR 5 route item 9).** A chord held only by one of the
//! app's items that the view would validate off (the window's enabled bit
//! clear, or a chord a text field types while a field has the focus) is
//! passed by too: AppKit would grey the item and decline it. On a fixed
//! key (Cmd-Delete in a field) the main menu skips it as well.
//!
//! **The dev switch** ([`mode`]; dev builds only, `cfg(debug_assertions)`):
//! `KUI_DEV_MENU_PREFILTER` ([`MODE_VAR`]), read once, as the bar is
//! installed: `off` (no table and no skip: origin/v2's dispatch, the view
//! searches every chord it offers and nothing is walked), `table` (the
//! table alone: AppKit's own search always runs), `skip` (the table and
//! the skip: release builds' behaviour, and the default) or `shadow` (as
//! `skip`, but the main menu still searches a key-down it would skip, and
//! logs a warning when that search took the chord: a chord `skip` would
//! have lost). Release builds have no switch and always skip.
//!
//! **Cost, per Command key-down offered** (main thread): the main menu's
//! read and the walked menu's weak load (two retains), the key-down's two
//! strings and flags (six messages), two relaxed loads, a borrow and up to
//! three binary searches of a few dozen chords (each string's, and for a
//! chord the gate searches, its `ignoring` unit's alone,
//! [`ChordTable::holds`]); for a held app item, its
//! validation (relaxed loads); for a passed fixed key, one retain (the
//! mark). Per key-down, at the view's `keyDown:` entry, a thread-local
//! take of the mark; at its `performKeyEquivalent:` entry and per
//! main-menu search, a take and a pointer compare. No allocation. About
//! 1 us headless (2026-12-01, the F-564 design's measure). A walk (about
//! 90 us headless, with the Services and Window menus AppKit fills) runs
//! after a search, only when the menu changed or the app became active.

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

    /// Option is held.
    pub const fn option(self) -> bool {
        self.0 & 2 == 2
    }

    /// Control is held.
    pub const fn control(self) -> bool {
        self.0 & 4 == 4
    }
}

/// An offered key-down's chord, read once ([`gate`]) for the gate and for
/// the view's find of its item ([`crate::app::menu_fire`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    /// Its characters with no modifiers but Shift, when one unit.
    pub ignoring: Option<u16>,
    /// The characters its modifiers type, when one unit.
    pub typed: Option<u16>,
    /// Command, Option and Control.
    pub mods: ChordMods,
    /// Shift.
    pub shift: bool,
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
    /// An item opted out of localization on a key equivalent AppKit would
    /// otherwise localize ([`Self::opted_out`]). An item the observer
    /// merged from a menu outside the bar may set it too: that only keeps
    /// the find's walk until the next walk.
    opt_out: bool,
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

/// Whether AppKit may localize a key equivalent of `unit` to the layout.
///
/// That is `allowsAutomaticKeyEquivalentLocalization`'s reach: a digit, a
/// punctuation mark or a character outside ASCII; never a letter or a
/// layout-free key.
pub const fn localizes(unit: u16) -> bool {
    matches!(class(unit), Class::Symbol | Class::Foreign)
}

/// Whether `unit` is one of a pair AppKit mirrors in a right-to-left
/// interface (`allowsAutomaticKeyEquivalentMirroring`): the arrows Left and
/// Right, `[]`, `{}`, `()` and `<>`.
pub const fn mirrors(unit: u16) -> bool {
    matches!(
        unit,
        0xF702 | 0xF703 | 0x5B | 0x5D | 0x7B | 0x7D | 0x28 | 0x29 | 0x3C | 0x3E
    )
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

/// Whether the main menu may skip its search of a key-down carrying `unit`.
///
/// The view passed the key-down by (module doc, "The contract"), and
/// `unit` is a key the same on every layout and input source, that no
/// localized key equivalent, text service or layout residual lands on in
/// practice. These are the arrows and AppKit's other function keys (F1 to
/// F35, Home, End, Page Up and Down, Forward Delete; U+F700 to U+F747,
/// `NSUpArrowFunctionKey` to `NSModeSwitchFunctionKey`), Delete and
/// Backspace, Return and the keypad's Enter, Tab and Shift-Tab's backtab,
/// and Escape: all of the table's fixed class (`Class::Fixed`). Space and
/// the other control characters are left out: Control-Cmd-Space types NUL
/// and Space, the chord of Emoji & Symbols, an item AppKit puts in the Edit
/// menu itself and keys from the system's hot keys. So is the rest of
/// Apple's private-use area past the function keys (U+F748 to U+F8FF):
/// those are characters a layout types (U+F8FF is the Apple logo), not
/// keys.
pub const fn skippable(unit: u16) -> bool {
    matches!(
        unit,
        0x03 | 0x08 | 0x09 | 0x0D | 0x19 | 0x1B | 0x7F | 0xF700..=0xF747
    )
}

/// Whether both of a key-down's strings are one [`skippable`] unit each.
///
/// The strings are `ignoring` (its characters with no modifiers but Shift)
/// and `typed` (those its modifiers type). A chord passed by on them may be
/// skipped by the main menu too.
pub const fn fixed_keys(ignoring: Option<u16>, typed: Option<u16>) -> bool {
    matches!((ignoring, typed), (Some(ignoring), Some(typed)) if skippable(ignoring) && skippable(typed))
}

impl ChordTable {
    /// No chord held.
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            wild: false,
            opt_out: false,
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
        self.wild |= localizable && localizes(unit);
        self.opt_out |= !localizable && localizes(unit);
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

    /// Whether an item holds `unit` (a key-down's characters with no
    /// modifiers but Shift, when one unit) under `mods`, by its key alone:
    /// one binary search, with no class or wild shortcut ([`Self::find`]'s).
    /// True while the table is open: it cannot tell.
    ///
    /// The table holds every Command item the walk saw, hidden ones and
    /// ones removed since included, and the view's find
    /// ([`crate::app::menu_fire`]) takes only an item whose unit folds to
    /// the same key ([`fold`]): a miss here is a find that misses.
    pub fn holds(&self, unit: Option<u16>, mods: ChordMods) -> bool {
        self.open
            || unit.is_some_and(|unit| {
                self.entries
                    .binary_search_by_key(&chord_key(unit, mods), |&(key, _)| key)
                    .is_ok()
            })
    }

    /// Whether an item opted out of AppKit's localization on a key
    /// equivalent it would otherwise localize ([`localizes`]). While none
    /// did, the first item that takes a localizable chord is one AppKit
    /// may localize, so the view's find leaves the chord to the menu's
    /// search without walking.
    ///
    /// Like the rest of the table, it knows an item only as walked or as a
    /// menu notice merged it: an item switched to opt out after the walk
    /// with no notice (`setAllowsAutomaticKeyEquivalentLocalization:`; KUI
    /// never calls it) is fired by the menu's own search, which flashes its
    /// title, until the next walk. No chord is lost.
    pub const fn opted_out(&self) -> bool {
        self.opt_out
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

/// What the gate says of an offered key-down ([`gate`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gated {
    /// What the view does with it.
    pub gate: Gate,
    /// Both of its strings are fixed keys ([`fixed_keys`]): passed by, the
    /// view marks it for the main menu to skip ([`pass`]).
    pub fixed: bool,
    /// The key-down's chord, as read for the gate.
    pub chord: Chord,
    /// The current table holds the chord by its key alone
    /// ([`ChordTable::holds`]); true when the table cannot tell (stale,
    /// open, or the prefilter off). False: the view's find would miss, so
    /// the view fires it by the menu's own search, with no find. Read only
    /// for a chord the gate searches. False for a chord no item holds
    /// ([`Found::None`]); a chord passed by as disabled may read true.
    pub held: bool,
    /// An item opted out of localization ([`ChordTable::opted_out`]); true
    /// when the table cannot tell (stale, open, or the prefilter off).
    pub opt_out: bool,
    /// The table is open ([`ChordTable::is_open`], [`is_open`]), read in the
    /// gate's borrow: the view fires by the menu's own search.
    pub open: bool,
}

impl Gated {
    /// `gate` for `chord` with no table read (stale, or the prefilter off):
    /// the view's find runs as it would with no table. `open` is false: the
    /// prefilter-off caller reads it itself ([`is_open`]).
    pub const fn unread(gate: Gate, chord: Chord) -> Self {
        Self {
            gate,
            fixed: false,
            chord,
            held: true,
            opt_out: true,
            open: false,
        }
    }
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

/// The prefilter's mode ([`mode`], module doc's "The dev switch").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Mode {
    /// No table and no skip: the view searches the menu for every chord it
    /// offers and nothing is walked (origin/v2's dispatch). Dev builds only.
    Off = 0,
    /// The table alone: the view passes an unheld chord by, and AppKit's
    /// own search after it always runs. Dev builds only.
    Table = 1,
    /// The table, and the main menu skips its own search of a fixed key the
    /// view passed by. Release builds' only mode.
    Skip = 2,
    /// As [`Self::Skip`], but the main menu still searches a key-down it
    /// would skip, and warns when that search took the chord. Dev builds
    /// only.
    Shadow = 3,
}

impl Mode {
    /// Whether the view asks the table before it searches.
    pub const fn prefilters(self) -> bool {
        !matches!(self, Self::Off)
    }

    /// Whether the view marks a passed fixed key for the main menu.
    pub const fn marks(self) -> bool {
        matches!(self, Self::Skip | Self::Shadow)
    }

    /// The mode a switch value names: `off`, `table`, `skip` or `shadow`.
    pub fn named(value: &str) -> Option<Self> {
        [Self::Off, Self::Table, Self::Skip, Self::Shadow]
            .into_iter()
            .find(|mode| mode.name() == value)
    }

    /// The mode's switch value.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Table => "table",
            Self::Skip => "skip",
            Self::Shadow => "shadow",
        }
    }
}

/// The dev switch's environment variable: `off`, `table`, `skip` (the
/// default) or `shadow` ([`Mode`]). Read in dev builds only.
pub const MODE_VAR: &str = "KUI_DEV_MENU_PREFILTER";

/// The prefilter's mode. Release builds: [`Mode::Skip`], a constant. Dev
/// builds: [`MODE_VAR`], read once ([`read_switch`]), [`Mode::Skip`] when
/// unset. One relaxed load once read.
#[inline]
pub fn mode() -> Mode {
    #[cfg(not(any(debug_assertions, feature = "testing")))]
    {
        Mode::Skip
    }
    #[cfg(any(debug_assertions, feature = "testing"))]
    {
        switch::mode()
    }
}

/// Whether the view asks the table before it searches ([`Mode::prefilters`]).
#[inline]
pub fn prefilter() -> bool {
    mode().prefilters()
}

/// Read the dev switch now, unless it was read or set already: the bar
/// reads it as it is installed, so no key-down pays the read. Release
/// builds: nothing.
#[inline]
pub fn read_switch() {
    #[cfg(any(debug_assertions, feature = "testing"))]
    let _ = switch::mode();
}

/// Set the mode, for tests ([`mode`]).
#[cfg(feature = "testing")]
pub fn set_mode(mode: Mode) {
    switch::set(mode);
}

/// The dev switch's store: unread, or a [`Mode`] as its `u8`.
#[cfg(any(debug_assertions, feature = "testing"))]
mod switch {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::Mode;

    static MODE: AtomicU8 = AtomicU8::new(UNREAD);
    const UNREAD: u8 = u8::MAX;

    /// The mode, read on the first call.
    pub fn mode() -> Mode {
        match MODE.load(Ordering::Relaxed) {
            0 => Mode::Off,
            1 => Mode::Table,
            3 => Mode::Shadow,
            UNREAD => {
                let read = read();
                match MODE.compare_exchange(
                    UNREAD,
                    read as u8,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => read,
                    Err(_) => mode(),
                }
            }
            _ => Mode::Skip,
        }
    }

    /// The switch's value: [`super::MODE_VAR`] in a dev build, `skip` when
    /// unset or unknown (a warning names the values); `skip` in a release
    /// build with the testing hooks.
    fn read() -> Mode {
        #[cfg(debug_assertions)]
        {
            let value = std::env::var(super::MODE_VAR).ok();
            let mode = value.as_deref().map_or(Some(Mode::Skip), Mode::named);
            let Some(mode) = mode else {
                tracing::warn!(
                    value = value.as_deref().unwrap_or_default(),
                    "{} takes off, table, skip or shadow: skip",
                    super::MODE_VAR
                );
                return Mode::Skip;
            };
            tracing::debug!(
                mode = mode.name(),
                "the menu prefilter's switch ({})",
                super::MODE_VAR
            );
            mode
        }
        #[cfg(not(debug_assertions))]
        {
            Mode::Skip
        }
    }

    /// Set the mode, for tests.
    #[cfg(feature = "testing")]
    pub fn set(mode: Mode) {
        MODE.store(mode as u8, Ordering::Relaxed);
    }
}

#[cfg(target_os = "macos")]
pub use mac::{
    clear, clear_stale, gate, is_open, main_menu_search, pass, searching, skipped, skips, walked,
};
#[cfg(all(target_os = "macos", feature = "testing"))]
pub use mac::{main_searches, marked, state, wild};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::ptr::NonNull;
    use std::sync::atomic::{AtomicBool, Ordering};

    use block2_06::RcBlock;
    use objc2_06::rc::{Retained, Weak};
    use objc2_06::runtime::{NSObjectProtocol, ProtocolObject, Sel};
    use objc2_06::{ClassType, MainThreadMarker, Message, sel};
    use objc2_app_kit_03::{
        NSApplicationDidBecomeActiveNotification, NSEvent, NSEventModifierFlags, NSMenu,
        NSMenuDidAddItemNotification, NSMenuDidChangeItemNotification, NSMenuItem,
    };
    use objc2_foundation_03::{
        NSNotification, NSNotificationCenter, NSNumber, NSString, ns_string,
    };

    use super::{
        Chord, ChordMods, ChordTable, Found, Gate, Gated, Holder, ItemTag, Mode, decide,
        fixed_keys, mode,
    };
    use crate::ns_string::utf8_of;
    use crate::window::menu_actions::types_in_text;

    /// The table, for the menu it walked.
    struct Live {
        /// The chords.
        table: RefCell<ChordTable>,
        /// The main menu the table walked, held weakly: one dropped since
        /// loads as none, so a later menu at its address is walked again.
        walked: RefCell<Option<Weak<NSMenu>>>,
        /// A change could not be merged, or the app became active: walk
        /// again after the next search.
        dirty: Cell<bool>,
        /// A walk is running: a change meanwhile marks the table dirty.
        walking: Cell<bool>,
        /// The menus' and the application's observers, for the process's
        /// life.
        observers: OnceCell<[Retained<ProtocolObject<dyn NSObjectProtocol>>; 3]>,
        /// The key-down the view in the key window last passed by on fixed
        /// keys ([`pass`]), held until the main menu's search of it takes
        /// it ([`skips`]) or the view's next entry drops it ([`clear`]):
        /// retained, so no later key-down can reuse its address.
        mark: Cell<Option<Retained<NSEvent>>>,
        /// The main menu's searches skipped so far, for the whole-dispatch
        /// line ([`skipped`]).
        skips: Cell<u32>,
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
                mark: Cell::new(None),
                skips: Cell::new(0),
            }
        };
    }

    #[cfg(feature = "testing")]
    thread_local! {
        /// The main menu's own searches so far ([`main_searches`]).
        static MAIN_SEARCHES: Cell<u32> = const { Cell::new(0) };
    }

    thread_local! {
        /// The main menu's key searches running on this thread
        /// ([`searching`]).
        static SEARCHING: Cell<u32> = const { Cell::new(0) };
    }

    /// A menu changed off the main thread (AppKit forbids it, but it is
    /// not the table's to trust): walk again.
    static CHANGED_OFF_MAIN: AtomicBool = AtomicBool::new(false);

    impl Chord {
        /// `event`'s chord: its two strings, each when one unit, and its
        /// modifiers, read once.
        pub fn of(event: &NSEvent) -> Self {
            let flags = event.modifierFlags();
            let one = |chars: Option<Retained<NSString>>| {
                chars
                    .filter(|chars| chars.length() == 1)
                    .map(|chars| chars.characterAtIndex(0))
            };
            Self {
                ignoring: one(event.charactersIgnoringModifiers()),
                typed: one(event.characters()),
                mods: ChordMods::new(
                    flags.contains(NSEventModifierFlags::Command),
                    flags.contains(NSEventModifierFlags::Option),
                    flags.contains(NSEventModifierFlags::Control),
                ),
                shift: flags.contains(NSEventModifierFlags::Shift),
            }
        }
    }

    /// What the view does with `event`, a key-down with Command it offers
    /// to `menu`, the main menu ([`Gated`]).
    ///
    /// The answer ([`Gate`]), whether both its strings are fixed keys
    /// ([`Gated::fixed`]), its chord, and what the table says for the
    /// view's find ([`Gated::held`], [`Gated::opt_out`], [`Gated::open`]).
    /// The chord is looked up by both its strings
    /// ([`ChordTable::find_typed`]), and by its `ignoring` unit alone
    /// ([`ChordTable::holds`]), in the same borrow. `on` validates an app
    /// item as the view would.
    pub fn gate(menu: &NSMenu, event: &NSEvent, on: impl FnOnce(ItemTag, bool) -> bool) -> Gated {
        let chord = Chord::of(event);
        let Chord {
            ignoring,
            typed,
            mods,
            ..
        } = chord;
        let read = LIVE.with(|live| {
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
                live.table.try_borrow().map(|table| {
                    let found = table.find_typed(ignoring, typed, mods);
                    // A chord no item holds (`Found::None`) is held by
                    // neither string: no third search. A disabled one still
                    // runs it; nothing reads `held` for a chord passed by.
                    let held = found != Found::None && table.holds(ignoring, mods);
                    let open = table.is_open();
                    (found, held, table.opted_out() || open, open)
                })
            })
        });
        let fixed = fixed_keys(ignoring, typed);
        match read {
            Some(Ok((found, held, opt_out, open))) => Gated {
                gate: decide(found, on),
                fixed,
                chord,
                held,
                opt_out,
                open,
            },
            _ => Gated {
                fixed,
                ..Gated::unread(Gate::Prime, chord)
            },
        }
    }

    /// Mark `event`, so the main menu skips its search of it ([`skips`]).
    ///
    /// The view calls it for a key-down it passed by in the key window with
    /// no search ([`Gate::Pass`]) whose two strings are fixed keys
    /// ([`Gated::fixed`]). Only in a mode that marks ([`Mode::marks`]). One
    /// retain (and the release of an earlier mark), no allocation.
    pub fn pass(event: &NSEvent) {
        if mode().marks() {
            let _ = LIVE.try_with(|live| live.mark.set(Some(event.retain())));
        }
    }

    /// Whether `event` is the key-down the view last marked ([`pass`]).
    ///
    /// Compared by pointer: the main menu then skips its search of it. The
    /// mark is taken on a match, so it answers once. A thread-local take, a
    /// pointer compare and, on a match, a release.
    pub fn skips(event: &NSEvent) -> bool {
        LIVE.try_with(|live| {
            let mark = live.mark.take();
            let skips = mark
                .as_deref()
                .is_some_and(|marked| std::ptr::eq(marked, event));
            if !skips {
                live.mark.set(mark);
            }
            skips
        })
        .unwrap_or(false)
    }

    /// Drop the mark, if any.
    ///
    /// The view's `keyDown:` calls it as it is entered: the main menu has
    /// had its turn, so a mark no main-menu search took (the main menu was
    /// not asked) answers no later key-down and holds no event past its
    /// own dispatch. The view also calls it before its own search of the
    /// menu ([`Gate::Search`], [`Gate::Prime`]), so that search is never
    /// skipped, whatever an earlier entry of the same key-down marked. A
    /// thread-local take; a release when a mark was left.
    pub fn clear() {
        let _ = LIVE.try_with(|live| drop(live.mark.take()));
    }

    /// Drop the mark unless it is `event`'s: a mark an earlier key-down
    /// left.
    ///
    /// The view's `performKeyEquivalent:` calls it as it is entered, so a
    /// mark another responder's taking left behind answers no later
    /// key-down. The same key-down entering another window's view (AppKit
    /// offers a key equivalent to its other windows after the key window)
    /// keeps its mark: that view does not offer it, and the main menu
    /// still skips it. Should the key view's gate search the same key-down
    /// at a later entry (the table changed in between), the view drops the
    /// mark before that search ([`clear`]). A thread-local take, a pointer
    /// compare and, unless it matches, a release.
    pub fn clear_stale(event: &NSEvent) {
        let _ = LIVE.try_with(|live| {
            let mark = live.mark.take();
            if mark
                .as_deref()
                .is_some_and(|marked| std::ptr::eq(marked, event))
            {
                live.mark.set(mark);
            }
        });
    }

    /// The main menu's `performKeyEquivalent:` (`KuiMainMenu`'s, in
    /// [`crate::app::menu`]).
    ///
    /// `search` is `NSMenu`'s own, run unless the key-down is the one the
    /// view passed by and marked ([`skips`]); then the answer is no, with
    /// no search. In shadow mode ([`Mode::Shadow`], dev builds) the search
    /// runs anyway, and a search that took a key-down it would have skipped
    /// logs a warning: a chord the skip would have lost. In a release build
    /// the mode is a constant and the shadow's branch is compiled out.
    pub fn main_menu_search(event: &NSEvent, search: impl FnOnce() -> bool) -> bool {
        let skip = skips(event);
        if mode() == Mode::Shadow {
            let taken = counted(search);
            if skip && taken {
                shadow_hit(event);
            }
            return taken;
        }
        if skip {
            let _ = LIVE.try_with(|live| live.skips.set(live.skips.get().wrapping_add(1)));
            return false;
        }
        counted(search)
    }

    /// Run the main menu's own search, counted for tests, marked as
    /// running ([`searching`]) until it returns or unwinds.
    fn counted(search: impl FnOnce() -> bool) -> bool {
        /// Ends the mark as the search ends.
        struct Searching;
        impl Drop for Searching {
            fn drop(&mut self) {
                SEARCHING.with(|running| running.set(running.get() - 1));
            }
        }
        #[cfg(feature = "testing")]
        MAIN_SEARCHES.with(|count| count.set(count.get().wrapping_add(1)));
        SEARCHING.with(|running| running.set(running.get() + 1));
        let _searching = Searching;
        search()
    }

    /// Whether a key search of the main menu is running on this thread.
    ///
    /// The view's own (which runs through the main menu's override) or
    /// AppKit's after the view declined. A validation inside it is on a
    /// typed chord's path, so it makes no title call (the menu's
    /// run-time titles, `crate::app::menu_titles`). One thread-local read.
    pub fn searching() -> bool {
        SEARCHING.with(|running| running.get() > 0)
    }

    /// Warn, in shadow mode, that the main menu's search took `event`, a
    /// key-down the skip would have lost. Its strings are read checked
    /// ([`utf8_of`]): one with no UTF-8 form is logged empty.
    #[cold]
    pub(super) fn shadow_hit(event: &NSEvent) {
        let text = |chars: Option<Retained<NSString>>| {
            chars
                .and_then(|chars| utf8_of(&chars, str::to_owned))
                .unwrap_or_default()
        };
        tracing::warn!(
            chars = text(event.charactersIgnoringModifiers()).as_str(),
            typed = text(event.characters()).as_str(),
            flags = event.modifierFlags().0,
            repeat = event.isARepeat(),
            "menu prefilter shadow: the main menu took a chord the skip would have lost"
        );
    }

    /// The main menu's searches skipped so far on this thread, for the
    /// view's whole-dispatch debug line.
    pub fn skipped() -> u32 {
        LIVE.try_with(|live| live.skips.get()).unwrap_or(0)
    }

    /// Whether a mark is held ([`pass`]), for tests.
    #[cfg(feature = "testing")]
    pub fn marked() -> bool {
        LIVE.with(|live| {
            let mark = live.mark.take();
            let marked = mark.is_some();
            live.mark.set(mark);
            marked
        })
    }

    /// The main menu's own searches so far on this thread, the view's
    /// through it included ([`main_menu_search`]), for tests.
    #[cfg(feature = "testing")]
    pub fn main_searches() -> u32 {
        MAIN_SEARCHES.with(Cell::get)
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

    /// Hold every item of `menu` and of its submenus in `table`; `depth`:
    /// 0 for the main menu.
    fn walk(menu: &NSMenu, table: &mut ChordTable, depth: u8) {
        if depth > DEPTH || fills_itself(menu, depth) {
            table.open();
            return;
        }
        for at in 0..menu.numberOfItems() {
            if let Some(item) = menu.itemAtIndex(at) {
                hold(&item, table, depth);
            }
        }
    }

    /// Whether `menu`, `depth` menus below the main menu, fills itself
    /// inside a search, so its items as walked may not be all the search
    /// sees (module doc): its delegate answers for its items, or its class
    /// overrides one of `NSMenu`'s methods a search reads or fills its items
    /// by, or, below the main menu, the search itself (the main menu's own
    /// class overrides it to skip, [`main_menu_search`]). With debug events
    /// on, one line names the menu's class and whether its delegate
    /// answers.
    fn fills_itself(menu: &NSMenu, depth: u8) -> bool {
        // The delegate methods that answer for a menu's items in a search.
        let answering: [Sel; 3] = [
            sel!(menuHasKeyEquivalent:forEvent:target:action:),
            sel!(numberOfItemsInMenu:),
            sel!(menuNeedsUpdate:),
        ];
        let delegate = menu.delegate().is_some_and(|delegate| {
            answering
                .into_iter()
                .any(|sel| delegate.respondsToSelector(sel))
        });
        let class = menu.class();
        let base = NSMenu::class();
        let imp = |class: &objc2_06::runtime::AnyClass, sel: Sel| {
            class
                .instance_method(sel)
                .map(|method| method.implementation() as *const ())
        };
        let overrides = |sel: Sel| imp(class, sel) != imp(base, sel);
        let filling = !std::ptr::eq(class, base)
            && ([
                sel!(update),
                sel!(numberOfItems),
                sel!(itemArray),
                sel!(itemAtIndex:),
            ]
            .into_iter()
            .any(overrides)
                || (depth > 0 && overrides(sel!(performKeyEquivalent:))));
        if (delegate || filling) && tracing::enabled!(tracing::Level::DEBUG) {
            tracing::debug!(
                class = class.name().to_str().unwrap_or("?"),
                delegate,
                depth,
                "a menu that fills itself in a search opens the menu prefilter's table"
            );
        }
        delegate || filling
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

    /// Observe every menu's added and changed items, and the
    /// application's activation, once.
    fn observe(live: &Live) {
        live.observers.get_or_init(|| {
            let changes = RcBlock::new(|note: NonNull<NSNotification>| {
                // SAFETY: the center passes a live notification for the
                // block's call.
                changed(unsafe { note.as_ref() });
            });
            let active = RcBlock::new(|_: NonNull<NSNotification>| became_active());
            let center = NSNotificationCenter::defaultCenter();
            // SAFETY: AppKit's immutable notification names; with no queue
            // each block runs where its notification posts, and captures
            // nothing; the center copies it.
            unsafe {
                [
                    (NSMenuDidAddItemNotification, &changes),
                    (NSMenuDidChangeItemNotification, &changes),
                    (NSApplicationDidBecomeActiveNotification, &active),
                ]
                .map(|(name, block)| {
                    center.addObserverForName_object_queue_usingBlock(Some(name), None, None, block)
                })
            }
        });
    }

    /// The application became active: a Services shortcut or an App
    /// Shortcut may have changed in the app the user left (System
    /// Settings), so the next offered chord primes (a search, which
    /// refreshes Services, then a walk). Off the main thread, as a change
    /// there.
    fn became_active() {
        if MainThreadMarker::new().is_none() {
            CHANGED_OFF_MAIN.store(true, Ordering::Relaxed);
            return;
        }
        let _ = LIVE.try_with(|live| live.dirty.set(true));
        tracing::debug!("the app became active: the menu prefilter walks the main menu again");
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

    /// Whether the table is open, so the walk does not vouch for the items
    /// a search sees.
    ///
    /// A menu fills itself inside a search, or a key equivalent is more
    /// than one unit. The view then fires a chord by the menu's own search
    /// ([`crate::app::menu_fire`]). One thread-local read; open while a
    /// walk holds the table.
    pub fn is_open() -> bool {
        LIVE.with(|live| {
            live.table
                .try_borrow()
                .map_or(true, |table| table.is_open())
        })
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

    /// Whether the table is wild ([`ChordTable::is_wild`]), for tests.
    #[cfg(feature = "testing")]
    pub fn wild() -> bool {
        LIVE.with(|live| live.table.try_borrow().is_ok_and(|table| table.is_wild()))
    }
}

#[cfg(test)]
mod tests {
    use kui_types::CommandId;

    use super::{
        ChordMods, ChordTable, Class, Found, Gate, Holder, Mode, Pass, class, decide, fixed_keys,
        fold, skippable,
    };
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

    /// A wild table cannot pass an unheld character chord by, but it can
    /// say it holds no item on it, by its key alone: Cmd-J is not held,
    /// Cmd-, and Cmd-K are, up to a letter's case and a mirrored pair
    /// (the find's own matches fold to one key); the modifiers count. An
    /// open table holds every chord: it cannot tell.
    #[test]
    fn a_wild_table_still_tells_a_chord_it_holds_by_its_key() {
        let mut table = ChordTable::new();
        table.add(&[',' as u16], CMD, Holder::Other, true);
        table.add(&['k' as u16], CMD, Holder::Other, true);
        table.add(&['[' as u16], CMD, Holder::Other, true);
        table.add(&[0x08], CMD, Holder::Other, true);
        assert!(table.is_wild());
        assert_eq!(table.find(unit('j'), CMD), Found::Unknown, "wild");
        assert!(!table.holds(unit('j'), CMD), "Cmd-J held by nothing");
        assert!(table.holds(unit(','), CMD), "Cmd-,");
        assert!(table.holds(unit('k'), CMD) && table.holds(unit('K'), CMD));
        assert!(table.holds(unit(']'), CMD), "the mirrored pair");
        assert!(table.holds(Some(0x7F), CMD), "Delete for Backspace");
        assert!(!table.holds(unit('k'), OPT_CMD), "Option-Cmd-K");
        assert!(!table.holds(None, CMD), "not one unit");
        table.open();
        assert!(table.holds(unit('j'), CMD), "open: cannot tell");
        assert!(table.holds(None, CMD));
    }

    /// An item that keeps a localizable key equivalent as it is opts the
    /// table out; a letter, a fixed key, a localizable item and an item
    /// without Command do not.
    #[test]
    fn an_item_kept_from_localization_opts_out() {
        let mut table = ChordTable::new();
        table.add(&['k' as u16], CMD, Holder::Other, false);
        table.add(&[0xF702], CMD, Holder::Other, false);
        table.add(&['7' as u16], CMD, Holder::Other, true);
        table.add(
            &['7' as u16],
            ChordMods::new(false, false, false),
            Holder::Other,
            false,
        );
        assert!(!table.opted_out(), "a letter, an arrow, a localizable 7");
        table.add(&['7' as u16], OPT_CMD, Holder::Other, false);
        assert!(table.opted_out(), "Option-Cmd-7 kept as it is");
        let mut foreign = ChordTable::new();
        foreign.add(&['ö' as u16], CMD, Holder::Other, false);
        assert!(foreign.opted_out(), "ö kept as it is");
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

    /// The keys the main menu may skip are fixed keys (the same on every
    /// layout), and only the ones the contract names: the arrows and the
    /// other function keys, Delete, Backspace, Return, the keypad's Enter,
    /// Tab, backtab and Escape. No letter, digit, symbol, Space, NUL or
    /// other control character, nothing else outside ASCII, and none of the
    /// private-use characters past AppKit's function keys.
    #[test]
    fn only_fixed_keys_are_skippable() {
        for unit in 0..=u16::MAX {
            if skippable(unit) {
                assert_eq!(class(unit), Class::Fixed, "{unit:#06x}");
            }
        }
        for unit in [
            0x03, 0x08, 0x09, 0x0D, 0x19, 0x1B, 0x7F, 0xF700, 0xF702, 0xF703,
        ] {
            assert!(skippable(unit), "{unit:#06x}");
        }
        for unit in [0xF704, 0xF728, 0xF729, 0xF72B, 0xF72C, 0xF72D, 0xF747] {
            assert!(skippable(unit), "a function key {unit:#06x}");
        }
        for unit in [0xF748, 0xF800, 0xF8FF] {
            assert!(!skippable(unit), "past AppKit's function keys {unit:#06x}");
        }
        for c in [
            'a', 'j', 'Z', '7', ',', '`', ' ', '\0', '\u{0A}', '\u{1C}', 'é', '∆',
        ] {
            assert!(!skippable(c as u16), "{c:?}");
        }
        assert!(!skippable(0xF900), "past AppKit's function keys");
    }

    /// A key-down is a fixed-key chord only when both its strings are one
    /// skippable unit: Cmd-Left and Cmd-Delete are; a letter in either
    /// string (Control's character with a letter ignoring modifiers), an
    /// empty or long string (a dead key) and Control-Cmd-Space's NUL and
    /// Space are not.
    #[test]
    fn a_fixed_chord_needs_both_strings_fixed() {
        let left = Some(0xF702);
        assert!(fixed_keys(left, left), "Cmd-Left");
        assert!(fixed_keys(Some(0x7F), Some(0x7F)), "Cmd-Delete");
        assert!(fixed_keys(Some(0xF728), Some(0xF728)), "Cmd-Forward Delete");
        assert!(!fixed_keys(Some('h' as u16), Some(0x08)), "Control-Cmd-H");
        assert!(!fixed_keys(Some('[' as u16), Some(0x1B)), "Control-Cmd-[");
        assert!(!fixed_keys(None, left), "a dead key's empty string");
        assert!(!fixed_keys(left, None), "a long string");
        assert!(!fixed_keys(Some(0x20), Some(0x00)), "Control-Cmd-Space");
        assert!(!fixed_keys(Some('j' as u16), Some('j' as u16)), "Cmd-J");
    }

    /// The dev switch's values name the four modes, and only they; the
    /// table is asked in every mode but off, and the view marks only for a
    /// mode that skips or shadows.
    #[test]
    fn the_switch_names_four_modes() {
        for mode in [Mode::Off, Mode::Table, Mode::Skip, Mode::Shadow] {
            assert_eq!(Mode::named(mode.name()), Some(mode));
        }
        for value in ["", "on", "OFF", "0", "Skip", "shadow "] {
            assert_eq!(Mode::named(value), None, "{value:?}");
        }
        assert!(!Mode::Off.prefilters() && !Mode::Off.marks());
        assert!(Mode::Table.prefilters() && !Mode::Table.marks());
        assert!(Mode::Skip.prefilters() && Mode::Skip.marks());
        assert!(Mode::Shadow.prefilters() && Mode::Shadow.marks());
    }

    /// The shadow warning reads a key-down's strings checked (F-754): a
    /// key-down whose strings have no UTF-8 form (each a lone surrogate,
    /// which a keyboard layout or a posted event can type) is warned
    /// about with both empty. The unchecked conversion sliced their NULL
    /// `UTF8String`: an abort. The real path never warns about such a
    /// key-down (a skipped key-down has a fixed key in both strings), so
    /// the warning is called directly.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_shadow_warning_logs_strings_with_no_utf8_form_empty() {
        use crate::ns_string::of_units;
        use crate::ns_string::testing::{assert_lone, empty, key_down, logged};

        let event = key_down(&of_units(&[0xD800]));
        assert_lone(event.characters().as_deref(), "the key-down's characters");
        assert_lone(
            event.charactersIgnoringModifiers().as_deref(),
            "its characters with no modifiers",
        );
        let lines = logged(tracing::Level::WARN, || super::mac::shadow_hit(&event));
        assert_eq!(lines.len(), 1, "one warning: {lines:?}");
        assert!(
            empty(&lines[0], "chars") && empty(&lines[0], "typed"),
            "{lines:?}"
        );
    }
}
