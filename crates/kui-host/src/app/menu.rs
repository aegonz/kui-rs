//! The menu bar, built from the bar an app declares.
//!
//! [`MenuBar::install`] builds the native menus once, on the main thread,
//! from a [`CheckedBar`], one [`kui_types::check_bar`] accepts, and makes
//! them the application's: its main menu, its Window menu and its Services
//! menu.
//! The runner turns winit's own menu off, so this is the only one.
//! - **The app menu:** About, the app's own items, Services, Hide (Cmd-H),
//!   Hide Others (Option-Cmd-H), Show All and Quit (Cmd-Q).
//! - **Edit:** Undo (Cmd-Z), Redo (Shift-Cmd-Z), Cut, Copy, Paste and
//!   Select All (Cmd-X, Cmd-C, Cmd-V, Cmd-A).
//! - **Window:** Minimize (Cmd-M), Zoom, Close (Cmd-W) and Bring All to
//!   Front; AppKit adds the window list.
//! - **The app's menus,** where the bar lists them.
//!
//! The built-in items hold exactly the chords
//! [`Menu::built_in_chords`](kui_types::Menu::built_in_chords)
//! lists, the ones the bar's rules keep free.
//!
//! **Where an item's action goes.** Every item but Quit has no target, so
//! AppKit sends its action along the responder chain: the key window's
//! first responder, the window and its delegate, the same for the main
//! window, then the application and its delegate. A KUI window's first
//! responder is its text view, which answers Edit's items, the app's
//! items, the window's Minimize and Close, and the Enter Full Screen item
//! AppKit adds (`toggleFullScreen:`) ([`crate::window::text_view`]); a
//! key panel's field editor takes Cut, Copy and Paste. Where AppKit binds
//! that item to Globe-F (🌐F, as on macOS 27), Control-Command-F holds no
//! item: the menu search refuses it and it reaches the window as a key, so
//! a person's Control-Command-F does nothing there; the bar follows the
//! system and adds no alias ([`kui_types::RESERVED_CHORDS`] keeps the
//! chord free for versions that still bind it). An app's item sends `kuiCommand:` with its tag
//! ([`ItemTag`]), and shows its hint after its title, "Buy (B)"
//! ([`shown_title`]). The view greys an item the window disabled and checks
//! one the window checked, by the words the window publishes for it
//! ([`CommandWords`]), and as the menu opens it retitles Undo, Redo and an
//! item the bar declares retitled from the titles the window publishes
//! ([`crate::app::menu_titles`]: the bar keeps those items' records on the
//! main thread). An item no responder answers, or whose responder
//! refuses it
//! (`validateMenuItem:`), is greyed and sends nothing, and the menu does
//! not take its typed chord, which goes on to the window as a key (as a
//! window run showed, 2026-11-28). Headless, the menu passes by a key AppKit makes
//! from a `CGEvent`, as it makes the window server's, and takes one made
//! by hand with the chord's characters (`tests/menu_bar.rs`). Quit sends
//! `kuiQuit:` to the [`QuitRequests`]' target, the process's, which
//! outlives every bar (the bar owns the requests): no item sends AppKit's
//! `terminate:`.
//!
//! **The app's name,** in About, Hide and Quit, is the bundle's
//! `CFBundleDisplayName`, else its `CFBundleName`, else the process's name.
//! **Window tabbing** is off for the process: AppKit adds no tab items and
//! merges no windows into tabs.
//!
//! **The main menu's own search** (F-564). The bar's root is a `NSMenu`
//! subclass whose `performKeyEquivalent:` answers no, with no search, for
//! the one key-down the key window's text view has just passed by on fixed
//! keys (Cmd-Left in a field and its repeats: no live item holds the
//! chord), and searches as `NSMenu` does for every other
//! ([`crate::app::menu_chords`], "The contract").
//!
//! **Cost.** Building it allocates (about 30 items and their strings), once
//! at start; dropping it releases them. Nothing per frame. Per search of
//! the main menu, a thread-local take and a pointer compare.

use std::borrow::Cow;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_types::{
    CheckedBar, CommandId, CommandIndex, Item, Modifiers, NamedKey, Shortcut, ShortcutKey,
};

use super::quit::QuitRequests;

/// The process's menu bar, while it lives.
///
/// Made on the main thread ([`Self::install`]) and dropped there, once the
/// run has ended: its drop clears the Quit item's target, leaves the
/// application with no main menu, and only then drops the quit requests,
/// so no item outlives its target. AppKit keeps the last Window menu it
/// was given (it does in a process that has not run its loop) until a bar
/// gives it another, and keeps the first Services menu it was given for
/// good, so each bar reuses that one and its drop detaches it
/// (`tests/menu_bar.rs`, `dropping_the_bar_clears_the_menus`). The menus
/// AppKit keeps aim at no object of the bar's. Do not drop it from its
/// quit callback.
pub struct MenuBar {
    /// Held for its drop, which runs first.
    #[cfg(target_os = "macos")]
    _menus: mac::Built,
    /// Dropped after the menus.
    quit: QuitRequests,
}

impl std::fmt::Debug for MenuBar {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MenuBar")
            .field("quit", &self.quit)
            .finish_non_exhaustive()
    }
}

impl MenuBar {
    /// Build `bar` and make it the application's menus, its Quit sending
    /// to `quit`'s target. One bar at a time: the menus are the process's.
    /// Requests exist only on the main thread, so this runs there.
    pub fn install(bar: &CheckedBar, quit: QuitRequests) -> Self {
        Self {
            #[cfg(target_os = "macos")]
            _menus: mac::Built::new(bar.menus(), bar.index(), &quit),
            quit,
        }
    }
}

/// An app's item as its native item's tag names it: the command it sends,
/// and its places among the bar's gated and checkable items.
///
/// The places are the bits the window keeps for it ([`CommandWords`]). The
/// bar puts them in the tag as it builds the item, so the view reads an
/// item's bits with no lookup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ItemTag {
    /// The command the item sends.
    pub id: CommandId,
    /// Its bit among the gated items; `None` when it is not gated.
    pub gated: Option<u32>,
    /// Its bit among the checkable items; `None` when it is not checkable.
    pub checkable: Option<u32>,
}

/// Bits 0 to 16 of a tag: the id plus one, since an item's tag defaults to
/// 0. Bits 17 to 23, then 24 to 30: the gated and the checkable place, each
/// plus one (0: none), at most [`CommandIndex::MAX`].
const ID_BITS: u32 = 17;
const PLACE_BITS: u32 = 7;
const PLACE_MASK: isize = (1 << PLACE_BITS) - 1;

impl ItemTag {
    /// `id`'s, placed by the bar's `index`.
    pub const fn of(id: CommandId, index: &CommandIndex) -> Self {
        Self {
            id,
            gated: index.gated_bit(id),
            checkable: index.checkable_bit(id),
        }
    }

    /// The tag the native item carries.
    ///
    /// # Panics
    ///
    /// In a debug build, for a place past [`CommandIndex::MAX`]'s (a tag
    /// made by hand; [`Self::of`] never makes one).
    pub const fn tag(self) -> isize {
        const PLACES: u32 = CommandIndex::MAX as u32;
        debug_assert!(
            matches!(self.gated, None | Some(0..PLACES))
                && matches!(self.checkable, None | Some(0..PLACES)),
            "an item's place is below 64"
        );
        const fn place(bit: Option<u32>) -> isize {
            match bit {
                Some(bit) => bit as isize + 1,
                None => 0,
            }
        }
        (self.id.0 as isize + 1)
            | place(self.gated) << ID_BITS
            | place(self.checkable) << (ID_BITS + PLACE_BITS)
    }

    /// The app's item `tag` names, if it names one.
    pub const fn from_tag(tag: isize) -> Option<Self> {
        // A field holds 0 for no place, or the place plus one, at most
        // `MAX`, 64: the place fits.
        const FIELD_MAX: isize = CommandIndex::MAX as isize;
        const fn place(field: isize) -> Option<u32> {
            match field {
                1..=FIELD_MAX => Some(field as u32 - 1),
                _ => None,
            }
        }
        let gated = tag >> ID_BITS & PLACE_MASK;
        let checkable = tag >> (ID_BITS + PLACE_BITS) & PLACE_MASK;
        if tag >> (ID_BITS + 2 * PLACE_BITS) != 0 || gated > FIELD_MAX || checkable > FIELD_MAX {
            return None;
        }
        let (gated, checkable) = (place(gated), place(checkable));
        let id = tag & ((1 << ID_BITS) - 1);
        match id {
            1..=0x1_0000 => Some(Self {
                id: CommandId((id - 1) as u16),
                gated,
                checkable,
            }),
            _ => None,
        }
    }
}

/// The title the bar shows for the app's `item`: its own, then its hint in
/// parentheses ("Buy (B)", [`Item::hint`]). The hint is never the item's
/// key equivalent.
pub fn shown_title(item: &Item) -> Cow<'static, str> {
    with_hint(item.title(), item.hint_text())
}

/// `title`, then `hint` in parentheses ("Buy (B)"), as the bar shows an
/// app's item: [`shown_title`] at the bar's build, and a retitled item's
/// run-time title (`menu_titles`). No allocation without a hint.
pub(crate) fn with_hint<'a>(title: &'a str, hint: Option<&str>) -> Cow<'a, str> {
    match hint {
        Some(hint) => Cow::Owned(format!("{title} ({hint})")),
        None => Cow::Borrowed(title),
    }
}

/// A window's enabled and checked words for the app's items: one load of
/// each word an item needs, never a lock or a wait.
///
/// The window publishes them when they change (kui-core's
/// `Phases::take_command_words`) and its text view reads them as AppKit
/// validates an item. Bit `i` of the enabled word is the bar's gated item `i`,
/// bit `i` of the checked word its checkable item `i` ([`ItemTag`]). A
/// window has its own (in its [`super::host_calls::HostCallCell`]), and
/// the menu shows the key window's.
///
/// The two words are stored and loaded `Relaxed`: each is the whole of
/// what it says, and nothing else is published through it, so a load sees
/// one store's word whole, and a validation that runs after a newer one
/// sees it no later than the next turn.
#[derive(Debug)]
pub struct CommandWords {
    enabled: AtomicU64,
    checked: AtomicU64,
}

impl CommandWords {
    /// Every gated item enabled, none checked: a window's words before it
    /// publishes any.
    pub const fn new() -> Self {
        Self {
            enabled: AtomicU64::new(u64::MAX),
            checked: AtomicU64::new(0),
        }
    }

    /// Store the window's words: two stores.
    pub fn publish(&self, enabled: u64, checked: u64) {
        self.enabled.store(enabled, Ordering::Relaxed);
        self.checked.store(checked, Ordering::Relaxed);
    }

    /// Whether the item `tag` names is enabled: one load of the enabled
    /// word for a gated item, none for one that is not gated (always
    /// enabled).
    pub fn enabled(&self, tag: ItemTag) -> bool {
        tag.gated.is_none_or(|place| bit(&self.enabled, place))
    }

    /// Whether the item `tag` names shows a check mark: one load of the
    /// checked word for a checkable item; `None`, and no load, for one that
    /// is not checkable.
    pub fn checked(&self, tag: ItemTag) -> Option<bool> {
        tag.checkable.map(|place| bit(&self.checked, place))
    }

    /// Both answers for the item `tag` names, [`Self::enabled`] and
    /// [`Self::checked`]: one load of each word it needs. The text view
    /// reads each where it needs it, so a validation loads each word once.
    pub fn item(&self, tag: ItemTag) -> (bool, Option<bool>) {
        (self.enabled(tag), self.checked(tag))
    }
}

/// Bit `place` of `word`, one relaxed load.
fn bit(word: &AtomicU64, place: u32) -> bool {
    word.load(Ordering::Relaxed) >> place & 1 == 1
}

impl Default for CommandWords {
    fn default() -> Self {
        Self::new()
    }
}

/// The key equivalent and modifiers AppKit spells `shortcut` with; `None`
/// for a key this host does not know.
///
/// AppKit matches a character key's equivalent against the key-down's
/// `charactersIgnoringModifiers`, the character it types with Shift
/// (Shift-Cmd-Z gives `Z`, Shift-Cmd-1 `!` on a US layout), and leaves
/// Shift out of both masks unless the key-down has the function-key flag
/// (an arrow, Forward Delete, Home, End, Page Up and Down, F1 to F20) or
/// is the Delete key. So a letter held with Shift is spelled in upper
/// case, without Shift, and [`kui_types::check_bar`] refuses Shift with the
/// other character keys and Enter, and with Backspace until a window shows
/// Shift-Cmd-Delete reaching its own item: `tests/menu_bar.rs`,
/// `appkit_reads_shift_from_the_character`, shows `z` with the Shift mask
/// taking Cmd-Z and not Shift-Cmd-Z, and `chords_reach_their_actions` a
/// bar's Cmd-Return taking Shift-Cmd-Return.
pub fn key_equivalent(shortcut: Shortcut) -> Option<(char, Modifiers)> {
    let Shortcut { key, modifiers } = shortcut;
    match key {
        ShortcutKey::Char(c) if c.is_ascii_lowercase() && modifiers.contains(Modifiers::SHIFT) => {
            Some((c.to_ascii_uppercase(), modifiers.without(Modifiers::SHIFT)))
        }
        _ => key_char(key).map(|c| (c, modifiers)),
    }
}

/// The character AppKit spells `key` with, unshifted; `None` for a key
/// this host does not know.
fn key_char(key: ShortcutKey) -> Option<char> {
    /// AppKit's `NSF1FunctionKey`; F2 to F35 follow it.
    const F1: u32 = 0xF704;
    let named = |key| match key {
        // The Return key's; the keypad's Enter types U+0003, another key.
        NamedKey::Enter => Some('\r'),
        // `NSBackspaceCharacter`. A typed Delete key-down carries
        // `NSDeleteCharacter` (U+007F), and AppKit matches it, by its key
        // code, to an item spelled U+0008, never to one spelled U+007F; the
        // menu shows U+0008 as the backspace glyph and U+007F as the
        // forward-delete one. Shown in a window (the A4 R2-1 proof,
        // 2026-11-28) and in `tests/menu_bar.rs` with keys AppKit makes from
        // a `CGEvent`, as the window server's are; a key made by hand with
        // U+007F's characters matches the other way and is not a typed one.
        NamedKey::Backspace => Some('\u{8}'),
        NamedKey::Delete => Some('\u{F728}'),
        NamedKey::ArrowUp => Some('\u{F700}'),
        NamedKey::ArrowDown => Some('\u{F701}'),
        NamedKey::ArrowLeft => Some('\u{F702}'),
        NamedKey::ArrowRight => Some('\u{F703}'),
        NamedKey::Home => Some('\u{F729}'),
        NamedKey::End => Some('\u{F72B}'),
        NamedKey::PageUp => Some('\u{F72C}'),
        NamedKey::PageDown => Some('\u{F72D}'),
        _ => None,
    };
    match key {
        ShortcutKey::Char(c) => Some(c),
        ShortcutKey::Function(n @ 1..=20) => char::from_u32(F1 + u32::from(n) - 1),
        ShortcutKey::Named(key) => named(key),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
mod mac {
    use kui_types::{CommandIndex, Item, Menu, Modifiers, Shortcut, own_words};
    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyObject, Sel};
    use objc2_06::{MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit_03::{
        NSApplication, NSEvent, NSEventModifierFlags, NSMenu, NSMenuItem, NSWindow,
    };
    use objc2_foundation_03::{NSBundle, NSObject, NSProcessInfo, NSString};

    use super::{ItemTag, QuitRequests, key_equivalent, shown_title};
    use crate::app::menu_titles::{self, Records};
    use crate::app::{menu_chords, menu_fire};
    use crate::ns_string::utf8_of;

    define_class!(
        /// The main menu (F-564): an `NSMenu` whose key-equivalent search
        /// answers no, with no search, for the one key-down the key
        /// window's text view has just passed by on fixed keys (no live
        /// item holds it, so AppKit's search would decline it too); every
        /// other key-down, the view's own offer among them, goes to
        /// `NSMenu`'s search ([`menu_chords::main_menu_search`]). AppKit
        /// asks the main menu after the key window, before the symbolic
        /// hot keys, so those still run.
        //
        // SAFETY:
        // - `NSMenu` may be subclassed, and nothing here needs `Drop`.
        // - `performKeyEquivalent:` keeps `NSMenu`'s signature (an event
        //   in, a `BOOL` out) and calls `NSMenu`'s own with the same event.
        #[unsafe(super(NSMenu, NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "KuiMainMenu"]
        struct KuiMainMenu;

        impl KuiMainMenu {
            #[unsafe(method(performKeyEquivalent:))]
            fn perform_key_equivalent(&self, event: &NSEvent) -> bool {
                menu_chords::main_menu_search(event, || {
                    // SAFETY: NSMenu's method, with its signature.
                    unsafe { msg_send![super(self), performKeyEquivalent: event] }
                })
            }
        }
    );

    /// AppKit's mask for `modifiers`: the primary modifier is Command, Alt
    /// is Option and Meta is Control.
    pub(crate) fn modifier_mask(modifiers: Modifiers) -> NSEventModifierFlags {
        [
            (Modifiers::PRIMARY, NSEventModifierFlags::Command),
            (Modifiers::SHIFT, NSEventModifierFlags::Shift),
            (Modifiers::ALT, NSEventModifierFlags::Option),
            (Modifiers::META, NSEventModifierFlags::Control),
        ]
        .into_iter()
        .filter(|&(ours, _)| modifiers.contains(ours))
        .fold(NSEventModifierFlags::empty(), |mask, (_, theirs)| {
            mask | theirs
        })
    }

    /// The menus while the bar lives.
    pub(super) struct Built {
        mtm: MainThreadMarker,
        /// The main menu; it holds the others, and keys the bar's title
        /// records.
        main: Retained<NSMenu>,
        /// The app menu's Quit, whose target the drop clears.
        quit: Option<Retained<NSMenuItem>>,
        /// The app menu's Services item, whose submenu the drop takes back.
        services: Option<Retained<NSMenuItem>>,
    }

    impl Built {
        pub(super) fn new(bar: &[Menu], index: &CommandIndex, quit: &QuitRequests) -> Self {
            let mtm = quit.main_thread();
            let (target, action) = quit.quit_item();
            let app = NSApplication::sharedApplication(mtm);
            let name = app_name();
            // The dev builds' prefilter and fire switches, read here rather
            // than at the first key-down (`menu_chords::mode`,
            // `menu_fire::fire`).
            menu_chords::read_switch();
            menu_fire::read_switch();
            // SAFETY: NSMenu's initializer (an empty title) on a fresh
            // allocation of the subclass, which adds no ivars.
            let main: Retained<KuiMainMenu> = unsafe { msg_send![KuiMainMenu::alloc(mtm), init] };
            let main = Retained::into_super(main);
            let (mut quit, mut services) = (None, None);
            let mut records = Records::new(mtm);
            for menu in bar {
                let (title, submenu) = match *menu {
                    // Only the first: `check_bar` allows one, and a second
                    // would find the Services menu in the first.
                    Menu::App(items) if quit.is_none() => {
                        let own = (items, index, &mut records);
                        let built = app_menu(mtm, &app, &name, own, (target, action));
                        quit = Some(built.quit);
                        services = Some(built.services);
                        (name.as_str(), built.menu)
                    }
                    Menu::Edit => (own_words::EDIT.source(), edit_menu(mtm, &mut records)),
                    Menu::Window => {
                        let submenu = window_menu(mtm);
                        app.setWindowsMenu(Some(&submenu));
                        (own_words::WINDOW.source(), submenu)
                    }
                    Menu::Own { title, items } => {
                        let own = (items, index, &mut records);
                        (title, own_menu(mtm, title, own))
                    }
                    _ => continue,
                };
                let opener = NSMenuItem::new(mtm);
                opener.setTitle(&NSString::from_str(title));
                opener.setSubmenu(Some(&submenu));
                main.addItem(&opener);
            }
            app.setMainMenu(Some(&main));
            NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
            menu_titles::install(&main, records);
            Self {
                mtm,
                main,
                quit,
                services,
            }
        }
    }

    impl Drop for Built {
        fn drop(&mut self) {
            menu_titles::uninstall(&self.main);
            if let Some(quit) = &self.quit {
                // SAFETY: nil is always a valid target and action: the item
                // then sends nothing, and keeps no pointer to clear later.
                unsafe {
                    quit.setTarget(None);
                    quit.setAction(None);
                }
            }
            // AppKit keeps its Services menu: free it for the next bar.
            if let Some(services) = &self.services {
                services.setSubmenu(None);
            }
            let app = NSApplication::sharedApplication(self.mtm);
            app.setMainMenu(None);
            // AppKit may keep these (see `MenuBar`).
            app.setWindowsMenu(None);
            app.setServicesMenu(None);
        }
    }

    /// The app's name, as its menu shows it: the bundle's names, then the
    /// process's ([`first_name`]).
    fn app_name() -> String {
        let bundle = NSBundle::mainBundle();
        let names = ["CFBundleDisplayName", "CFBundleName"]
            .into_iter()
            .filter_map(|key| bundle.objectForInfoDictionaryKey(&NSString::from_str(key)))
            .filter_map(|value| value.downcast::<NSString>().ok());
        first_name(names, || NSProcessInfo::processInfo().processName())
    }

    /// The first of `names` with more than white space, else `process`'s
    /// name (asked only then), each read checked ([`utf8_of`]): a name with
    /// no UTF-8 form is passed over, as an empty one is, and a process name
    /// with none is empty.
    pub(super) fn first_name(
        names: impl IntoIterator<Item = Retained<NSString>>,
        process: impl FnOnce() -> Retained<NSString>,
    ) -> String {
        names
            .into_iter()
            .filter_map(|name| utf8_of(&name, str::to_owned))
            .find(|name| !name.trim().is_empty())
            .unwrap_or_else(|| utf8_of(&process(), str::to_owned).unwrap_or_default())
    }

    /// An item titled `title` that sends `action` along the responder chain
    /// (or nothing), on `shortcut` if it has one.
    fn item(
        mtm: MainThreadMarker,
        title: &str,
        action: Option<Sel>,
        shortcut: Option<Shortcut>,
    ) -> Retained<NSMenuItem> {
        let spelled = shortcut.and_then(key_equivalent);
        let key = spelled.map_or_else(String::new, |(c, _)| String::from(c));
        // SAFETY: AppKit's initializer, with a fresh allocation and non-nil
        // title and key strings. Every action passed here is an action
        // method taking the sender and returning nothing: AppKit's own, and
        // `kuiCommand:` and `kuiQuit:`, which this crate's receivers
        // implement so. With no target, AppKit sends the action to a
        // responder that implements it, or greys the item.
        let item = unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                mtm.alloc(),
                &NSString::from_str(title),
                action,
                &NSString::from_str(&key),
            )
        };
        if let Some((_, modifiers)) = spelled {
            item.setKeyEquivalentModifierMask(modifier_mask(modifiers));
        }
        item
    }

    /// Take `submenu` from the item that holds it, in the main menu or a
    /// menu under it at any depth, if one does: AppKit raises when a menu
    /// that is one item's submenu is given to another. A holder outside the
    /// main menu is not looked for: the bar owns the app's menus.
    /// (`supermenu` would find any holder, but AppKit does not retain it,
    /// so an item kept alive past its menu leaves it dangling.)
    fn detach(app: &NSApplication, submenu: &NSMenu) {
        if let Some(main) = app.mainMenu() {
            detach_in(&main, submenu);
        }
    }

    /// Whether `menu`, or a menu under it, held `submenu`, now taken from
    /// it. Menus form a tree (a menu has one holder), so this ends.
    fn detach_in(menu: &NSMenu, submenu: &NSMenu) -> bool {
        // -1 when it is not there; `itemAtIndex:` raises out of range.
        let found = menu.indexOfItemWithSubmenu(Some(submenu));
        if found >= 0
            && let Some(holder) = menu.itemAtIndex(found)
        {
            holder.setSubmenu(None);
            return true;
        }
        (0..menu.numberOfItems()).any(|at| {
            menu.itemAtIndex(at)
                .and_then(|item| item.submenu())
                .is_some_and(|under| detach_in(&under, submenu))
        })
    }

    /// A menu titled `title`. AppKit finds the Edit and Window menus by
    /// their titles.
    fn titled(mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
        NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title))
    }

    /// The app's items of one menu, placed by the bar's index, and the
    /// records its retitled items join.
    type Own<'a> = (&'a [Item], &'a CommandIndex, &'a mut Records);

    /// Add the app's `items` to `menu`, each sending `kuiCommand:` with its
    /// tag, placed by the bar's `index`, under its title and hint; a
    /// retitled one joins the bar's `records` at its entry.
    fn add_own(mtm: MainThreadMarker, menu: &NSMenu, (items, index, records): Own<'_>) {
        for own in items {
            let Some(id) = own.id() else {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            };
            let title = shown_title(own);
            let added = item(mtm, &title, Some(sel!(kuiCommand:)), own.shortcut());
            added.setTag(ItemTag::of(id, index).tag());
            menu.addItem(&added);
            if let Some(entry) = index.title_entry(id) {
                records.app(entry, added, own);
            }
        }
    }

    /// The app menu and the items its drop needs.
    struct AppMenu {
        menu: Retained<NSMenu>,
        /// Quit, which sends the quit action to its target.
        quit: Retained<NSMenuItem>,
        /// Services, which opens the application's Services menu.
        services: Retained<NSMenuItem>,
    }

    /// The app menu, with the app's `items` after About (placed by the
    /// bar's index, its retitled ones joining the records), and its Quit
    /// item, which sends `quit`'s action to its target.
    fn app_menu(
        mtm: MainThreadMarker,
        app: &NSApplication,
        name: &str,
        own: Own<'_>,
        quit: (&AnyObject, Sel),
    ) -> AppMenu {
        let [hide, hide_others, quit_chord] = Menu::APP_CHORDS;
        let menu = titled(mtm, name);
        let about = own_words::about(name);
        menu.addItem(&item(
            mtm,
            &about,
            Some(sel!(orderFrontStandardAboutPanel:)),
            None,
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        if !own.0.is_empty() {
            add_own(mtm, &menu, own);
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        // AppKit keeps the Services menu it was first given. A menu that is
        // one item's submenu cannot be another's (AppKit raises), so it is
        // taken from any item under the main menu that still holds it, as
        // winit's menu would. A dropped bar's drop freed it.
        let services = app
            .servicesMenu()
            .unwrap_or_else(|| titled(mtm, own_words::SERVICES.source()));
        detach(app, &services);
        let opener = item(mtm, own_words::SERVICES.source(), None, None);
        opener.setSubmenu(Some(&services));
        menu.addItem(&opener);
        app.setServicesMenu(Some(&services));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let hide_title = own_words::hide(name);
        menu.addItem(&item(mtm, &hide_title, Some(sel!(hide:)), Some(hide)));
        menu.addItem(&item(
            mtm,
            own_words::HIDE_OTHERS.source(),
            Some(sel!(hideOtherApplications:)),
            Some(hide_others),
        ));
        menu.addItem(&item(
            mtm,
            own_words::SHOW_ALL.source(),
            Some(sel!(unhideAllApplications:)),
            None,
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit_title = own_words::quit(name);
        let (target, action) = quit;
        let quit_item = item(mtm, &quit_title, Some(action), Some(quit_chord));
        // SAFETY: the target implements the action and is never released;
        // the item keeps it unretained.
        unsafe { quit_item.setTarget(Some(target)) };
        menu.addItem(&quit_item);
        AppMenu {
            menu,
            quit: quit_item,
            services: opener,
        }
    }

    /// The Edit menu; its Undo and Redo join the bar's `records`.
    fn edit_menu(mtm: MainThreadMarker, records: &mut Records) -> Retained<NSMenu> {
        let [undo, redo, cut, copy, paste, select_all] = Menu::EDIT_CHORDS;
        let menu = titled(mtm, own_words::EDIT.source());
        let undo = item(
            mtm,
            menu_titles::edit_title(true),
            Some(sel!(undo:)),
            Some(undo),
        );
        let redo = item(
            mtm,
            menu_titles::edit_title(false),
            Some(sel!(redo:)),
            Some(redo),
        );
        menu.addItem(&undo);
        menu.addItem(&redo);
        records.edit(undo, redo);
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(
            mtm,
            own_words::CUT.source(),
            Some(sel!(cut:)),
            Some(cut),
        ));
        menu.addItem(&item(
            mtm,
            own_words::COPY.source(),
            Some(sel!(copy:)),
            Some(copy),
        ));
        menu.addItem(&item(
            mtm,
            own_words::PASTE.source(),
            Some(sel!(paste:)),
            Some(paste),
        ));
        menu.addItem(&item(
            mtm,
            own_words::SELECT_ALL.source(),
            Some(sel!(selectAll:)),
            Some(select_all),
        ));
        menu
    }

    /// The Window menu.
    fn window_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
        let [minimize, close] = Menu::WINDOW_CHORDS;
        let menu = titled(mtm, own_words::WINDOW.source());
        menu.addItem(&item(
            mtm,
            own_words::MINIMIZE.source(),
            Some(sel!(performMiniaturize:)),
            Some(minimize),
        ));
        menu.addItem(&item(
            mtm,
            own_words::ZOOM.source(),
            Some(sel!(performZoom:)),
            None,
        ));
        menu.addItem(&item(
            mtm,
            own_words::CLOSE.source(),
            Some(sel!(performClose:)),
            Some(close),
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(
            mtm,
            own_words::BRING_ALL_TO_FRONT.source(),
            Some(sel!(arrangeInFront:)),
            None,
        ));
        menu
    }

    /// One of the app's menus.
    fn own_menu(mtm: MainThreadMarker, title: &str, own: Own<'_>) -> Retained<NSMenu> {
        let menu = titled(mtm, title);
        add_own(mtm, &menu, own);
        menu
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{
        CommandId, CommandIndex, Item, Menu, Modifiers, NamedKey, Shortcut, ShortcutKey,
        assert_bar, check_bar,
    };

    use super::{CommandWords, ItemTag, key_equivalent, shown_title};

    /// A tag names its item and back, its id and its places among the
    /// bar's gated and checkable items; 0, an item's default, names none,
    /// nor does a tag with a place past 64 or a bit past the three fields.
    #[test]
    fn a_tag_names_its_item() {
        const fn items<const N: usize>() -> [Item; N] {
            let mut items = [Item::SEPARATOR; N];
            let mut i = 0;
            while i < N {
                let item = Item::new("Item", CommandId(i as u16 + 100));
                items[i] = match i % 3 {
                    0 => item.gated(),
                    1 => item.checkable(),
                    _ => item.gated().checkable(),
                };
                i += 1;
            }
            items
        }
        const ITEMS: [Item; 96] = items();
        let index = check_bar(&[Menu::app(&[]), Menu::new("Many", &ITEMS)]).expect("a bar");
        for item in ITEMS {
            let id = item.id().expect("an item");
            let tag = ItemTag::of(id, &index);
            assert_eq!(tag.gated, index.gated_bit(id), "{id:?}");
            assert_eq!(tag.checkable, index.checkable_bit(id), "{id:?}");
            assert_eq!(ItemTag::from_tag(tag.tag()), Some(tag), "{id:?}");
        }
        let last = ItemTag::of(CommandId(195), &index);
        assert_eq!(
            (last.gated, last.checkable),
            (Some(63), Some(63)),
            "the 64th"
        );
        let none = &CommandIndex::EMPTY;
        for id in [0, 1, 41, u16::MAX] {
            let tag = ItemTag::of(CommandId(id), none);
            assert_eq!((tag.gated, tag.checkable), (None, None));
            assert_eq!(ItemTag::from_tag(tag.tag()), Some(tag));
        }
        assert_eq!(ItemTag::of(CommandId(0), none).tag(), 1, "tags start at 1");
        let past = |shift: u32| 1 | 65 << shift;
        for bad in [
            0,
            -1,
            0x1_0001,
            past(17),
            past(24),
            1 << 31,
            isize::MAX,
            isize::MIN,
        ] {
            assert_eq!(ItemTag::from_tag(bad), None, "{bad:#x}");
        }
    }

    /// A place past the bar's 64 is refused as the tag is made, in a debug
    /// build (63 is the control, in `a_tag_names_its_item`).
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "an item's place is below 64")]
    fn a_place_past_64_is_refused() {
        let _ = ItemTag {
            id: CommandId(1),
            gated: None,
            checkable: Some(64),
        }
        .tag();
    }

    /// The window's words answer for each item by its places: an item that
    /// is not gated is always enabled, one that is not checkable shows no
    /// check mark either way.
    #[test]
    fn the_words_answer_by_the_item_s_places() {
        let words = CommandWords::new();
        let tag = |gated, checkable| ItemTag {
            id: CommandId(1),
            gated,
            checkable,
        };
        assert_eq!(
            words.item(tag(Some(5), Some(9))),
            (true, Some(false)),
            "at first"
        );
        words.publish(!(1 << 5), 1 << 9);
        assert_eq!(words.item(tag(Some(5), Some(9))), (false, Some(true)));
        assert_eq!(
            words.item(tag(Some(4), Some(8))),
            (true, Some(false)),
            "its neighbours"
        );
        assert_eq!(words.item(tag(None, None)), (true, None), "neither");
        let both = tag(Some(5), Some(9));
        assert_eq!(
            (words.enabled(both), words.checked(both)),
            words.item(both),
            "each answer alone"
        );
        words.publish(0, u64::MAX);
        assert_eq!(
            words.item(tag(None, Some(0))),
            (true, Some(true)),
            "never gated"
        );
    }

    /// A hint follows the title in parentheses; an item with none shows its
    /// title alone.
    #[test]
    fn a_hint_follows_the_title() {
        let buy = Item::new("Buy", CommandId(1));
        assert_eq!(shown_title(&buy.hint("B")), "Buy (B)");
        assert_eq!(shown_title(&buy.hint("⇧B")), "Buy (⇧B)");
        assert_eq!(shown_title(&buy), "Buy", "the control");
        const BAR: kui_types::CheckedBar =
            assert_bar(&[Menu::app(&[Item::new("Buy", CommandId(1)).hint("B")])]);
        assert_eq!(BAR.menus()[0].items()[0].hint_text(), Some("B"));
    }

    /// Function keys are AppKit's `NSF1FunctionKey` onwards, and the named
    /// keys its own characters.
    #[test]
    fn keys_are_spelled_as_appkit_spells_them() {
        let primary = Modifiers::PRIMARY;
        let spelled = |key| {
            key_equivalent(Shortcut::new(key, primary)).map(|(c, modifiers)| {
                assert_eq!(modifiers, primary, "{key:?}: the modifiers kept");
                u32::from(c)
            })
        };
        assert_eq!(spelled(ShortcutKey::Char(',')), Some(0x2C));
        assert_eq!(spelled(ShortcutKey::Function(1)), Some(0xF704));
        assert_eq!(spelled(ShortcutKey::Function(5)), Some(0xF708));
        assert_eq!(spelled(ShortcutKey::Function(20)), Some(0xF717));
        assert_eq!(spelled(ShortcutKey::Function(0)), None, "no F0");
        assert_eq!(spelled(ShortcutKey::Function(21)), None, "past F20");
        for (key, code) in [
            (NamedKey::Enter, 0x0D),
            (NamedKey::Backspace, 0x08),
            (NamedKey::Delete, 0xF728),
            (NamedKey::ArrowUp, 0xF700),
            (NamedKey::ArrowDown, 0xF701),
            (NamedKey::ArrowLeft, 0xF702),
            (NamedKey::ArrowRight, 0xF703),
            (NamedKey::Home, 0xF729),
            (NamedKey::End, 0xF72B),
            (NamedKey::PageUp, 0xF72C),
            (NamedKey::PageDown, 0xF72D),
        ] {
            assert_eq!(spelled(ShortcutKey::Named(key)), Some(code), "{key:?}");
        }
    }

    /// The host spells exactly the named keys a bar takes: every key the
    /// one `NamedKey` names ([`NamedKey::ALL`], so a key added later is
    /// here too), alone with the primary modifier, has a key equivalent
    /// here when kui-types' check takes it, and none when it refuses it.
    #[test]
    fn the_host_spells_the_named_keys_a_bar_takes() {
        let primary = Modifiers::PRIMARY;
        let item = Item::new("Act", CommandId(10));
        for &key in NamedKey::ALL {
            let bar = [Menu::app(Box::leak(Box::new([item.named(key, primary)])))];
            let spelled = key_equivalent(Shortcut::new(ShortcutKey::Named(key), primary));
            assert_eq!(check_bar(&bar).is_ok(), spelled.is_some(), "{key:?}");
        }
    }

    /// A letter held with Shift is its upper case without Shift, as AppKit
    /// reads it; every other key keeps Shift.
    #[test]
    fn a_shifted_letter_is_spelled_in_upper_case() {
        let shifted = Modifiers::PRIMARY.with(Modifiers::SHIFT);
        let spell = |key| key_equivalent(Shortcut::new(key, shifted));
        assert_eq!(
            spell(ShortcutKey::Char('z')),
            Some(('Z', Modifiers::PRIMARY))
        );
        assert_eq!(
            spell(ShortcutKey::Function(5)),
            Some(('\u{F708}', shifted)),
            "a function key keeps Shift"
        );
        assert_eq!(
            spell(ShortcutKey::Named(NamedKey::ArrowLeft)),
            Some(('\u{F702}', shifted))
        );
        let plain = key_equivalent(Shortcut::char('z', Modifiers::PRIMARY));
        assert_eq!(plain, Some(('z', Modifiers::PRIMARY)), "the control");
    }

    /// The app's name reads each name checked (F-754): one with no UTF-8
    /// form (a lone surrogate) is passed over for the next, as one of white
    /// space is; the process's name is asked only when no name reads, and
    /// one with no UTF-8 form is empty. The unchecked conversion sliced the
    /// name's NULL `UTF8String`: an abort.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_app_s_name_passes_over_one_with_no_utf8_form() {
        use objc2_06::rc::Retained;
        use objc2_foundation_03::NSString;

        use super::mac::first_name;
        use crate::ns_string::of_units;
        use crate::ns_string::testing::assert_lone;

        let lone = of_units(&[0xD800]);
        assert_lone(Some(&lone), "the name");
        let named = |name: &str| NSString::from_str(name);
        let unasked = || -> Retained<NSString> { unreachable!("the process's name asked") };
        assert_eq!(first_name([named("Real"), lone.clone()], unasked), "Real");
        assert_eq!(
            first_name([lone.clone(), named(" "), named("Real")], unasked),
            "Real"
        );
        assert_eq!(first_name([lone.clone()], || named("process")), "process");
        assert_eq!(first_name(std::iter::empty(), || lone.clone()), "");
    }

    /// The primary modifier is Command, Alt Option and Meta Control.
    #[cfg(target_os = "macos")]
    #[test]
    fn modifiers_map_to_appkit_s() {
        use kui_types::Modifiers;
        use objc2_app_kit_03::NSEventModifierFlags as Flags;

        use super::mac::modifier_mask;

        assert_eq!(modifier_mask(Modifiers::PRIMARY), Flags::Command);
        assert_eq!(modifier_mask(Modifiers::SHIFT), Flags::Shift);
        assert_eq!(modifier_mask(Modifiers::ALT), Flags::Option);
        assert_eq!(modifier_mask(Modifiers::META), Flags::Control);
        assert_eq!(modifier_mask(Modifiers::NONE), Flags::empty());
        let all = Modifiers::PRIMARY
            .with(Modifiers::SHIFT)
            .with(Modifiers::ALT)
            .with(Modifiers::META);
        assert_eq!(
            modifier_mask(all),
            Flags::Command | Flags::Shift | Flags::Option | Flags::Control
        );
    }
}
