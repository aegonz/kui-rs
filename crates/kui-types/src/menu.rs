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

/// One of an app's own commands, as its items name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CommandId(pub u16);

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
    /// A character, in lower case. A shifted letter is the same letter with
    /// [`Modifiers::SHIFT`], so an upper-case character is refused. Shift
    /// is held only with a letter from `a` to `z`: AppKit matches a
    /// character key by the character typed and ignores Shift in the
    /// modifiers, and what another key types with Shift depends on the
    /// keyboard layout, so a bar writes that character instead (`'?'`, not
    /// `'/'` with Shift). A character from the private-use block AppKit
    /// spells its function, arrow and editing keys with (U+F700 to U+F8FF)
    /// is refused too: those keys are named here.
    Char(char),
    /// A function key, F1 to F20.
    Function(u8),
    /// A key with no character of its own.
    Named(NamedKey),
}

/// A shortcut's key that types no character.
///
/// The text system binds some of them with the command key in every text
/// field (Cmd-Left, Cmd-Right, Cmd-Up and Cmd-Down move to a line's or the
/// text's ends, Cmd-Delete deletes to the line's start), and a menu item
/// that holds such a chord takes it from every field. New keys may be
/// added, so a match outside this crate needs a wildcard arm.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum NamedKey {
    /// Return. Not with Shift: AppKit reads a Return held with Shift as
    /// the Return without it.
    Return,
    /// Delete, the key that deletes backwards. Not with Shift, as Return.
    Delete,
    /// Forward Delete.
    ForwardDelete,
    /// Left arrow.
    Left,
    /// Right arrow.
    Right,
    /// Up arrow.
    Up,
    /// Down arrow.
    Down,
    /// Home.
    Home,
    /// End.
    End,
    /// Page Up.
    PageUp,
    /// Page Down.
    PageDown,
}

impl ShortcutKey {
    /// Whether `self` and `other` are the same key (`==` in a `const`).
    pub const fn same(self, other: Self) -> bool {
        match (self, other) {
            (Self::Char(a), Self::Char(b)) => a == b,
            (Self::Function(a), Self::Function(b)) => a == b,
            (Self::Named(a), Self::Named(b)) => a as u8 == b as u8,
            _ => false,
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Item {
    title: &'static str,
    id: Option<CommandId>,
    shortcut: Option<Shortcut>,
    gated: bool,
    checkable: bool,
}

impl Item {
    /// A line between items.
    pub const SEPARATOR: Self = Self {
        title: "",
        id: None,
        shortcut: None,
        gated: false,
        checkable: false,
    };

    /// An item titled `title` that sends [`Command::App`] with `id`.
    pub const fn new(title: &'static str, id: CommandId) -> Self {
        Self {
            title,
            id: Some(id),
            shortcut: None,
            gated: false,
            checkable: false,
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
    /// least).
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

    /// The app may disable it at run time; it starts enabled.
    #[must_use]
    pub const fn gated(mut self) -> Self {
        self.gated = true;
        self
    }

    /// The app may show a check mark beside it at run time; it starts
    /// without one.
    #[must_use]
    pub const fn checkable(mut self) -> Self {
        self.checkable = true;
        self
    }

    /// Whether it is a separator.
    pub const fn is_separator(&self) -> bool {
        self.id.is_none()
    }

    /// Its title; empty for a separator.
    pub const fn title(&self) -> &'static str {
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

    /// Whether the app may disable it.
    pub const fn is_gated(&self) -> bool {
        self.gated
    }

    /// Whether the app may check it.
    pub const fn is_checkable(&self) -> bool {
        self.checkable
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
        title: &'static str,
        /// Its items, in order.
        items: &'static [Item],
    },
}

impl Menu {
    /// The app menu, with `items` after About.
    pub const fn app(items: &'static [Item]) -> Self {
        Self::App(items)
    }

    /// One of the app's menus, titled `title`.
    pub const fn new(title: &'static str, items: &'static [Item]) -> Self {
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
            Self::App(_) => &APP_CHORDS,
            Self::Edit => &EDIT_CHORDS,
            Self::Window => &WINDOW_CHORDS,
            Self::Own { .. } => &[],
        }
    }
}

/// The bar with only the built-in menus: the app menu, Edit and Window.
pub const STANDARD_BAR: &[Menu] = &[Menu::app(&[]), Menu::Edit, Menu::Window];

const PRIMARY: Modifiers = Modifiers::PRIMARY;

/// Hide, Hide Others and Quit.
const APP_CHORDS: [Shortcut; 3] = [
    Shortcut::char('h', PRIMARY),
    Shortcut::char('h', PRIMARY.with(Modifiers::ALT)),
    Shortcut::char('q', PRIMARY),
];

/// Undo, Redo, Cut, Copy, Paste and Select All.
const EDIT_CHORDS: [Shortcut; 6] = [
    Shortcut::char('z', PRIMARY),
    Shortcut::char('z', PRIMARY.with(Modifiers::SHIFT)),
    Shortcut::char('x', PRIMARY),
    Shortcut::char('c', PRIMARY),
    Shortcut::char('v', PRIMARY),
    Shortcut::char('a', PRIMARY),
];

/// Minimize and Close.
const WINDOW_CHORDS: [Shortcut; 2] = [Shortcut::char('m', PRIMARY), Shortcut::char('w', PRIMARY)];

/// Chords the platform keeps whatever the bar holds.
///
/// The view and AppKit keep Cmd-period (cancel), Control-Cmd-F (full
/// screen) and Control-Cmd-Space (the character viewer). The system's hot
/// keys take Cmd-Space and Option-Cmd-Space (search and the input source),
/// Control-Cmd-Q (lock the screen), Shift-Cmd-Q (log out) and Cmd-grave
/// (the app's next window) before any app sees them.
pub const RESERVED_CHORDS: &[Shortcut] = &[
    Shortcut::char('.', PRIMARY),
    Shortcut::char('f', PRIMARY.with(Modifiers::META)),
    Shortcut::char(' ', PRIMARY.with(Modifiers::META)),
    Shortcut::char(' ', PRIMARY),
    Shortcut::char(' ', PRIMARY.with(Modifiers::ALT)),
    Shortcut::char('q', PRIMARY.with(Modifiers::META)),
    Shortcut::char('q', PRIMARY.with(Modifiers::SHIFT)),
    Shortcut::char('`', PRIMARY),
];

/// The app's items it may disable and check at run time, each by its
/// place: the bit a window keeps for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandIndex {
    gated: [CommandId; CommandIndex::MAX],
    gated_len: u8,
    checkable: [CommandId; CommandIndex::MAX],
    checkable_len: u8,
}

impl CommandIndex {
    /// The most items a bar may gate, and the most it may make checkable:
    /// one bit each in a 64-bit word.
    pub const MAX: usize = 64;

    /// No gated or checkable items.
    pub const EMPTY: Self = Self {
        gated: [CommandId(0); Self::MAX],
        gated_len: 0,
        checkable: [CommandId(0); Self::MAX],
        checkable_len: 0,
    };

    /// The gated items' ids, in the bar's order.
    pub fn gated(&self) -> &[CommandId] {
        &self.gated[..usize::from(self.gated_len)]
    }

    /// The checkable items' ids, in the bar's order.
    pub fn checkable(&self) -> &[CommandId] {
        &self.checkable[..usize::from(self.checkable_len)]
    }

    /// `id`'s bit among the gated items; `None` if it is not gated.
    pub fn gated_bit(&self, id: CommandId) -> Option<u32> {
        Self::bit(self.gated(), id)
    }

    /// `id`'s bit among the checkable items; `None` if it is not
    /// checkable.
    pub fn checkable_bit(&self, id: CommandId) -> Option<u32> {
        Self::bit(self.checkable(), id)
    }

    fn bit(ids: &[CommandId], id: CommandId) -> Option<u32> {
        ids.iter()
            .position(|&each| each == id)
            .and_then(|place| u32::try_from(place).ok())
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
    /// A menu or an item has no title (or one of only spaces).
    Untitled,
    /// One of the app's menus is titled Edit or Window (in any case, spaces
    /// around it ignored) while that built-in menu is in the bar: AppKit
    /// finds the built-in menus by their titles to add its own items.
    BuiltInTitle,
    /// A separator has a shortcut, a gate or a check.
    SeparatorHolds,
    /// An id another item already has.
    SameId,
    /// A shortcut does not hold [`Modifiers::PRIMARY`].
    NoPrimary,
    /// A shortcut's character is upper case.
    UpperCase,
    /// A shortcut's character is a control character or one of AppKit's
    /// private-use key characters, or its function key is not F1 to F20.
    BadKey,
    /// A shortcut holds Shift with a key other than a letter from `a` to
    /// `z`, a function key or a named key but Return and Delete: AppKit
    /// could not tell it from the chord without Shift.
    ShiftedKey,
    /// A shortcut the platform keeps ([`RESERVED_CHORDS`]).
    Reserved,
    /// A shortcut another item, or a built-in item, already holds.
    SameChord,
    /// More than [`CommandIndex::MAX`] gated items.
    TooManyGated,
    /// More than [`CommandIndex::MAX`] checkable items.
    TooManyCheckable,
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

impl fmt::Display for MenuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let rule = match self.rule {
            MenuRule::AppMenuFirst => "the app menu must be the bar's first menu, and its only one",
            MenuRule::Repeated => "the Edit and Window menus may each appear once",
            MenuRule::Untitled => "a menu or an item needs a title",
            MenuRule::BuiltInTitle => {
                "an app's menu may not take the title of a built-in menu the bar holds"
            }
            MenuRule::SeparatorHolds => "a separator takes no shortcut, gate or check",
            MenuRule::SameId => "another item already has this id",
            MenuRule::NoPrimary => "a shortcut must hold the primary modifier",
            MenuRule::UpperCase => "a shortcut's character must be lower case (add SHIFT instead)",
            MenuRule::BadKey => "a shortcut's key must be a printable character or F1 to F20",
            MenuRule::ShiftedKey => {
                "Shift goes with a letter, a function key or a named key but Return and Delete \
                 (write the shifted character instead)"
            }
            MenuRule::Reserved => "the platform keeps this shortcut",
            MenuRule::SameChord => "another item already holds this shortcut",
            MenuRule::TooManyGated => "a bar may gate at most 64 items",
            MenuRule::TooManyCheckable => "a bar may make at most 64 items checkable",
        };
        write!(f, "menu {}", self.menu)?;
        if let Some(item) = self.item {
            write!(f, ", item {item}")?;
        }
        write!(f, ": {rule}")
    }
}

impl core::error::Error for MenuError {}

/// Check that `bar` keeps the rules a host relies on, and index its gated
/// and checkable items.
///
/// The rules, in the order each menu and then each of its items is checked:
/// the app menu comes first and only once; Edit and Window at most once
/// each; every menu of the app's has a title, and not Edit's or Window's
/// while that menu is in the bar. A separator holds nothing; every other
/// item has a title and an id no earlier item has; its shortcut, if any,
/// holds [`Modifiers::PRIMARY`], so the host can offer every chord the bar
/// owns to its menus first; a shortcut's character is lower case and
/// printable, and a function key is F1 to F20; Shift goes only with a
/// letter from `a` to `z`, a function key or a named key but Return and
/// Delete; no item takes a
/// [`RESERVED_CHORDS`] one; no two items, the built-in ones of the menus
/// present included, share a shortcut; at most [`CommandIndex::MAX`] items
/// are gated and as many checkable. The error is the first menu or item, in
/// the bar's order, that breaks a rule, with the first rule it breaks in
/// this order.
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
/// assert!(INDEX.gated().is_empty());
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
    /// Index `item` if it is gated or checkable; the rule it breaks if
    /// either list is full.
    const fn add(&mut self, item: &Item) -> Option<MenuRule> {
        // A separator is never gated or checkable (refused before this).
        let Some(id) = item.id else { return None };
        if item.gated {
            if self.gated_len as usize == Self::MAX {
                return Some(MenuRule::TooManyGated);
            }
            self.gated[self.gated_len as usize] = id;
            self.gated_len += 1;
        }
        if item.checkable {
            if self.checkable_len as usize == Self::MAX {
                return Some(MenuRule::TooManyCheckable);
            }
            self.checkable[self.checkable_len as usize] = id;
            self.checkable_len += 1;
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
            if blank(title) {
                return Some(MenuRule::Untitled);
            }
            let title = title.trim_ascii();
            let edit = title.eq_ignore_ascii_case("Edit") && holds(bar, &Menu::Edit);
            let window = title.eq_ignore_ascii_case("Window") && holds(bar, &Menu::Window);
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
    let bytes = text.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        let (c, len) = decode(bytes, at);
        if !c.is_whitespace() {
            return false;
        }
        at += len;
    }
    true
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
        let holds = item.shortcut.is_some() || item.gated || item.checkable;
        return if holds {
            Some(MenuRule::SeparatorHolds)
        } else {
            None
        };
    };
    if blank(item.title) {
        return Some(MenuRule::Untitled);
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
        ShortcutKey::Char(c) if c.is_uppercase() => return Some(MenuRule::UpperCase),
        ShortcutKey::Char(c) if is_control(c) || is_appkit_key(c) => return Some(MenuRule::BadKey),
        ShortcutKey::Function(0 | 21..) => return Some(MenuRule::BadKey),
        _ => {}
    }
    if shortcut.modifiers.contains(Modifiers::SHIFT) && !takes_shift(shortcut.key) {
        return Some(MenuRule::ShiftedKey);
    }
    if listed(RESERVED_CHORDS, shortcut) {
        return Some(MenuRule::Reserved);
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

/// Whether AppKit tells `key` held with Shift from `key` alone: a letter
/// from `a` to `z` (it spells the chord with the upper case), and a key it
/// marks as a function key (it reads Shift from the modifiers then).
const fn takes_shift(key: ShortcutKey) -> bool {
    match key {
        ShortcutKey::Char(c) => c.is_ascii_lowercase(),
        ShortcutKey::Function(_) => true,
        ShortcutKey::Named(NamedKey::Return | NamedKey::Delete) => false,
        ShortcutKey::Named(_) => true,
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
    const FLATTEN: CommandId = CommandId(3);

    /// A bar as an app declares it.
    const APP_BAR: &[Menu] = &[
        Menu::app(&[Item::new("Settings…", SETTINGS).key(',', PRIMARY)]),
        Menu::Edit,
        Menu::new(
            "View",
            &[
                Item::new("Show Grid", GRID)
                    .key('g', PRIMARY.with(Modifiers::SHIFT))
                    .checkable(),
                Item::SEPARATOR,
                Item::new("Flatten All", FLATTEN)
                    .function(5, PRIMARY)
                    .gated()
                    .checkable(),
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
        assert_eq!(index.gated(), &[FLATTEN]);
        assert_eq!(index.checkable(), &[GRID, FLATTEN]);
        assert_eq!(index.gated_bit(FLATTEN), Some(0));
        assert_eq!(index.checkable_bit(GRID), Some(0));
        assert_eq!(index.checkable_bit(FLATTEN), Some(1));
        assert_eq!(index.gated_bit(GRID), None, "not gated");
        assert_eq!(index.gated_bit(SETTINGS), None);
        assert_eq!(CommandIndex::default(), CommandIndex::EMPTY);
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
            &[Menu::app(&[]), Menu::new("", &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(const { &[Item::new("", SETTINGS)] })],
            0,
            Some(0),
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(&[]), Menu::new("  ", &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        refused(
            &[Menu::app(const { &[Item::new(" ", SETTINGS)] })],
            0,
            Some(0),
            MenuRule::Untitled,
        );
        for holds in [
            Item::SEPARATOR.key('k', PRIMARY),
            Item::SEPARATOR.gated(),
            Item::SEPARATOR.checkable(),
        ] {
            let items: &'static [Item] = Box::leak(Box::new([holds]));
            refused(&[Menu::app(items)], 0, Some(0), MenuRule::SeparatorHolds);
        }
        assert!(check_bar(&[Menu::app(&[Item::SEPARATOR, Item::SEPARATOR])]).is_ok());
        // White space beyond ASCII is blank too; letters beyond it are not.
        refused(
            &[Menu::app(&[]), Menu::new("\u{3000}\u{A0}", &[])],
            1,
            None,
            MenuRule::Untitled,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new("Réglages", &[])]).is_ok());
        assert!(check_bar(&[Menu::app(&[]), Menu::new("\u{3000}表示", &[])]).is_ok());
    }

    #[test]
    fn an_app_s_menu_may_not_take_a_built_in_menu_s_title() {
        for (title, built_in) in [
            ("Edit", Menu::Edit),
            ("edit", Menu::Edit),
            (" Edit ", Menu::Edit),
            ("Window", Menu::Window),
            ("WINDOW", Menu::Window),
        ] {
            let mine = Menu::new(title, &[]);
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
        assert!(check_bar(&[Menu::app(&[]), Menu::Window, Menu::new("Edit", &[])]).is_ok());
        assert!(check_bar(&[Menu::app(&[]), Menu::Edit, Menu::new("Editor", &[])]).is_ok());
    }

    #[test]
    fn named_keys_are_keys_of_their_own() {
        let keys = [
            ShortcutKey::Named(NamedKey::Return),
            ShortcutKey::Named(NamedKey::Delete),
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
        let item = Item::new("Send", CommandId(10));
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        assert!(check_bar(&one(item.named(NamedKey::Return, PRIMARY))).is_ok());
        refused(
            &one(item.named(NamedKey::Return, Modifiers::SHIFT)),
            0,
            Some(0),
            MenuRule::NoPrimary,
        );
        let twice: &'static [Item] = const {
            &[
                Item::new("Send", CommandId(10)).named(NamedKey::Return, PRIMARY),
                Item::new("Post", CommandId(11)).named(NamedKey::Return, PRIMARY),
            ]
        };
        refused(&[Menu::app(twice)], 0, Some(1), MenuRule::SameChord);
        // Return the key and the carriage return as a character are two
        // things: the character is refused.
        refused(&one(item.key('\r', PRIMARY)), 0, Some(0), MenuRule::BadKey);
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
        assert_eq!(INDEX.checkable(), &[GRID, FLATTEN]);
        assert_eq!(BROKEN.map(|error| error.rule), Some(MenuRule::AppMenuFirst));
    }

    #[test]
    fn a_shortcut_holds_primary_and_a_printable_lower_case_key() {
        let one = |item: Item| -> Vec<Menu> { vec![Menu::app(Box::leak(Box::new([item])))] };
        let item = Item::new("Refresh", SETTINGS);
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
            &one(item.key('É', PRIMARY)),
            0,
            Some(0),
            MenuRule::UpperCase,
        );
        refused(&one(item.key('\t', PRIMARY)), 0, Some(0), MenuRule::BadKey);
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
        refused(
            &one(item.function(21, PRIMARY)),
            0,
            Some(0),
            MenuRule::BadKey,
        );
        // Shift only where AppKit can tell it apart.
        let shifted = PRIMARY | Modifiers::SHIFT;
        for bad in [
            item.key('/', shifted),
            item.key('1', shifted),
            item.key('é', shifted),
            item.key(' ', shifted),
            item.named(NamedKey::Return, shifted),
            item.named(NamedKey::Delete, shifted),
        ] {
            refused(&one(bad), 0, Some(0), MenuRule::ShiftedKey);
        }
        for good in [
            item.key('r', PRIMARY),
            item.key('r', shifted),
            item.key('?', PRIMARY),
            item.function(5, shifted),
            item.named(NamedKey::Left, shifted),
            item.named(NamedKey::ForwardDelete, shifted),
            item.key('1', PRIMARY),
            item.key('é', PRIMARY),
            item.key('\u{F6FF}', PRIMARY),
            item.function(1, PRIMARY),
            item.function(20, PRIMARY | Modifiers::ALT),
        ] {
            assert!(check_bar(&one(good)).is_ok(), "{good:?}");
        }
    }

    #[test]
    fn no_two_items_share_a_shortcut_or_an_id() {
        let mine: &'static [Item] = const {
            &[
                Item::new("Buy", CommandId(10)).key('b', PRIMARY),
                Item::new("Sell", CommandId(11)).key('b', PRIMARY),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("Trade", mine)],
            1,
            Some(1),
            MenuRule::SameChord,
        );
        let ids: &'static [Item] = const {
            &[
                Item::new("Buy", CommandId(10)),
                Item::new("Sell", CommandId(10)),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("Trade", ids)],
            1,
            Some(1),
            MenuRule::SameId,
        );
        // Across menus too.
        refused(
            &[
                Menu::app(const { &[Item::new("Settings…", SETTINGS)] }),
                Menu::new("Trade", const { &[Item::new("Buy", SETTINGS)] }),
            ],
            1,
            Some(0),
            MenuRule::SameId,
        );
        // A chord across menus.
        refused(
            &[
                Menu::app(const { &[Item::new("Buy", CommandId(10)).key('b', PRIMARY)] }),
                Menu::new(
                    "Trade",
                    const { &[Item::new("Sell", CommandId(11)).key('b', PRIMARY)] },
                ),
            ],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        // Function keys: the same key twice is one chord; F5 and '5' are two.
        let f5: &'static [Item] = const {
            &[
                Item::new("Refresh", CommandId(10)).function(5, PRIMARY),
                Item::new("Reload", CommandId(11)).function(5, PRIMARY),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("View", f5)],
            1,
            Some(1),
            MenuRule::SameChord,
        );
        let five: &'static [Item] = const {
            &[
                Item::new("Refresh", CommandId(10)).function(5, PRIMARY),
                Item::new("Fifth", CommandId(11)).key('5', PRIMARY),
            ]
        };
        assert!(check_bar(&[Menu::app(&[]), Menu::new("View", five)]).is_ok());
        // The control: Shift makes another chord.
        let shifted: &'static [Item] = const {
            &[
                Item::new("Buy", CommandId(10)).key('b', PRIMARY),
                Item::new("Sell", CommandId(11)).key('b', PRIMARY.with(Modifiers::SHIFT)),
            ]
        };
        assert!(check_bar(&[Menu::app(&[]), Menu::new("Trade", shifted)]).is_ok());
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
            let items: &'static [Item] = Box::leak(Box::new([
                Item::new("Mine", CommandId(10)).key(c, modifiers)
            ]));
            let mine = Menu::new("Mine", items);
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
        assert!(Menu::new("Mine", &[]).built_in_chords().is_empty());
    }

    #[test]
    fn the_first_error_in_the_bar_s_order_is_reported() {
        let two_bad: &'static [Item] = const {
            &[
                Item::new("Fine", CommandId(10)),
                Item::new("", CommandId(11)),
                Item::new("Loose", CommandId(12)).key('l', Modifiers::NONE),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("Two", two_bad)],
            1,
            Some(1),
            MenuRule::Untitled,
        );
        // A bad item in menu 1 before a bad menu 2.
        refused(
            &[
                Menu::app(&[]),
                Menu::new("Two", two_bad),
                Menu::new("", &[]),
            ],
            1,
            Some(1),
            MenuRule::Untitled,
        );
        // Within an item, the id is checked before the shortcut.
        let both: &'static [Item] = const {
            &[
                Item::new("Buy", CommandId(10)),
                Item::new("Sell", CommandId(10)).key('s', Modifiers::NONE),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("Trade", both)],
            1,
            Some(1),
            MenuRule::SameId,
        );
        // A reserved chord two items hold is reported as reserved, at the
        // first.
        let reserved: &'static [Item] = const {
            &[
                Item::new("Stop", CommandId(10)).key('.', PRIMARY),
                Item::new("Halt", CommandId(11)).key('.', PRIMARY),
            ]
        };
        refused(
            &[Menu::app(&[]), Menu::new("Trade", reserved)],
            1,
            Some(0),
            MenuRule::Reserved,
        );
    }

    #[test]
    fn a_built_in_menu_s_chords_are_taken_only_when_it_is_there() {
        let copy: &'static [Item] =
            const { &[Item::new("Copy Rows", CommandId(10)).key('c', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::Edit, Menu::new("Rows", copy)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        // Placed before Edit, still refused: the chord is Edit's.
        refused(
            &[Menu::app(&[]), Menu::new("Rows", copy), Menu::Edit],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new("Rows", copy)]).is_ok());
        let redo: &'static [Item] =
            const { &[Item::new("Again", CommandId(10)).key('z', PRIMARY.with(Modifiers::SHIFT))] };
        refused(
            &[Menu::app(&[]), Menu::Edit, Menu::new("Do", redo)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        let quit: &'static [Item] =
            const { &[Item::new("Leave", CommandId(10)).key('q', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::new("Go", quit)],
            1,
            Some(0),
            MenuRule::SameChord,
        );
        let close: &'static [Item] =
            const { &[Item::new("Shut", CommandId(10)).key('w', PRIMARY)] };
        refused(
            &[Menu::app(&[]), Menu::Window, Menu::new("Go", close)],
            2,
            Some(0),
            MenuRule::SameChord,
        );
        assert!(check_bar(&[Menu::app(&[]), Menu::new("Go", close)]).is_ok());
    }

    #[test]
    fn the_platform_s_chords_are_reserved() {
        for &chord in RESERVED_CHORDS {
            let items: &'static [Item] = Box::leak(Box::new([
                Item::new("Mine", CommandId(10)).with_shortcut(chord)
            ]));
            refused(&[Menu::app(items)], 0, Some(0), MenuRule::Reserved);
        }
    }

    /// `N` gated, checkable items with ids from 100.
    const fn many<const N: usize>() -> [Item; N] {
        let mut items = [Item::SEPARATOR; N];
        let (mut i, mut id) = (0, 100);
        while i < N {
            items[i] = Item::new("Item", CommandId(id)).gated().checkable();
            (i, id) = (i + 1, id + 1);
        }
        items
    }

    #[test]
    fn at_most_sixty_four_gated_and_checkable() {
        const FULL: [Item; CommandIndex::MAX] = many();
        const OVER: [Item; CommandIndex::MAX + 1] = many();
        let index = check_bar(&[Menu::app(&[]), Menu::new("Full", &FULL)]).expect("64 fit");
        assert_eq!(index.gated().len(), 64);
        assert_eq!(index.checkable().len(), 64);
        assert_eq!(index.gated_bit(CommandId(163)), Some(63));
        refused(
            &[Menu::app(&[]), Menu::new("Over", &OVER)],
            1,
            Some(64),
            MenuRule::TooManyGated,
        );
        const CHECKS: [Item; CommandIndex::MAX + 1] = {
            let mut items = many();
            let mut i = 0;
            while i < items.len() {
                items[i].gated = false;
                i += 1;
            }
            items
        };
        refused(
            &[Menu::app(&[]), Menu::new("Over", &CHECKS)],
            1,
            Some(64),
            MenuRule::TooManyCheckable,
        );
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
