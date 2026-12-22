//! The menu bar's plain vocabulary: the commands a menu sends and the bar
//! an app declares.
//!
//! An app declares its bar once, as constant data ([`Menu`], [`Item`]).
//! The host builds the native menus from it, and the core sends the
//! [`Command`]s they raise along the key route. [`check_bar`] holds the
//! rules a bar keeps, and gives the [`CommandIndex`] by which an app
//! enables, disables or checks its items at run time. The types live here
//! so the core, the host and the app can all name them.

use core::fmt;
use core::ops::BitOr;

use crate::{NamedKey, Phrase, own_words, plain};

/// One of an app's own commands, as its items name it.
///
/// An app numbers its commands below 0xFF00. The numbers from there on
/// ([`Self::FIRST_RESERVED`]) are kept for commands of KUI's own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommandId(pub u16);

impl CommandId {
    /// The first of the numbers kept for KUI's own commands: a bar refuses
    /// an item with one of them ([`MenuRule::ReservedNumber`]).
    pub const FIRST_RESERVED: u16 = 0xFF00;

    /// Kept for KUI's Back, to the place shown before. Nothing answers it
    /// yet.
    pub const BACK: Self = Self(0xFFFE);

    /// Kept for KUI's Forward, after [`Self::BACK`]. Nothing answers it yet.
    pub const FORWARD: Self = Self(0xFFFF);
}

/// What a menu item, or its shortcut, asks of a window.
///
/// A command goes where a key goes: to the focused node, then up its
/// ancestors to each node that takes keys. New commands may be added, so a
/// match outside this crate needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Command {
    /// Undo the last change (Cmd-Z).
    Undo,
    /// Redo the last change undone (Shift-Cmd-Z).
    Redo,
    /// Cut the selection to the clipboard (Cmd-X).
    Cut,
    /// Copy the selection to the clipboard (Cmd-C).
    Copy,
    /// Paste the clipboard (Cmd-V). The host reads the clipboard, so its
    /// text travels beside the command, not in this value.
    Paste,
    /// Select everything (Cmd-A).
    SelectAll,
    /// One of the app's own items.
    App(CommandId),
}

/// The longest text a Paste carries, in bytes.
///
/// A host refuses a longer pasteboard text as it refuses an empty one (a
/// beep, nothing sent), and sends one of exactly this length. A window that
/// pastes its own kept clipboard write in place of the host's read
/// (kui-core's `Event::Command`) refuses a longer one the same way.
///
/// It exists only because the window's thread copies a Paste's text into
/// its input queue's arena (kui-app's `translate`), and the arena keeps
/// what it grew to (kui-core's `Pending`). It is not a widget's limit, and
/// the host never learns a widget's limit: a handler whose work grows with
/// the text bounds it itself (kui-widgets' `TextField::max_bytes`). F-549
/// (a Paste's text moved into the queue, not copied) deletes it.
///
/// Its value follows one rule: the arena's copy of a text this long costs
/// at most 1 % of the fastest display period in KUI's native-refresh
/// contract (165 Hz: 60 us) at its median. The copy measured 33-42 us per
/// MiB (kui-host `tests/pasteboard_read.rs`, three runs), and a refused
/// paste of this length costs one dispatch and frame of 13-14 us at the
/// median on a quiet machine (kui-widgets `field_allocations`,
/// `a_paste_steps_against_the_frame_budget`, which asserts 60 us). With
/// other builds running the same row measured 14-88 us, so the 60 us does
/// not always hold under load. The row is warm: the arena has already
/// grown to this length, and the host's text is freed outside the timed
/// span. A real Paste also frees the host's text on the window's thread,
/// and a window's first long paste grows the arena once; neither is in
/// those numbers.
pub const PASTE_CEILING: usize = 1 << 20;

/// The modifier keys a shortcut holds, named for what they do on every
/// platform.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers(u8);

impl Modifiers {
    /// No modifier.
    pub const NONE: Self = Self(0);
    /// The platform's command key: Command on macOS, Ctrl elsewhere. Every
    /// shortcut holds it.
    pub const PRIMARY: Self = Self(1);
    /// Shift.
    pub const SHIFT: Self = Self(1 << 1);
    /// Option on macOS, Alt elsewhere.
    pub const ALT: Self = Self(1 << 2);
    /// Control on macOS; the Super (Windows) key elsewhere, where Ctrl is
    /// [`PRIMARY`](Self::PRIMARY). Not winit's or the web's meta, which is
    /// the command key: that is `PRIMARY` here.
    pub const META: Self = Self(1 << 3);

    /// These modifiers and `other`'s.
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// These modifiers without `other`'s.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// Whether every modifier in `other` is held.
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// The bits: `PRIMARY` 1, `SHIFT` 2, `ALT` 4, `META` 8.
    pub const fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for Modifiers {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        self.with(other)
    }
}

/// The key of a shortcut.
///
/// New keys may be added, so a match outside this crate needs a wildcard
/// arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ShortcutKey {
    /// A character. A letter from `a` to `z` held with Shift is that letter
    /// with [`Modifiers::SHIFT`], so `'A'` to `'Z'` are refused. Shift is
    /// held only with those letters: AppKit matches a character key by the
    /// character the key types with Shift, as the keyboard layout has it,
    /// and leaves Shift out of the match, so a bar writes that character
    /// instead (`'!'`, not `'1'` with Shift). A character from the
    /// private-use block AppKit spells its function, arrow and editing keys
    /// with (U+F700 to U+F8FF) is refused too: those keys are named here.
    Char(char),
    /// A function key, F1 to F20.
    Function(u8),
    /// A key by its name: Enter, Backspace, Delete, an arrow, Home, End,
    /// Page Up or Page Down; a bar refuses another ([`MenuRule::BadKey`];
    /// a function key is [`Self::Function`]).
    ///
    /// Not Enter with Shift: AppKit matches a Return held with Shift to the
    /// Return without it, and the keypad's Enter is another key (it types
    /// U+0003, which a Return chord does not take). Not Backspace with
    /// Shift yet: AppKit keeps Shift for it headless, but no window has
    /// shown Shift-Cmd-Delete reaching its own item.
    ///
    /// A text with the focus keeps some of them with the command key: Cmd
    /// with an arrow moves to a line's or the text's ends (with Shift it
    /// selects to there), Cmd-Backspace deletes to the line's start, and
    /// Cmd-Enter is kept for a text of several lines. A menu item may hold
    /// such a chord (but Cmd-Down, [`MenuRule::KuiShortcut`]), and runs by
    /// it while no text has the focus. While one has, the chord is the
    /// text's, also where the text does nothing with it: a "Send" on
    /// Cmd-Enter does not run yet from a field of one line, only by a click.
    Named(NamedKey),
}

impl ShortcutKey {
    /// The key it is by name, as a key event names it: a function key's
    /// ([`NamedKey::function`]), the named key itself, and Space for `' '`
    /// (a chord takes the space bar as its character); `None` for another
    /// character, or a function key past F20.
    pub const fn named_key(self) -> Option<NamedKey> {
        match self {
            Self::Char(' ') => Some(NamedKey::Space),
            Self::Char(_) => None,
            Self::Function(n) => NamedKey::function(n),
            Self::Named(key) => Some(key),
        }
    }

    /// Whether `self` and `other` are the same key (`==` in a `const`).
    pub const fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Function(a), Self::Function(b)) => a == b,
            (Self::Named(a), Self::Named(b)) => a as u8 == b as u8,
            // Every key by name, so a key added later is decided here.
            (Self::Char(_) | Self::Function(_) | Self::Named(_), _) => false,
        }
    }
}

/// A key and the modifiers held with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    /// The key.
    pub key: ShortcutKey,
    /// The modifiers held with it.
    pub modifiers: Modifiers,
}

impl Shortcut {
    /// `key` with `modifiers`.
    pub const fn new(key: ShortcutKey, modifiers: Modifiers) -> Self {
        Self { key, modifiers }
    }

    /// The character `c` with `modifiers`.
    pub const fn char(c: char, modifiers: Modifiers) -> Self {
        Self::new(ShortcutKey::Char(c), modifiers)
    }

    /// Whether `self` and `other` are the same chord (`==` in a `const`).
    pub const fn same(self, other: Self) -> bool {
        self.key.same(other.key) && self.modifiers.0 == other.modifiers.0
    }
}

/// One item of a menu: a command with its title, or a separator.
///
/// Its title is a [`Phrase`]: `Item::new(plain("New Expense"), NEW)`.
///
/// Every item starts enabled and without a check mark, and the app may
/// change both at run time (`kui_core::phase::Lease::set_command_enabled`
/// and `set_command_checked`). A bar holds at most [`CommandIndex::MAX`] of
/// the app's items, over all its menus; separators and the built-in items
/// do not count.
///
/// A disabled item is greyed and sends nothing once the window hands the
/// change to the host, at the end of the step that wrote it: a click on a
/// menu left open across the change included, and on macOS its typed chord
/// goes on to the window as a key-down. A press the menu matched before then, or a command already waiting in the
/// window, still reaches the handler after the write, so a handler that
/// must not run while the item is disabled checks its own state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    title: Phrase,
    id: Option<CommandId>,
    shortcut: Option<Shortcut>,
    retitled: bool,
    hint: Option<&'static str>,
}

impl Item {
    /// A line between items.
    pub const SEPARATOR: Self = Self {
        title: plain(""),
        id: None,
        shortcut: None,
        retitled: false,
        hint: None,
    };

    /// An item titled `title` that sends [`Command::App`] with `id`.
    pub const fn new(title: Phrase, id: CommandId) -> Self {
        Self {
            title,
            id: Some(id),
            shortcut: None,
            retitled: false,
            hint: None,
        }
    }

    /// With the shortcut `c` and `modifiers` ([`Modifiers::PRIMARY`] at
    /// least).
    #[must_use]
    pub const fn key(self, c: char, modifiers: Modifiers) -> Self {
        self.with_shortcut(Shortcut::char(c, modifiers))
    }

    /// With the shortcut function key `n` (1 to 20) and `modifiers`
    /// ([`Modifiers::PRIMARY`] at least).
    #[must_use]
    pub const fn function(self, n: u8, modifiers: Modifiers) -> Self {
        self.with_shortcut(Shortcut::new(ShortcutKey::Function(n), modifiers))
    }

    /// With the shortcut `key` and `modifiers` ([`Modifiers::PRIMARY`] at
    /// least). A text with the focus keeps some of these chords, Cmd-Enter
    /// among them ([`ShortcutKey::Named`]).
    #[must_use]
    pub const fn named(self, key: NamedKey, modifiers: Modifiers) -> Self {
        self.with_shortcut(Shortcut::new(ShortcutKey::Named(key), modifiers))
    }

    /// With `shortcut`.
    #[must_use]
    pub const fn with_shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcut = Some(shortcut);
        self
    }

    /// The app may change its title at run time
    /// (`kui_core::phase::Lease::set_command_title`); until it does, the
    /// declared title shows. A bar retitles at most
    /// [`CommandIndex::MAX_RETITLED`] items. The menu takes a new title as
    /// it opens, never while it matches a chord, and a hint still follows
    /// it ("Title (B)").
    #[must_use]
    pub const fn retitled(mut self) -> Self {
        self.retitled = true;
        self
    }

    /// With `text` shown after its title in parentheses, "Bold (B)": the
    /// key a hotkey outside the menu answers, for display only. It is never
    /// the item's key equivalent, so it holds no chord and no rule compares
    /// it with another item's; a hotkey the app remaps later leaves it as
    /// declared.
    #[must_use]
    pub const fn hint(mut self, text: &'static str) -> Self {
        self.hint = Some(text);
        self
    }

    /// Whether it is a separator.
    pub const fn is_separator(&self) -> bool {
        self.id.is_none()
    }

    /// Its title; empty for a separator.
    pub const fn title(&self) -> Phrase {
        self.title
    }

    /// The command it sends; `None` for a separator.
    pub const fn id(&self) -> Option<CommandId> {
        self.id
    }

    /// Its shortcut.
    pub const fn shortcut(&self) -> Option<Shortcut> {
        self.shortcut
    }

    /// Whether the app may change its title ([`Self::retitled`]).
    pub const fn is_retitled(&self) -> bool {
        self.retitled
    }

    /// The text shown after its title ([`Self::hint`]).
    pub const fn hint_text(&self) -> Option<&'static str> {
        self.hint
    }
}

/// A menu title the app sets at run time.
///
/// An Undo or Redo action's name, or a retitled item's title
/// ([`Item::retitled`]). Inline UTF-8 of at most [`Self::CAPACITY`] bytes
/// and its length: `Copy`, 64 bytes, no heap.
///
/// [`Self::new`] keeps a longer text's start, cut on a character boundary,
/// and ends it with "…". It first drops a zero-width joiner (U+200D) or a
/// variation selector (U+FE0E, U+FE0F) the cut left last, so the cut never
/// ends on half an emoji sequence's glue. A cut inside another grapheme (a
/// base letter's combining mark, a flag's second half) is kept: this crate
/// has no grapheme segmenter.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct MenuText {
    bytes: [u8; MenuText::CAPACITY],
    len: u8,
}

impl MenuText {
    /// The most bytes a title keeps.
    pub const CAPACITY: usize = 63;

    /// The empty text: a plain "Undo", or a retitled item's declared
    /// title.
    pub const EMPTY: Self = Self {
        bytes: [0; Self::CAPACITY],
        len: 0,
    };

    /// `text`, cut as [`Self::new`] cuts it, for a constant name.
    pub const fn from_static(text: &'static str) -> Self {
        Self::new(text)
    }

    /// `text`, or its start and "…" when it is longer than
    /// [`Self::CAPACITY`] bytes (the type's doc).
    pub const fn new(text: &str) -> Self {
        /// "…", U+2026.
        const ELLIPSIS: [u8; 3] = [0xE2, 0x80, 0xA6];
        let bytes = text.as_bytes();
        let mut out = Self::EMPTY;
        if bytes.len() <= Self::CAPACITY {
            out.copy(bytes, bytes.len());
            return out;
        }
        // Room for the ellipsis, on a character boundary: a continuation
        // byte (0b10xx_xxxx) never starts one.
        let mut end = Self::CAPACITY - ELLIPSIS.len();
        while end > 0 && bytes[end] & 0xC0 == 0x80 {
            end -= 1;
        }
        // Drop the glue the cut left last: a joiner or a variation selector.
        while end >= 3 && is_glue([bytes[end - 3], bytes[end - 2], bytes[end - 1]]) {
            end -= 3;
        }
        out.copy(bytes, end);
        let mut i = 0;
        while i < ELLIPSIS.len() {
            out.bytes[end + i] = ELLIPSIS[i];
            i += 1;
        }
        out.len = (end + ELLIPSIS.len()) as u8;
        out
    }

    /// The first `len` of `bytes`, at most [`Self::CAPACITY`].
    const fn copy(&mut self, bytes: &[u8], len: usize) {
        let mut i = 0;
        while i < len {
            self.bytes[i] = bytes[i];
            i += 1;
        }
        self.len = len as u8;
    }

    /// The text.
    pub const fn as_str(&self) -> &str {
        // Always whole UTF-8: `new` copies a `str` up to a character
        // boundary and adds a whole character.
        match core::str::from_utf8(self.bytes.split_at(self.len as usize).0) {
            Ok(text) => text,
            Err(_) => "",
        }
    }

    /// Whether it is empty.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// Whether `bytes` are U+200D (the zero-width joiner), U+FE0E or U+FE0F
/// (the text and emoji variation selectors), in UTF-8.
const fn is_glue(bytes: [u8; 3]) -> bool {
    matches!(bytes, [0xE2, 0x80, 0x8D] | [0xEF, 0xB8, 0x8E | 0x8F])
}

impl Default for MenuText {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl fmt::Debug for MenuText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// One menu of the bar: a built-in one, placed where the bar lists it, or
/// one of the app's.
///
/// New built-in menus may be added, so a match outside this crate needs a
/// wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Menu {
    /// The app menu (About, Services, Hide, Hide Others, Show All, Quit),
    /// with the app's own items after About. It is the bar's first menu.
    App(&'static [Item]),
    /// The Edit menu: Undo, Redo, Cut, Copy, Paste, Select All.
    Edit,
    /// The Window menu: Minimize, Zoom, Close, Bring All to Front, and the
    /// window list.
    Window,
    /// One of the app's menus.
    Own {
        /// Its title in the bar.
        title: Phrase,
        /// Its items, in order.
        items: &'static [Item],
    },
}

impl Menu {
    /// The app menu's built-in chords: Hide, Hide Others and Quit, in
    /// that order, so a host takes each by its place.
    pub const APP_CHORDS: [Shortcut; 3] = [
        Shortcut::char('h', PRIMARY),
        Shortcut::char('h', PRIMARY.with(Modifiers::ALT)),
        Shortcut::char('q', PRIMARY),
    ];

    /// Edit's: Undo, Redo, Cut, Copy, Paste and Select All, in that order.
    pub const EDIT_CHORDS: [Shortcut; 6] = [
        Shortcut::char('z', PRIMARY),
        Shortcut::char('z', PRIMARY.with(Modifiers::SHIFT)),
        Shortcut::char('x', PRIMARY),
        Shortcut::char('c', PRIMARY),
        Shortcut::char('v', PRIMARY),
        Shortcut::char('a', PRIMARY),
    ];

    /// Window's: Minimize and Close, in that order.
    pub const WINDOW_CHORDS: [Shortcut; 2] =
        [Shortcut::char('m', PRIMARY), Shortcut::char('w', PRIMARY)];

    /// The app menu, with `items` after About.
    pub const fn app(items: &'static [Item]) -> Self {
        Self::App(items)
    }

    /// One of the app's menus, titled `title`.
    pub const fn new(title: Phrase, items: &'static [Item]) -> Self {
        Self::Own { title, items }
    }

    /// The app's own items in it: none in Edit and Window.
    pub const fn items(&self) -> &'static [Item] {
        match *self {
            Self::App(items) | Self::Own { items, .. } => items,
            Self::Edit | Self::Window => &[],
        }
    }

    /// The shortcuts its built-in items hold: Hide, Hide Others and Quit in
    /// the app menu; Undo, Redo, Cut, Copy, Paste and Select All in Edit;
    /// Minimize and Close in Window; none in the app's menus. They are
    /// macOS's; a host that builds the built-in items gives them exactly
    /// these.
    pub const fn built_in_chords(&self) -> &'static [Shortcut] {
        match *self {
            Self::App(_) => &Self::APP_CHORDS,
            Self::Edit => &Self::EDIT_CHORDS,
            Self::Window => &Self::WINDOW_CHORDS,
            Self::Own { .. } => &[],
        }
    }
}

/// The bar with only the built-in menus: the app menu, Edit and Window.
///
/// On macOS the key window's text view answers Edit's items, so this
/// bar's Cmd-A, Cmd-C, Cmd-V, Cmd-X, Cmd-Z and Shift-Cmd-Z send their
/// commands to the window's focus. Cut and Copy show greyed in the menu in
/// a password field and in a field with no selection, yet the view still
/// takes their typed chords: a password field's Cut and Copy beep.
pub const STANDARD_BAR: &[Menu] = &[Menu::app(&[]), Menu::Edit, Menu::Window];

const PRIMARY: Modifiers = Modifiers::PRIMARY;

/// Chords this platform keeps whatever the bar holds, which [`check_bar`]
/// refuses ([`MenuRule::Reserved`]).
///
/// They are its default shortcuts that hold the primary modifier, not every
/// shortcut a user can set. The list is the build target's: this is
/// macOS's, a target with no list yet keeps none, and each host adds its
/// own as it lands.
///
/// On macOS the view and AppKit keep Cmd-period (cancel), Control-Cmd-F and
/// Control-Cmd-Space (the character viewer). Control-Cmd-F stays reserved
/// though it is no longer the full-screen key where Enter Full Screen is
/// bound to Globe-F (the owner's macOS, where Control-Cmd-F reaches the
/// window as a key; window proofs w-1 and w-2, 2026-11-30): earlier macOS
/// versions KUI supports may still bind Enter Full Screen to Control-Cmd-F,
/// and an app's chord there would clash with it (F-576, ADR-060's
/// 2026-12-01 amendment). The Globe-F binding has no Command, so no bar
/// chord can take it.
///
/// The system's hot keys take these before any app sees them: Cmd-Space
/// and Option-Cmd-Space (Spotlight and the Finder's search window),
/// Control-Cmd-Q (lock the screen), Shift-Cmd-Q and Option-Shift-Cmd-Q
/// (log out), Cmd-grave (the app's next window) and Option-Cmd-grave (the
/// window drawer; reserved defensively, not yet confirmed on a Mac), Cmd-F5
/// and Option-Cmd-F5 (VoiceOver and the accessibility shortcuts),
/// Option-Cmd-D (hide the Dock), and the screenshots' Shift-Cmd-3, 4 and 5
/// and Control-Shift-Cmd-3 and 4. A bar writes a digit held with Shift as
/// the character Shift types, so on a US layout those are Cmd-#, Cmd-$ and
/// Cmd-%, and Control-Cmd-# and Control-Cmd-$. macOS keeps Cmd-? (Shift-Cmd-/ on a US
/// layout) to show the Help menu: after the first one the window server
/// sends, a menu holding it no longer takes it.
#[cfg(target_os = "macos")]
pub const RESERVED_CHORDS: &[Shortcut] = &[
    Shortcut::char('.', PRIMARY),
    // Enter Full Screen on macOS versions before Globe-F (see above).
    Shortcut::char('f', PRIMARY.with(Modifiers::META)),
    Shortcut::char(' ', PRIMARY.with(Modifiers::META)),
    Shortcut::char(' ', PRIMARY),
    Shortcut::char(' ', PRIMARY.with(Modifiers::ALT)),
    Shortcut::char('q', PRIMARY.with(Modifiers::META)),
    Shortcut::char('q', PRIMARY.with(Modifiers::SHIFT)),
    Shortcut::char('q', PRIMARY.with(Modifiers::SHIFT).with(Modifiers::ALT)),
    Shortcut::char('`', PRIMARY),
    // Reserved defensively; not confirmed on this Mac.
    Shortcut::char('`', PRIMARY.with(Modifiers::ALT)),
    Shortcut::new(ShortcutKey::Function(5), PRIMARY),
    Shortcut::new(ShortcutKey::Function(5), PRIMARY.with(Modifiers::ALT)),
    Shortcut::char('d', PRIMARY.with(Modifiers::ALT)),
    Shortcut::char('#', PRIMARY),
    Shortcut::char('$', PRIMARY),
    Shortcut::char('%', PRIMARY),
    Shortcut::char('#', PRIMARY.with(Modifiers::META)),
    Shortcut::char('$', PRIMARY.with(Modifiers::META)),
    Shortcut::char('?', PRIMARY),
];

/// Chords this platform keeps whatever the bar holds: none known on this
/// target yet. macOS's list is the only one so far.
#[cfg(not(target_os = "macos"))]
pub const RESERVED_CHORDS: &[Shortcut] = &[];

/// Chords kept for KUI's own lists, tables and trees, on every platform
/// ([`MenuRule::KuiShortcut`]): Command-Down is to open the current row, and
/// Control-Command-Up and Control-Command-Down to move it one place. Nothing
/// answers them yet. A menu matches a chord before any control sees it, so
/// an item on one of these would take it from every list.
const KUI_CHORDS: &[Shortcut] = &[
    Shortcut::new(ShortcutKey::Named(NamedKey::ArrowDown), PRIMARY),
    Shortcut::new(
        ShortcutKey::Named(NamedKey::ArrowUp),
        PRIMARY.with(Modifiers::META),
    ),
    Shortcut::new(
        ShortcutKey::Named(NamedKey::ArrowDown),
        PRIMARY.with(Modifiers::META),
    ),
];

/// The app's items, each by its place: its bit in a window's enabled word
/// and in its checked word, and its run-time title's entry.
///
/// The bits and titles are per window, and the menu shows the key
/// window's. With more than one window, each window's own writer sets
/// its bits from state every window reads.
///
/// A window's run-time titles sit in one set of [`Self::TITLES`] entries:
/// Undo's action name at [`Self::UNDO_TITLE`], Redo's at
/// [`Self::REDO_TITLE`], then each retitled item's title at its entry
/// ([`Self::title_entry`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandIndex {
    commands: [CommandId; CommandIndex::MAX],
    len: u8,
    retitled: [CommandId; CommandIndex::MAX_RETITLED],
    retitled_len: u8,
}

impl CommandIndex {
    /// The most items of the app's a bar may hold, over all its menus: one
    /// bit each in a 64-bit word. Separators and the built-in items (About,
    /// Copy, Minimize) do not count.
    pub const MAX: usize = 64;

    /// The most items a bar may retitle ([`Item::retitled`]): each window
    /// keeps an inline title for each, with no heap.
    pub const MAX_RETITLED: usize = 16;

    /// Undo's entry among a window's run-time titles: its action name.
    pub const UNDO_TITLE: usize = 0;

    /// Redo's entry among a window's run-time titles: its action name.
    pub const REDO_TITLE: usize = 1;

    /// The entries in a window's run-time titles: Undo's, Redo's, then one
    /// per retitled item.
    pub const TITLES: usize = 2 + Self::MAX_RETITLED;

    /// No items.
    pub const EMPTY: Self = Self {
        commands: [CommandId(0); Self::MAX],
        len: 0,
        retitled: [CommandId(0); Self::MAX_RETITLED],
        retitled_len: 0,
    };

    /// The items' ids, in the bar's order: the one at place `i` has bit `i`.
    pub const fn commands(&self) -> &[CommandId] {
        self.commands.split_at(self.len as usize).0
    }

    /// The retitled items' ids, in the bar's order.
    pub const fn retitled(&self) -> &[CommandId] {
        self.retitled.split_at(self.retitled_len as usize).0
    }

    /// `id`'s bit in a window's words, its place among the bar's items;
    /// `None` if the bar holds no such item. A `const fn`, so a bar declared
    /// as a constant names its bits as the program builds.
    pub const fn bit(&self, id: CommandId) -> Option<u32> {
        Self::place(self.commands(), id)
    }

    /// `id`'s entry among a window's run-time titles
    /// ([`Self::TITLES`]); `None` if it is not retitled.
    pub const fn title_entry(&self, id: CommandId) -> Option<usize> {
        match Self::place(self.retitled(), id) {
            Some(place) => Some(2 + place as usize),
            None => None,
        }
    }

    const fn place(ids: &[CommandId], id: CommandId) -> Option<u32> {
        let mut place = 0;
        while place < ids.len() {
            if ids[place].0 == id.0 {
                // At most `MAX`, 64, ids: the place fits.
                return Some(place as u32);
            }
            place += 1;
        }
        None
    }
}

impl Default for CommandIndex {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// A rule a bar breaks ([`check_bar`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MenuRule {
    /// The bar is empty, its first menu is not the app menu, or another
    /// one is.
    AppMenuFirst,
    /// The Edit or the Window menu appears twice.
    Repeated,
    /// A menu or an item has no title (or one of only white space), or an
    /// item's hint is empty or only white space.
    Untitled,
    /// One of the app's menus is titled Edit or Window (in any ASCII case,
    /// white space around it ignored as [`str::trim`] reads it) while that
    /// built-in menu is in the bar: AppKit finds the built-in menus by
    /// their titles to add its own items.
    BuiltInTitle,
    /// A separator has a shortcut, a run-time title or a hint.
    SeparatorHolds,
    /// An id kept for one of KUI's own commands
    /// ([`CommandId::FIRST_RESERVED`] and up).
    ReservedNumber,
    /// An id another item already has.
    SameId,
    /// A shortcut does not hold [`Modifiers::PRIMARY`].
    NoPrimary,
    /// A shortcut's character is a letter from `A` to `Z`: it is written
    /// in lower case, with Shift.
    UpperCase,
    /// A shortcut's character is a control character or one of AppKit's
    /// private-use key characters, or its function key is not F1 to F20.
    BadKey,
    /// A shortcut holds Shift with a key other than a letter from `a` to
    /// `z`, a function key or a named key but Enter and Backspace: AppKit
    /// could not tell it from the chord without Shift, or, for Backspace, no
    /// window has shown yet that it can.
    ShiftedKey,
    /// A shortcut this platform keeps ([`RESERVED_CHORDS`]).
    Reserved,
    /// A shortcut kept for KUI's lists, tables and trees, on every platform:
    /// Command-Down, Control-Command-Up or Control-Command-Down.
    KuiShortcut,
    /// A shortcut another item, or a built-in item, already holds.
    SameChord,
    /// More than [`CommandIndex::MAX`] of the app's commands.
    TooManyCommands,
    /// More than [`CommandIndex::MAX_RETITLED`] retitled items.
    TooManyRetitled,
}

/// Where a bar breaks a rule, and which.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct MenuError {
    /// The menu's place in the bar.
    pub menu: usize,
    /// The item's place in that menu; `None` for the menu itself.
    pub item: Option<usize>,
    /// The rule broken.
    pub rule: MenuRule,
}

impl MenuRule {
    /// What the rule asks, as [`MenuError`]'s `Display` says it; a
    /// `const fn`, so [`assert_bar`] can fail a build with it.
    pub const fn message(self) -> &'static str {
        match self {
            Self::AppMenuFirst => "the app menu must be the bar's first menu, and its only one",
            Self::Repeated => "the Edit and Window menus may each appear once",
            Self::Untitled => "a menu or an item needs a title, and a hint some text",
            Self::BuiltInTitle => {
                "an app's menu may not take the title of a built-in menu the bar holds"
            }
            Self::SeparatorHolds => "a separator takes no shortcut, run-time title or hint",
            Self::ReservedNumber => "command numbers from 0xFF00 are kept for KUI's own commands",
            Self::SameId => "another item already has this id",
            Self::NoPrimary => "a shortcut must hold the primary modifier",
            Self::UpperCase => {
                "a shortcut's letter from A to Z is written in lower case (add SHIFT instead)"
            }
            Self::BadKey => {
                "a shortcut's key must be F1 to F20 (by number), Enter, Backspace, Delete, an \
             arrow, Home, End, Page Up, Page Down, or a character that is neither a control \
             character nor one of AppKit's U+F700 to U+F8FF"
            }
            Self::ShiftedKey => {
                "Shift goes with a letter from a to z, a function key, or a named key but Enter \
             and Backspace (for another character key, write the character Shift types)"
            }
            Self::Reserved => "this platform keeps this shortcut",
            Self::KuiShortcut => {
                "KUI keeps this shortcut for its lists: Command-Down is to open the current \
             row, Control-Command-Up and Control-Command-Down to move it"
            }
            Self::SameChord => "another item already holds this shortcut",
            Self::TooManyCommands => {
                "a bar may hold at most 64 of the app's commands, over all its menus \
             (separators and the built-in items do not count)"
            }
            Self::TooManyRetitled => "a bar may retitle at most 16 items",
        }
    }
}

impl fmt::Display for MenuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "menu {}", self.menu)?;
        if let Some(item) = self.item {
            write!(f, ", item {item}")?;
        }
        write!(f, ": {}", self.rule.message())
    }
}

impl core::error::Error for MenuError {}

/// A bar that keeps the rules, with its index: what a host installs. Only
/// [`CheckedBar::new`] and [`assert_bar`] make one, so a host cannot be
/// handed a bar [`check_bar`] has not passed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckedBar {
    menus: &'static [Menu],
    index: CommandIndex,
}

impl CheckedBar {
    /// [`STANDARD_BAR`], checked: the bar a window has unless its app
    /// declares one.
    pub const STANDARD: Self = assert_bar(STANDARD_BAR);

    /// `bar`, if it keeps the rules; the first rule it breaks if not
    /// ([`check_bar`]).
    pub const fn new(bar: &'static [Menu]) -> Result<Self, MenuError> {
        match check_bar(bar) {
            Ok(index) => Ok(Self { menus: bar, index }),
            Err(error) => Err(error),
        }
    }

    /// Its menus, in order.
    pub const fn menus(&self) -> &'static [Menu] {
        self.menus
    }

    /// Its items by their places.
    pub const fn index(&self) -> &CommandIndex {
        &self.index
    }
}

/// `bar`, checked: in a `const`, a bar that breaks a rule fails the build
/// with the rule's [`message`](MenuRule::message).
///
/// ```
/// use kui_types::{CheckedBar, STANDARD_BAR, assert_bar};
///
/// const BAR: CheckedBar = assert_bar(STANDARD_BAR);
/// assert_eq!(BAR.menus().len(), 3);
/// ```
///
/// ```compile_fail
/// use kui_types::{CheckedBar, Menu, assert_bar};
///
/// // Edit before the app menu.
/// const BAR: CheckedBar = assert_bar(&[Menu::Edit]);
/// ```
///
/// # Panics
///
/// If `bar` breaks a rule (at build time when it runs in a `const`).
pub const fn assert_bar(bar: &'static [Menu]) -> CheckedBar {
    match CheckedBar::new(bar) {
        Ok(checked) => checked,
        Err(error) => panic!("{}", error.rule.message()),
    }
}

/// Check that `bar` keeps the rules a host relies on, and index its items.
///
/// The rules, in the order each menu and then each of its items is checked:
/// the app menu comes first and only once; Edit and Window at most once
/// each; every menu of the app's has a title, and not Edit's or Window's
/// while that menu is in the bar. A separator holds nothing; every other
/// item has a title, a hint (if any) that is not blank, and an id that is
/// not one of KUI's own ([`CommandId::FIRST_RESERVED`]) and that no earlier item
/// has; its shortcut, if any, holds [`Modifiers::PRIMARY`], so the host can
/// offer every chord the bar owns to its menus first; a shortcut's character is not a control
/// character, not a letter from `A` to `Z`, and none of AppKit's
/// private-use key characters (U+F700 to U+F8FF, which [`NamedKey`] names),
/// a function key is F1 to F20 by its number, and a named key is one a
/// menu takes ([`ShortcutKey::Named`]); Shift goes only with a letter from `a`
/// to `z`, a function key or a named key but Enter and Backspace; no item
/// takes one this platform keeps ([`RESERVED_CHORDS`]) or KUI keeps
/// ([`MenuRule::KuiShortcut`]); no two items, the built-in ones of the menus
/// present included, share a shortcut; at most [`CommandIndex::MAX`]
/// of the app's items, and at most [`CommandIndex::MAX_RETITLED`]
/// retitled. The error is the first menu or
/// item, in the bar's order, that breaks a rule, with the first rule it
/// breaks in this order.
///
/// It is a `const fn`, so a bar declared as a constant can be checked as
/// the program builds:
///
/// ```
/// use kui_types::{CommandIndex, STANDARD_BAR, check_bar};
///
/// const INDEX: CommandIndex = match check_bar(STANDARD_BAR) {
///     Ok(index) => index,
///     Err(_) => panic!("the bar breaks a rule"),
/// };
/// assert!(INDEX.commands().is_empty());
/// ```
pub const fn check_bar(bar: &[Menu]) -> Result<CommandIndex, MenuError> {
    if bar.is_empty() {
        return Err(MenuError {
            menu: 0,
            item: None,
            rule: MenuRule::AppMenuFirst,
        });
    }
    let mut index = CommandIndex::EMPTY;
    let mut m = 0;
    while m < bar.len() {
        if let Some(rule) = menu_rule(bar, m) {
            return Err(MenuError {
                menu: m,
                item: None,
                rule,
            });
        }
        let items = bar[m].items();
        let mut i = 0;
        while i < items.len() {
            let item = &items[i];
            let rule = match item_rule(bar, m, i, item) {
                Some(rule) => Some(rule),
                None => index.add(item),
            };
            if let Some(rule) = rule {
                return Err(MenuError {
                    menu: m,
                    item: Some(i),
                    rule,
                });
            }
            i += 1;
        }
        m += 1;
    }
    Ok(index)
}

impl CommandIndex {
    /// Index `item`, and its title when it is retitled; the rule it breaks
    /// if a list is full. A separator has no place.
    const fn add(&mut self, item: &Item) -> Option<MenuRule> {
        let Some(id) = item.id else { return None };
        if self.len as usize == Self::MAX {
            return Some(MenuRule::TooManyCommands);
        }
        self.commands[self.len as usize] = id;
        self.len += 1;
        if item.retitled {
            if self.retitled_len as usize == Self::MAX_RETITLED {
                return Some(MenuRule::TooManyRetitled);
            }
            self.retitled[self.retitled_len as usize] = id;
            self.retitled_len += 1;
        }
        None
    }
}

/// The first rule `bar[m]` itself breaks.
const fn menu_rule(bar: &[Menu], m: usize) -> Option<MenuRule> {
    let menu = &bar[m];
    if matches!(menu, Menu::App(_)) != (m == 0) {
        return Some(MenuRule::AppMenuFirst);
    }
    match *menu {
        Menu::Edit | Menu::Window => {
            let mut n = 0;
            while n < m {
                if bar[n].same_built_in(menu) {
                    return Some(MenuRule::Repeated);
                }
                n += 1;
            }
            None
        }
        Menu::Own { title, .. } => {
            let title = title.source();
            if blank(title) {
                return Some(MenuRule::Untitled);
            }
            let title = trimmed(title);
            let edit = own_words::EDIT.source().as_bytes();
            let edit = title.eq_ignore_ascii_case(edit) && holds(bar, &Menu::Edit);
            let window = own_words::WINDOW.source().as_bytes();
            let window = title.eq_ignore_ascii_case(window) && holds(bar, &Menu::Window);
            if edit || window {
                Some(MenuRule::BuiltInTitle)
            } else {
                None
            }
        }
        Menu::App(_) => None,
    }
}

impl Menu {
    /// Whether `self` and `other` are the same built-in Edit or Window menu.
    const fn same_built_in(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Edit, Self::Edit) | (Self::Window, Self::Window)
        )
    }
}

/// Whether `bar` holds the built-in `menu`.
const fn holds(bar: &[Menu], menu: &Menu) -> bool {
    let mut n = 0;
    while n < bar.len() {
        if bar[n].same_built_in(menu) {
            return true;
        }
        n += 1;
    }
    false
}

/// Whether `text` is empty or only white space, as [`str::trim`] reads it.
const fn blank(text: &str) -> bool {
    trimmed(text).is_empty()
}

/// `text`'s bytes without the white space before and after it, as
/// [`str::trim`] reads white space.
const fn trimmed(text: &str) -> &[u8] {
    let bytes = text.as_bytes();
    let (mut at, mut start, mut end) = (0, bytes.len(), 0);
    while at < bytes.len() {
        let (c, len) = decode(bytes, at);
        if !c.is_whitespace() {
            // `end` is 0 until the first character that is not white space.
            if end == 0 {
                start = at;
            }
            end = at + len;
        }
        at += len;
    }
    if end == 0 {
        return &[];
    }
    bytes.split_at(end).0.split_at(start).1
}

/// The character that starts at byte `at` of the UTF-8 `bytes`, and its
/// length in bytes.
const fn decode(bytes: &[u8], at: usize) -> (char, usize) {
    let first = bytes[at] as u32;
    let (len, mut code) = match first {
        0x00..=0x7F => (1, first),
        0xC0..=0xDF => (2, first & 0x1F),
        0xE0..=0xEF => (3, first & 0x0F),
        _ => (4, first & 0x07),
    };
    let mut i = 1;
    while i < len {
        code = (code << 6) | (bytes[at + i] as u32 & 0x3F);
        i += 1;
    }
    match char::from_u32(code) {
        Some(c) => (c, len),
        None => (char::REPLACEMENT_CHARACTER, len),
    }
}

/// What an earlier item is looked for by.
#[derive(Clone, Copy)]
enum Probe {
    /// An item with this id.
    Id(CommandId),
    /// An item holding this chord.
    Chord(Shortcut),
}

/// Whether an item before the `i`th of `bar[m]`, in the bar's order,
/// matches `probe`.
const fn earlier(bar: &[Menu], m: usize, i: usize, probe: Probe) -> bool {
    let mut n = 0;
    while n <= m {
        let items = bar[n].items();
        let end = if n == m { i } else { items.len() };
        let mut j = 0;
        while j < end {
            let found = match (probe, items[j].id, items[j].shortcut) {
                (Probe::Id(id), Some(other), _) => other.0 == id.0,
                (Probe::Chord(chord), _, Some(other)) => other.same(chord),
                _ => false,
            };
            if found {
                return true;
            }
            j += 1;
        }
        n += 1;
    }
    false
}

/// Whether `chords` holds `chord`.
const fn listed(chords: &[Shortcut], chord: Shortcut) -> bool {
    let mut n = 0;
    while n < chords.len() {
        if chords[n].same(chord) {
            return true;
        }
        n += 1;
    }
    false
}

/// The first rule `item`, the `i`th of `bar[m]`, breaks.
const fn item_rule(bar: &[Menu], m: usize, i: usize, item: &Item) -> Option<MenuRule> {
    let Some(id) = item.id else {
        let holds = item.shortcut.is_some() || item.retitled || item.hint.is_some();
        return if holds {
            Some(MenuRule::SeparatorHolds)
        } else {
            None
        };
    };
    if blank(item.title.source()) {
        return Some(MenuRule::Untitled);
    }
    if let Some(hint) = item.hint
        && blank(hint)
    {
        return Some(MenuRule::Untitled);
    }
    if id.0 >= CommandId::FIRST_RESERVED {
        return Some(MenuRule::ReservedNumber);
    }
    if earlier(bar, m, i, Probe::Id(id)) {
        return Some(MenuRule::SameId);
    }
    let Some(shortcut) = item.shortcut else {
        return None;
    };
    if !shortcut.modifiers.contains(Modifiers::PRIMARY) {
        return Some(MenuRule::NoPrimary);
    }
    match shortcut.key {
        ShortcutKey::Char(c) if c.is_ascii_uppercase() => return Some(MenuRule::UpperCase),
        ShortcutKey::Char(c) if is_control(c) || is_appkit_key(c) => return Some(MenuRule::BadKey),
        ShortcutKey::Function(0 | 21..) => return Some(MenuRule::BadKey),
        ShortcutKey::Named(key) if menu_key(key).is_none() => return Some(MenuRule::BadKey),
        _ => {}
    }
    if shortcut.modifiers.contains(Modifiers::SHIFT) && !takes_shift(shortcut.key) {
        return Some(MenuRule::ShiftedKey);
    }
    if listed(RESERVED_CHORDS, shortcut) {
        return Some(MenuRule::Reserved);
    }
    if listed(KUI_CHORDS, shortcut) {
        return Some(MenuRule::KuiShortcut);
    }
    let mut n = 0;
    while n < bar.len() {
        if listed(bar[n].built_in_chords(), shortcut) {
            return Some(MenuRule::SameChord);
        }
        n += 1;
    }
    if earlier(bar, m, i, Probe::Chord(shortcut)) {
        Some(MenuRule::SameChord)
    } else {
        None
    }
}

/// Whether a bar may hold `key` with Shift: whether AppKit tells it from
/// `key` alone. It leaves Shift out when it matches a character key or
/// Enter, and keeps it for a key it marks as a function key (the other
/// named keys and F1 to F20); a letter from `a` to `z` with Shift is
/// spelled in upper case. Backspace is refused too, though AppKit keeps
/// Shift for a typed Delete key headless (kui-host's `tests/menu_bar.rs`),
/// until a window shows Shift-Cmd-Delete reaching its own item.
const fn takes_shift(key: ShortcutKey) -> bool {
    match key {
        ShortcutKey::Char(c) => c.is_ascii_lowercase(),
        ShortcutKey::Function(_) => true,
        // Decided with the key ([`menu_key`]); a bar refuses a key a menu
        // does not take before this.
        ShortcutKey::Named(key) => matches!(menu_key(key), Some(true)),
    }
}

/// Whether a menu item's shortcut can name `key` ([`ShortcutKey::Named`]),
/// and if so whether with Shift: `Some(takes_shift)` for a key AppKit
/// spells as a key equivalent, as kui-host does ([`takes_shift`] says why
/// Enter and Backspace go without Shift), `None` for another. A function
/// key goes by its number ([`ShortcutKey::Function`]), so a chord has one
/// spelling and two items cannot hold it under two.
const fn menu_key(key: NamedKey) -> Option<bool> {
    // Every key by name, so a key added later is decided here, and its
    // Shift with it.
    match key {
        NamedKey::Enter | NamedKey::Backspace => Some(false),
        NamedKey::Delete
        | NamedKey::ArrowLeft
        | NamedKey::ArrowRight
        | NamedKey::ArrowUp
        | NamedKey::ArrowDown
        | NamedKey::Home
        | NamedKey::End
        | NamedKey::PageUp
        | NamedKey::PageDown => Some(true),
        NamedKey::Alt
        | NamedKey::CapsLock
        | NamedKey::Control
        | NamedKey::Shift
        | NamedKey::Super
        | NamedKey::Tab
        | NamedKey::Space
        | NamedKey::Insert
        | NamedKey::Escape
        | NamedKey::F1
        | NamedKey::F2
        | NamedKey::F3
        | NamedKey::F4
        | NamedKey::F5
        | NamedKey::F6
        | NamedKey::F7
        | NamedKey::F8
        | NamedKey::F9
        | NamedKey::F10
        | NamedKey::F11
        | NamedKey::F12
        | NamedKey::F13
        | NamedKey::F14
        | NamedKey::F15
        | NamedKey::F16
        | NamedKey::F17
        | NamedKey::F18
        | NamedKey::F19
        | NamedKey::F20
        | NamedKey::NumLock
        | NamedKey::ScrollLock
        | NamedKey::PrintScreen
        | NamedKey::Pause
        | NamedKey::ContextMenu => None,
    }
}

/// Whether `c` is a control character, as [`char::is_control`] reads it
/// (Unicode's `Cc`).
const fn is_control(c: char) -> bool {
    matches!(c, '\0'..='\u{1F}' | '\u{7F}'..='\u{9F}')
}

/// Whether `c` is one of the private-use characters AppKit spells its
/// function, arrow and editing keys with.
const fn is_appkit_key(c: char) -> bool {
    matches!(c, '\u{F700}'..='\u{F8FF}')
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: Modifiers = Modifiers::PRIMARY;
    const SETTINGS: CommandId = CommandId(1);
    const GRID: CommandId = CommandId(2);
    const REFRESH: CommandId = CommandId(3);

    /// A bar as an app declares it.
    const APP_BAR: &[Menu] = &[
        Menu::app(&[Item::new(plain("Settings…"), SETTINGS).key(',', PRIMARY)]),
        Menu::Edit,
        Menu::new(
            plain("View"),
            &[
                Item::new(plain("Show Grid"), GRID).key('g', PRIMARY.with(Modifiers::SHIFT)),
                Item::SEPARATOR,
                Item::new(plain("Refresh All"), REFRESH).function(6, PRIMARY),
            ],
        ),
        Menu::Window,
    ];

    /// `bar`'s error, which must be the `rule` at `menu`, `item`.
    fn refused(bar: &[Menu], menu: usize, item: Option<usize>, rule: MenuRule) {
        assert_eq!(
            check_bar(bar),
            Err(MenuError { menu, item, rule }),
            "{bar:?}"
        );
    }

    #[test]
    fn a_command_is_four_bytes() {
        assert_eq!(size_of::<Command>(), 4);
        assert_eq!(size_of::<CommandId>(), 2);
    }

    #[test]
    fn modifiers_combine() {
        let both = PRIMARY | Modifiers::SHIFT;
        assert_eq!(both, PRIMARY.with(Modifiers::SHIFT));
        assert!(both.contains(PRIMARY) && both.contains(Modifiers::SHIFT));
        assert!(!both.contains(Modifiers::ALT));
        assert!(
            !PRIMARY.contains(both),
            "the control: a subset is not the set"
        );
        assert_eq!(both.bits(), 0b11);
        assert_eq!(both.without(Modifiers::SHIFT), PRIMARY);
        assert_eq!(PRIMARY.without(Modifiers::SHIFT), PRIMARY, "not held");
        assert_eq!(Modifiers::default(), Modifiers::NONE);
    }

    #[test]
    fn the_standard_bar_and_an_app_s_bar_pass() {
        assert_eq!(check_bar(STANDARD_BAR), Ok(CommandIndex::EMPTY));
        let index = check_bar(APP_BAR).expect("the app's bar keeps the rules");
        assert_eq!(index.commands(), &[SETTINGS, GRID, REFRESH]);
        assert_eq!(index.bit(SETTINGS), Some(0), "the app menu's too");
        assert_eq!(index.bit(GRID), Some(1));
        assert_eq!(index.bit(REFRESH), Some(2), "a separator has no place");
        assert_eq!(index.bit(CommandId(0)), None, "no item of the bar");
        assert_eq!(CommandIndex::default(), CommandIndex::EMPTY);
        // In a const: the bar checked, and its bits named, as it builds.
        const BAR: CheckedBar = assert_bar(APP_BAR);
        const REFRESH_BIT: Option<u32> = BAR.index().bit(REFRESH);
        assert_eq!(REFRESH_BIT, Some(2));
        assert_eq!(BAR.menus(), APP_BAR);
        assert_eq!(CheckedBar::new(APP_BAR), Ok(BAR));
        assert_eq!(*BAR.index(), index);
        // The bar a window has by default.
        assert_eq!(CheckedBar::STANDARD.menus(), STANDARD_BAR);
        assert_eq!(*CheckedBar::STANDARD.index(), CommandIndex::EMPTY);
    }

    /// A hint is shown, never pressed: it rides on the item beside its
    /// title, two items may show the same one, with a shortcut or without,
    /// a separator holds none, and a blank one is refused as a blank title
    /// is.
    #[test]
    fn a_hint_is_for_display_only() {
        let bold = Item::new(plain("Bold"), CommandId(10)).hint("B");
        assert_eq!(bold.hint_text(), Some("B"));
        assert_eq!(bold.title(), plain("Bold"), "the title stays its own");
        assert_eq!(bold.shortcut(), None, "a hint is no shortcut");
        assert_eq!(Item::new(plain("Blur"), CommandId(11)).hint_text(), None);
        let shown: &'static [Item] = const {
            &[
                Item::new(plain("Bold"), CommandId(10)).hint("B"),
                Item::new(plain("Bold More"), CommandId(11))
                    .hint("B")
                    .key('b', PRIMARY),
            ]
        };
        assert!(
            check_bar(&[Menu::app(shown)]).is_ok(),
            "the same hint twice"
        );
        refused(
            &[Menu::app(const { &[Item::SEPARATOR.hint("B")] })],
            0,
            Some(0),
            MenuRule::SeparatorHolds,
        );
        for blank in ["", " \u{3000}"] {
            let items: &'static [Item] = Box::leak(Box::new([bold.hint(blank)]));
            refused(&[Menu::app(items)], 0, Some(0), MenuRule::Untitled);
        }
    }

    #[test]
    fn a_bar_that_breaks_a_rule_is_not_checked() {
        let error = CheckedBar::new(&[Menu::Edit]).expect_err("Edit first");
        assert_eq!(error.rule, MenuRule::AppMenuFirst);
        let payload =
            std::panic::catch_unwind(|| assert_bar(&[Menu::Edit])).expect_err("it panics");
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or_default();
        assert_eq!(message, MenuRule::AppMenuFirst.message());
        assert_eq!(error.to_string(), format!("menu 0: {message}"));
    }

    #[test]
    fn the_app_menu_comes_first_and_once() {
        refused(&[Menu::Edit], 0, None, MenuRule::AppMenuFirst);
        refused(&[], 0, None, MenuRule::AppMenuFirst);
        refused(
            &[Menu::app(&[]), Menu::app(&[])],
            1,
            None,
            MenuRule::AppMenuFirst,
        );
        refused(
            &[Menu::app(&[]), Menu::Window, Menu::Edit, Menu::Window],
            3,
            None,
            MenuRule::Repeated,
        );
        refused(
            &[Menu::app(&[]), Menu::Edit, Menu::Window, Menu::Edit],
            3,
            None,
            MenuRule::Repeated,
        );
        assert!(
            check_bar(&[Menu::app(&[])]).is_ok(),
            "Edit and Window are optional"
        );
    }

    #[test]
    fn titles_and_separators() {
        refused(
            &[Menu::app(&[]), Menu::new(plain(""), &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(const { &[Item::new(plain(""), SETTINGS)] })],
            0,
            Some(0),
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(&[]), Menu::new(plain("  "), &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(const { &[Item::new(plain(" "), SETTINGS)] })],
            0,
            Some(0),
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(const { &[Item::SEPARATOR.key('k', PRIMARY)] })],
            0,
            Some(0),
            MenuRule::SeparatorHolds,
        );
        assert!(check_bar(&[Menu::app(&[Item::SEPARATOR, Item::SEPARATOR])]).is_ok());
        // White space beyond ASCII is blank too; letters beyond it are not.
        refused(
            &[Menu::app(&[]), Menu::new(plain("\u{3000}\u{A0}"), &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("Réglages"), &[])]).is_ok());
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("\u{3000}表示"), &[])]).is_ok());
    }

    #[test]
    fn an_app_s_menu_may_not_take_a_built_in_menu_s_title() {
        for (title, built_in) in [
            ("Edit", Menu::Edit),
            ("edit", Menu::Edit),
            (" Edit ", Menu::Edit),
            // White space beyond ASCII is trimmed as `blank` reads it.
            ("\u{A0}Edit\u{3000}", Menu::Edit),
            ("\u{B}Window", Menu::Window),
            ("Window", Menu::Window),
            ("WINDOW", Menu::Window),
        ] {
            let mine = Menu::new(plain(title), &[]);
            refused(
                &[Menu::app(&[]), built_in, mine],
                2,
                None,
                MenuRule::BuiltInTitle,
            );
            refused(
                &[Menu::app(&[]), mine, built_in],
                1,
                None,
                MenuRule::BuiltInTitle,
            );
            assert!(
                check_bar(&[Menu::app(&[]), mine]).is_ok(),
                "the control: free without {built_in:?}"
            );
        }
        // The other built-in menu's presence does not matter.
        assert!(check_bar(&[Menu::app(&[]), Menu::Window, Menu::new(plain("Edit"), &[])]).is_ok());
        assert!(check_bar(&[Menu::app(&[]), Menu::Edit, Menu::new(plain("Editor"), &[])]).is_ok());
        // A character of four bytes is not white space: not blank, not Edit.
        assert!(
            check_bar(&[
                Menu::app(&[]),
                Menu::Edit,
                Menu::new(plain("\u{1F4C8}Edit"), &[])
            ])
            .is_ok()
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("\u{3000}\u{1F4C8}"), &[])]).is_ok());
        const {
            assert!(
                !blank("\u{3000}\u{1F4C8}\u{3000}"),
                "four bytes decoded in a const"
            )
        };
        assert_eq!(
            trimmed("\u{3000}\u{1F4C8} x\u{A0}"),
            "\u{1F4C8} x".as_bytes()
        );
        assert_eq!(trimmed(" \u{3000} "), b"");
    }

    #[test]
    fn named_keys_are_keys_of_their_own() {
        let keys = [
            ShortcutKey::Named(NamedKey::Enter),
            ShortcutKey::Named(NamedKey::Backspace),
            ShortcutKey::Named(NamedKey::PageDown),
            ShortcutKey::Char('r'),
            ShortcutKey::Function(5),
        ];
        // `same` is `==`, for keys and for chords.
        for a in keys {
            for b in keys {
                assert_eq!(a.same(b), a == b, "{a:?} {b:?}");
                let (x, y) = (Shortcut::new(a, PRIMARY), Shortcut::new(b, PRIMARY));
                assert_eq!(x.same(y), x == y);
            }
            let shifted = Shortcut::new(a, PRIMARY | Modifiers::SHIFT);
            assert!(
                !Shortcut::new(a, PRIMARY).same(shifted),
                "the modifiers count"
            );
        }
        let item = Item::new(plain("Send"), CommandId(10));
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        assert!(check_bar(&one(item.named(NamedKey::Enter, PRIMARY))).is_ok());
        refused(
            &one(item.named(NamedKey::Enter, Modifiers::SHIFT)),
            0,
            Some(0),
            MenuRule::NoPrimary,
        );
        let twice: &'static [Item] = const {
            &[
                Item::new(plain("Send"), CommandId(10)).named(NamedKey::Enter, PRIMARY),
                Item::new(plain("Post"), CommandId(11)).named(NamedKey::Enter, PRIMARY),
            ]
        };
        refused(&[Menu::app(twice)], 0, Some(1), MenuRule::SameChord);
        // Enter the key and the carriage return as a character are two
        // things: the character is refused.
        refused(&one(item.key('\r', PRIMARY)), 0, Some(0), MenuRule::BadKey);
        // Every key by name: alone (Down with Option, as KUI's lists keep it
        // alone), with Shift where it takes Shift, and all in one bar, each
        // a chord of its own.
        let all = [
            (NamedKey::Enter, false),
            (NamedKey::Backspace, false),
            (NamedKey::Delete, true),
            (NamedKey::ArrowLeft, true),
            (NamedKey::ArrowRight, true),
            (NamedKey::ArrowUp, true),
            (NamedKey::ArrowDown, true),
            (NamedKey::Home, true),
            (NamedKey::End, true),
            (NamedKey::PageUp, true),
            (NamedKey::PageDown, true),
        ];
        let shifted = PRIMARY | Modifiers::SHIFT;
        let alone = |key| match key {
            NamedKey::ArrowDown => PRIMARY | Modifiers::ALT,
            _ => PRIMARY,
        };
        let mut each = Vec::new();
        for (n, (key, takes)) in all.into_iter().enumerate() {
            assert!(
                check_bar(&one(item.named(key, alone(key)))).is_ok(),
                "{key:?}"
            );
            let with_shift = check_bar(&one(item.named(key, shifted)));
            if takes {
                assert!(with_shift.is_ok(), "{key:?} with Shift");
            } else {
                refused(
                    &one(item.named(key, shifted)),
                    0,
                    Some(0),
                    MenuRule::ShiftedKey,
                );
            }
            let id = |k: usize| CommandId(u16::try_from(k).expect("a few ids"));
            each.push(Item::new(plain("Key"), id(2 * n)).named(key, alone(key)));
            if takes {
                each.push(Item::new(plain("Key"), id(2 * n + 1)).named(key, shifted));
            }
        }
        let each: &'static [Item] = Box::leak(each.into_boxed_slice());
        assert!(
            check_bar(&[Menu::app(each)]).is_ok(),
            "no two named chords are one"
        );
    }

    /// A bar declared as a constant is checked as the program builds.
    #[test]
    fn a_bar_is_checked_in_a_const() {
        const INDEX: CommandIndex = match check_bar(APP_BAR) {
            Ok(index) => index,
            Err(_) => panic!("the app's bar keeps the rules"),
        };
        const BROKEN: Option<MenuError> = match check_bar(&[Menu::Edit]) {
            Ok(_) => None,
            Err(error) => Some(error),
        };
        assert_eq!(Ok(INDEX), check_bar(APP_BAR));
        assert_eq!(INDEX.commands(), &[SETTINGS, GRID, REFRESH]);
        assert_eq!(BROKEN.map(|error| error.rule), Some(MenuRule::AppMenuFirst));
    }

    /// A bar takes only the named keys a menu spells (Enter, Backspace,
    /// Delete, the arrows, Home, End, Page Up and Page Down, each taken in
    /// `named_keys_are_keys_of_their_own`): every other key the one
    /// `NamedKey` names is refused, and a function key by its name too, as
    /// it goes by its number.
    #[test]
    fn a_bar_refuses_a_named_key_a_menu_does_not_take() {
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        let item = Item::new(plain("Act"), CommandId(10));
        for key in [
            NamedKey::Alt,
            NamedKey::CapsLock,
            NamedKey::Control,
            NamedKey::Shift,
            NamedKey::Super,
            NamedKey::Tab,
            NamedKey::Space,
            NamedKey::Insert,
            NamedKey::Escape,
            NamedKey::NumLock,
            NamedKey::ScrollLock,
            NamedKey::PrintScreen,
            NamedKey::Pause,
            NamedKey::ContextMenu,
        ]
        .into_iter()
        .chain(NamedKey::FUNCTION)
        {
            refused(&one(item.named(key, PRIMARY)), 0, Some(0), MenuRule::BadKey);
        }
        // The control: the same function keys by their numbers, but F5,
        // whose Cmd chord the platform keeps.
        for n in (1..=20).filter(|&n| n != 5) {
            assert!(check_bar(&one(item.function(n, PRIMARY))).is_ok(), "F{n}");
        }
    }

    /// A shortcut's key names the key a key event names: a function key's
    /// number its F-name, a named key itself, the space character Space,
    /// another character nothing.
    #[test]
    fn a_shortcut_key_names_its_key_as_a_key_event_does() {
        for (n, key) in (1..=20).zip(NamedKey::FUNCTION) {
            assert_eq!(ShortcutKey::Function(n).named_key(), Some(key));
        }
        assert_eq!(ShortcutKey::Function(13).named_key(), Some(NamedKey::F13));
        assert_eq!(ShortcutKey::Function(0).named_key(), None, "no F0");
        assert_eq!(ShortcutKey::Function(21).named_key(), None, "past F20");
        let home = ShortcutKey::Named(NamedKey::Home);
        assert_eq!(home.named_key(), Some(NamedKey::Home));
        assert_eq!(ShortcutKey::Char(' ').named_key(), Some(NamedKey::Space));
        assert_eq!(ShortcutKey::Char('r').named_key(), None);
    }

    #[test]
    fn a_shortcut_holds_primary_and_a_lower_case_key() {
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        let item = Item::new(plain("Refresh"), SETTINGS);
        refused(
            &one(item.function(5, Modifiers::NONE)),
            0,
            Some(0),
            MenuRule::NoPrimary,
        );
        refused(
            &one(item.key('r', Modifiers::SHIFT)),
            0,
            Some(0),
            MenuRule::NoPrimary,
        );
        refused(
            &one(item.key('R', PRIMARY)),
            0,
            Some(0),
            MenuRule::UpperCase,
        );
        refused(
            &one(item.key('A', PRIMARY)),
            0,
            Some(0),
            MenuRule::UpperCase,
        );
        refused(
            &one(item.key('Z', PRIMARY)),
            0,
            Some(0),
            MenuRule::UpperCase,
        );
        // Control characters, as `char::is_control` reads them (Unicode's
        // Cc): both ends of C0, DEL (AppKit's NSDeleteCharacter) and both
        // ends of C1.
        for control in ['\t', '\0', '\u{1F}', '\u{7F}', '\u{80}', '\u{9F}'] {
            assert!(control.is_control());
            refused(
                &one(item.key(control, PRIMARY)),
                0,
                Some(0),
                MenuRule::BadKey,
            );
        }
        // AppKit's own spelling of F1, and the block's two ends.
        for appkit in ['\u{F704}', '\u{F700}', '\u{F8FF}'] {
            refused(
                &one(item.key(appkit, PRIMARY)),
                0,
                Some(0),
                MenuRule::BadKey,
            );
        }
        refused(
            &one(item.function(0, PRIMARY)),
            0,
            Some(0),
            MenuRule::BadKey,
        );
        for past in [21, 22, u8::MAX] {
            refused(
                &one(item.function(past, PRIMARY)),
                0,
                Some(0),
                MenuRule::BadKey,
            );
        }
        // Shift only where AppKit can tell it apart.
        let shifted = PRIMARY | Modifiers::SHIFT;
        for bad in [
            item.key('/', shifted),
            item.key('1', shifted),
            item.key('é', shifted),
            item.key(' ', shifted),
            item.named(NamedKey::Enter, shifted),
            item.named(NamedKey::Backspace, shifted),
        ] {
            refused(&one(bad), 0, Some(0), MenuRule::ShiftedKey);
        }
        for good in [
            item.key('r', PRIMARY),
            item.key('r', shifted),
            item.key('!', PRIMARY),
            // Upper case past ASCII is the character Shift types, as '!'
            // is, and the letters' neighbours are plain characters.
            item.key('É', PRIMARY),
            item.key('@', PRIMARY),
            item.key('[', PRIMARY),
            item.function(5, shifted),
            item.named(NamedKey::ArrowLeft, shifted),
            item.named(NamedKey::Delete, shifted),
            item.key('1', PRIMARY),
            item.key('é', PRIMARY),
            item.key('\u{F6FF}', PRIMARY),
            item.key('\u{F900}', PRIMARY),
            item.function(1, PRIMARY),
            item.function(20, PRIMARY | Modifiers::ALT),
        ] {
            assert!(check_bar(&one(good)).is_ok(), "{good:?}");
        }
        // Cmd-? is the Help menu's on macOS.
        #[cfg(target_os = "macos")]
        refused(&one(item.key('?', PRIMARY)), 0, Some(0), MenuRule::Reserved);
    }

    #[test]
    fn no_two_items_share_a_shortcut_or_an_id() {
        let mine: &'static [Item] = const {
            &[
                Item::new(plain("Bold"), CommandId(10)).key('b', PRIMARY),
                Item::new(plain("Blur"), CommandId(11)).key('b', PRIMARY),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Format"), mine)],
            1,
            Some(1),
            MenuRule::SameChord,
        );
        let ids: &'static [Item] = const {
            &[
                Item::new(plain("Bold"), CommandId(10)),
                Item::new(plain("Blur"), CommandId(10)),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Format"), ids)],
            1,
            Some(1),
            MenuRule::SameId,
        );
        // Across menus too.
        refused(
            &[
                Menu::app(const { &[Item::new(plain("Settings…"), SETTINGS)] }),
                Menu::new(
                    plain("Format"),
                    const { &[Item::new(plain("Bold"), SETTINGS)] },
                ),
            ],
            1,
            Some(0),
            MenuRule::SameId,
        );
        // A chord across menus.
        refused(
            &[
                Menu::app(const { &[Item::new(plain("Bold"), CommandId(10)).key('b', PRIMARY)] }),
                Menu::new(
                    plain("Format"),
                    const { &[Item::new(plain("Blur"), CommandId(11)).key('b', PRIMARY)] },
                ),
            ],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        // Function keys: the same key twice is one chord; F6 and '6' are
        // two, and so are F6 and F7.
        let f6: &'static [Item] = const {
            &[
                Item::new(plain("Refresh"), CommandId(10)).function(6, PRIMARY),
                Item::new(plain("Reload"), CommandId(11)).function(6, PRIMARY),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("View"), f6)],
            1,
            Some(1),
            MenuRule::SameChord,
        );
        let six: &'static [Item] = const {
            &[
                Item::new(plain("Refresh"), CommandId(10)).function(6, PRIMARY),
                Item::new(plain("Sixth"), CommandId(11)).key('6', PRIMARY),
                Item::new(plain("Reload"), CommandId(12)).function(7, PRIMARY),
            ]
        };
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("View"), six)]).is_ok());
        // The controls: Shift, Option and Control each make another chord.
        let held: &'static [Item] = const {
            &[
                Item::new(plain("Bold"), CommandId(10)).key('b', PRIMARY),
                Item::new(plain("Blur"), CommandId(11)).key('b', PRIMARY.with(Modifiers::SHIFT)),
                Item::new(plain("Border"), CommandId(12)).key('b', PRIMARY.with(Modifiers::ALT)),
                Item::new(plain("Bullets"), CommandId(13)).key('b', PRIMARY.with(Modifiers::META)),
            ]
        };
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("Format"), held)]).is_ok());
    }

    /// The command numbers from 0xFF00 are kept, Back and Forward among
    /// them, and so are the chords of KUI's lists, on every platform; their
    /// neighbours are the app's.
    #[test]
    fn kui_keeps_its_own_numbers_and_chords() {
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        for kept in [
            CommandId(0xFF00),
            CommandId(0xFFF0),
            CommandId::BACK,
            CommandId::FORWARD,
        ] {
            let item = Item::new(plain("Mine"), kept);
            refused(&one(item), 0, Some(0), MenuRule::ReservedNumber);
        }
        assert_eq!(CommandId::BACK, CommandId(0xFFFE), "saved by its number");
        assert_eq!(CommandId::FORWARD, CommandId(0xFFFF));
        let last = Item::new(plain("Mine"), CommandId(0xFEFF));
        assert!(check_bar(&one(last)).is_ok(), "the app's last number");
        let item = Item::new(plain("Mine"), CommandId(10));
        let control = PRIMARY.with(Modifiers::META);
        let (up, down) = (NamedKey::ArrowUp, NamedKey::ArrowDown);
        for (key, modifiers) in [(down, PRIMARY), (up, control), (down, control)] {
            let kept = item.named(key, modifiers);
            refused(&one(kept), 0, Some(0), MenuRule::KuiShortcut);
        }
        for free in [
            item.named(up, PRIMARY),
            item.named(down, PRIMARY.with(Modifiers::SHIFT)),
            item.named(down, PRIMARY.with(Modifiers::ALT)),
            item.named(down, control.with(Modifiers::SHIFT)),
            item.named(NamedKey::ArrowLeft, control),
            // A focused text keeps it; an item may hold it.
            item.named(NamedKey::Enter, PRIMARY),
        ] {
            assert!(check_bar(&one(free)).is_ok(), "{free:?}");
        }
    }

    /// Every built-in item's chord, by its menu.
    const BUILT_IN: [(Menu, char, Modifiers); 11] = [
        (Menu::app(&[]), 'h', PRIMARY),
        (Menu::app(&[]), 'h', PRIMARY.with(Modifiers::ALT)),
        (Menu::app(&[]), 'q', PRIMARY),
        (Menu::Edit, 'z', PRIMARY),
        (Menu::Edit, 'z', PRIMARY.with(Modifiers::SHIFT)),
        (Menu::Edit, 'x', PRIMARY),
        (Menu::Edit, 'c', PRIMARY),
        (Menu::Edit, 'v', PRIMARY),
        (Menu::Edit, 'a', PRIMARY),
        (Menu::Window, 'm', PRIMARY),
        (Menu::Window, 'w', PRIMARY),
    ];

    #[test]
    fn every_built_in_chord_is_taken_where_its_menu_is() {
        for (menu, c, modifiers) in BUILT_IN {
            let items: &'static [Item] =
                Box::leak(Box::new([
                    Item::new(plain("Mine"), CommandId(10)).key(c, modifiers)
                ]));
            let mine = Menu::new(plain("Mine"), items);
            let bar: Vec<Menu> = match menu {
                Menu::App(_) => vec![Menu::app(&[]), mine],
                _ => vec![Menu::app(&[]), menu, mine],
            };
            refused(&bar, bar.len() - 1, Some(0), MenuRule::SameChord);
            if !matches!(menu, Menu::App(_)) {
                assert!(
                    check_bar(&[Menu::app(&[]), mine]).is_ok(),
                    "the control: free without {menu:?}"
                );
            }
        }
        // Exactly these: each menu lists its own, and nothing else.
        for menu in [Menu::app(&[]), Menu::Edit, Menu::Window] {
            let listed: Vec<Shortcut> = BUILT_IN
                .iter()
                .filter(|(of, ..)| *of == menu)
                .map(|&(_, c, modifiers)| Shortcut::char(c, modifiers))
                .collect();
            assert_eq!(menu.built_in_chords(), listed.as_slice(), "{menu:?}");
        }
        assert!(Menu::new(plain("Mine"), &[]).built_in_chords().is_empty());
    }

    #[test]
    fn the_first_error_in_the_bar_s_order_is_reported() {
        let two_bad: &'static [Item] = const {
            &[
                Item::new(plain("Fine"), CommandId(10)),
                Item::new(plain(""), CommandId(11)),
                Item::new(plain("Loose"), CommandId(12)).key('l', Modifiers::NONE),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Two"), two_bad)],
            1,
            Some(1),
            MenuRule::Untitled,
        );
        // A bad item in menu 1 before a bad menu 2.
        refused(
            &[
                Menu::app(&[]),
                Menu::new(plain("Two"), two_bad),
                Menu::new(plain(""), &[]),
            ],
            1,
            Some(1),
            MenuRule::Untitled,
        );
        // Within an item, the id is checked before the shortcut.
        let both: &'static [Item] = const {
            &[
                Item::new(plain("Bold"), CommandId(10)),
                Item::new(plain("Blur"), CommandId(10)).key('s', Modifiers::NONE),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Format"), both)],
            1,
            Some(1),
            MenuRule::SameId,
        );
        // A reserved chord two items hold is reported as reserved, at the
        // first (macOS's Cmd-period).
        #[cfg(target_os = "macos")]
        let reserved: &'static [Item] = const {
            &[
                Item::new(plain("Stop"), CommandId(10)).key('.', PRIMARY),
                Item::new(plain("Halt"), CommandId(11)).key('.', PRIMARY),
            ]
        };
        #[cfg(target_os = "macos")]
        refused(
            &[Menu::app(&[]), Menu::new(plain("Format"), reserved)],
            1,
            Some(0),
            MenuRule::Reserved,
        );
    }

    #[test]
    fn a_built_in_menu_s_chords_are_taken_only_when_it_is_there() {
        let copy: &'static [Item] =
            const { &[Item::new(plain("Copy Rows"), CommandId(10)).key('c', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::Edit, Menu::new(plain("Rows"), copy)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        // Placed before Edit, still refused: the chord is Edit's.
        refused(
            &[Menu::app(&[]), Menu::new(plain("Rows"), copy), Menu::Edit],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("Rows"), copy)]).is_ok());
        let redo: &'static [Item] = const {
            &[Item::new(plain("Again"), CommandId(10)).key('z', PRIMARY.with(Modifiers::SHIFT))]
        };
        refused(
            &[Menu::app(&[]), Menu::Edit, Menu::new(plain("Do"), redo)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        let quit: &'static [Item] =
            const { &[Item::new(plain("Leave"), CommandId(10)).key('q', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Go"), quit)],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        let close: &'static [Item] =
            const { &[Item::new(plain("Shut"), CommandId(10)).key('w', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::Window, Menu::new(plain("Go"), close)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new(plain("Go"), close)]).is_ok());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn the_platform_s_chords_are_reserved() {
        let item = Item::new(plain("Mine"), CommandId(10));
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        let (shift, alt, control) = (
            PRIMARY.with(Modifiers::SHIFT),
            PRIMARY.with(Modifiers::ALT),
            PRIMARY.with(Modifiers::META),
        );
        // Each as an app would write it.
        let platform = [
            item.key('.', PRIMARY),
            item.key('f', control),
            item.key(' ', control),
            item.key(' ', PRIMARY),
            item.key(' ', alt),
            item.key('q', control),
            item.key('q', shift),
            item.key('q', shift.with(Modifiers::ALT)),
            item.key('`', PRIMARY),
            item.key('`', alt),
            // VoiceOver, and the accessibility shortcuts.
            item.function(5, PRIMARY),
            item.function(5, alt),
            // The Dock.
            item.key('d', alt),
            // The screenshots: Shift-Cmd-3, 4 and 5 and Control-Shift-Cmd-3
            // and 4 on a US layout.
            item.key('#', PRIMARY),
            item.key('$', PRIMARY),
            item.key('%', PRIMARY),
            item.key('#', control),
            item.key('$', control),
            item.key('?', PRIMARY),
        ];
        for mine in platform {
            refused(&one(mine), 0, Some(0), MenuRule::Reserved);
        }
        // Exactly these.
        let chords: Vec<Shortcut> = platform
            .iter()
            .map(|item| item.shortcut.expect("a chord"))
            .collect();
        assert_eq!(RESERVED_CHORDS, chords.as_slice());
        // The controls: their neighbours are the app's.
        for free in [
            item.key('f', PRIMARY),
            item.key('d', PRIMARY),
            item.key('3', PRIMARY),
            item.key('$', alt),
            item.key('%', control),
            item.key('q', alt),
            item.function(5, shift),
            item.function(6, PRIMARY),
            item.function(6, alt),
        ] {
            assert!(check_bar(&one(free)).is_ok(), "{free:?}");
        }
    }

    /// `N` items with ids from `first`; with `lines`, every second one is a
    /// separator.
    const fn many<const N: usize>(first: u16, lines: bool) -> [Item; N] {
        let mut items = [Item::SEPARATOR; N];
        let (mut i, mut id) = (0, first);
        while i < N {
            items[i] = Item::new(plain("Item"), CommandId(id));
            (i, id) = (i + if lines { 2 } else { 1 }, id + 1);
        }
        items
    }

    /// A bar holds 64 items, each with a bit of its own, in the bar's
    /// order and across its menus; separators do not count. A 65th is
    /// refused where it stands, in one menu or in the next.
    #[test]
    fn at_most_sixty_four_items_each_with_its_own_bit() {
        const FULL: [Item; 64] = many(100, false);
        const LINED: [Item; 128] = many(100, true);
        const MORE: [Item; 40] = many(300, false);
        const REST: [Item; 24] = many(400, false);
        let index = check_bar(&[Menu::app(&[]), Menu::new(plain("Full"), &FULL)]).expect("64 fit");
        for (bit, id) in (0..64).zip(100..) {
            assert_eq!(index.bit(CommandId(id)), Some(bit), "{id}");
        }
        assert_eq!(index.commands().len(), CommandIndex::MAX);
        let lined = check_bar(&[Menu::app(&[]), Menu::new(plain("Lined"), &LINED)]);
        assert_eq!(lined, Ok(index), "separators have no place");
        let two =
            check_bar(&[Menu::app(&MORE), Menu::new(plain("Rest"), &REST)]).expect("40 and 24");
        assert_eq!(two.bit(CommandId(339)), Some(39), "the app menu's last");
        assert_eq!(two.bit(CommandId(400)), Some(40), "the next menu's first");
        assert_eq!(two.bit(CommandId(423)), Some(63));
        const OVER: [Item; 65] = many(100, false);
        refused(
            &[Menu::app(&[]), Menu::new(plain("Over"), &OVER)],
            1,
            Some(64),
            MenuRule::TooManyCommands,
        );
        refused(
            &[
                Menu::app(&[]),
                Menu::new(plain("Full"), &FULL),
                Menu::new(
                    plain("Next"),
                    const { &[Item::new(plain("Item"), CommandId(1))] },
                ),
            ],
            2,
            Some(0),
            MenuRule::TooManyCommands,
        );
    }

    /// `N` retitled items with ids from 200.
    const fn retitled<const N: usize>() -> [Item; N] {
        let mut items = [Item::SEPARATOR; N];
        let (mut i, mut id) = (0, 200);
        while i < N {
            items[i] = Item::new(plain("Item"), CommandId(id)).retitled();
            (i, id) = (i + 1, id + 1);
        }
        items
    }

    /// A bar retitles at most 16 items, each with its own entry after
    /// Undo's and Redo's, apart from its bit; a 17th is refused, and so is
    /// a retitled separator.
    #[test]
    fn check_bar_retitled_rules() {
        const FULL: [Item; CommandIndex::MAX_RETITLED] = retitled();
        const OVER: [Item; CommandIndex::MAX_RETITLED + 1] = retitled();
        const PLAIN: Item = Item::new(plain("Item"), CommandId(1));
        let index =
            check_bar(&[Menu::app(&[PLAIN]), Menu::new(plain("Full"), &FULL)]).expect("16 fit");
        assert_eq!(index.retitled().len(), 16);
        assert_eq!(index.title_entry(CommandId(200)), Some(2), "after Redo's");
        assert_eq!(index.title_entry(CommandId(215)), Some(17), "the 16th");
        assert_eq!(CommandIndex::TITLES, 18);
        assert_eq!(index.bit(CommandId(200)), Some(1), "its bit, after PLAIN's");
        assert_eq!(index.title_entry(CommandId(1)), None, "not retitled");
        refused(
            &[Menu::app(&[]), Menu::new(plain("Over"), &OVER)],
            1,
            Some(16),
            MenuRule::TooManyRetitled,
        );
        const SEPARATOR: Item = {
            let mut separator = Item::SEPARATOR;
            separator.retitled = true;
            separator
        };
        refused(
            &[Menu::app(&[]), Menu::new(plain("Lines"), &[SEPARATOR])],
            1,
            Some(0),
            MenuRule::SeparatorHolds,
        );
        let lines = check_bar(&[
            Menu::app(&[]),
            Menu::new(plain("Lines"), &[Item::SEPARATOR]),
        ]);
        assert!(lines.is_ok(), "the control: a plain separator");
        assert!(
            Item::new(plain("Item"), CommandId(1))
                .retitled()
                .is_retitled()
        );
        assert!(!Item::new(plain("Item"), CommandId(1)).is_retitled());
    }

    /// A long title keeps its start, cut on a character boundary, with
    /// "…" last and no joiner or variation selector before it; a short one
    /// is kept whole, in 64 bytes.
    #[test]
    fn menu_text_truncates() {
        assert_eq!(size_of::<MenuText>(), 64);
        let mixed = "Ünïcödé 文字 Ελληνικά עברית 😀👍🏽 русский ".repeat(4);
        assert!(mixed.len() >= 200, "{}", mixed.len());
        let text = MenuText::new(&mixed);
        let shown = text.as_str();
        assert!(shown.len() <= MenuText::CAPACITY, "{}", shown.len());
        let kept = shown.strip_suffix('…').expect("an ellipsis last");
        assert!(mixed.starts_with(kept), "{shown:?}");
        assert!(
            kept.len() >= MenuText::CAPACITY - 3 - 3,
            "the cut keeps the room: {kept:?}"
        );
        // Every cut a long text can take, one byte apart: whole characters,
        // no glue last.
        let glued = "a\u{1F469}\u{200D}\u{1F4BB}\u{FE0F}".repeat(12);
        // A pad of 0 to 14 bytes before the 15-byte repeat moves the cut to
        // each byte of it: inside a character, after a joiner, after a
        // variation selector.
        let mut cut_glue = 0;
        for pad in 0..15 {
            let long = format!("{}{glued}", "x".repeat(pad));
            let text = MenuText::new(&long);
            let shown = text.as_str();
            let kept = shown.strip_suffix('…').expect("cut");
            assert!(long.starts_with(kept), "{pad}: {shown:?}");
            assert!(
                !kept.ends_with(['\u{200D}', '\u{FE0E}', '\u{FE0F}']),
                "{pad}: {kept:?}"
            );
            let glue = ['\u{200D}', '\u{FE0F}'];
            cut_glue += usize::from(long[kept.len()..].starts_with(glue));
        }
        assert!(cut_glue >= 2, "the pads cut before a joiner and a selector");
        // The control: a text that fits is kept whole.
        assert_eq!(MenuText::new("Undo Move").as_str(), "Undo Move");
        let glue = "\u{200D}".repeat(30);
        assert_eq!(
            MenuText::new(&glue).as_str(),
            "…",
            "glue alone: the ellipsis"
        );
        let exact = "x".repeat(MenuText::CAPACITY);
        assert_eq!(MenuText::new(&exact).as_str(), exact, "63 bytes fit");
        const NAME: MenuText = MenuText::from_static("Categorize");
        assert_eq!(NAME.as_str(), "Categorize");
        assert!(MenuText::EMPTY.is_empty() && MenuText::default().is_empty());
        assert_eq!(format!("{NAME:?}"), "\"Categorize\"");
    }

    #[test]
    fn an_error_says_where_and_which_rule() {
        let error = MenuError {
            menu: 2,
            item: Some(1),
            rule: MenuRule::SameChord,
        };
        assert_eq!(
            error.to_string(),
            "menu 2, item 1: another item already holds this shortcut"
        );
        let menu = MenuError {
            menu: 0,
            item: None,
            rule: MenuRule::AppMenuFirst,
        };
        assert!(menu.to_string().starts_with("menu 0: "));
    }
}
