//! The menu bar, built from the bar an app declares.
//!
//! [`MenuBar::install`] builds the native menus once, on the main thread,
//! from a bar [`kui_types::check_bar`] accepts, and makes them the
//! application's: its main menu, its Window menu and its Services menu.
//! The runner turns winit's own menu off, so this is the only one.
//! - **The app menu:** About, the app's own items, Services, Hide (Cmd-H),
//!   Hide Others (Option-Cmd-H), Show All and Quit (Cmd-Q).
//! - **Edit:** Undo (Cmd-Z), Redo (Shift-Cmd-Z), Cut, Copy, Paste and
//!   Select All (Cmd-X, Cmd-C, Cmd-V, Cmd-A).
//! - **Window:** Minimize (Cmd-M), Zoom, Close (Cmd-W) and Bring All to
//!   Front; AppKit adds the window list.
//! - **The app's menus,** where the bar lists them.
//!
//! The built-in items hold exactly the chords [`Menu::built_in_chords`]
//! lists, the ones the bar's rules keep free.
//!
//! **Where an item's action goes.** Every item but Quit has no target, so
//! AppKit sends its action along the responder chain: the key window's
//! first responder and its window, the main window's, then the
//! application and its delegate. So a key panel's field editor takes Cut,
//! Copy and Paste. An app's item sends `kuiCommand:` with its [`tag`]. An
//! item no responder answers, or whose responder refuses it
//! (`validateMenuItem:`), is greyed, and the menu still takes its chord and
//! sends nothing: the chord never reaches the window as a key
//! (`tests/menu_bar.rs`, `chords_reach_their_actions`). Quit sends
//! `kuiQuit:` to the [`QuitRequests`]' target, which the bar owns: no item
//! sends AppKit's `terminate:`.
//!
//! **The app's name,** in About, Hide and Quit, is the bundle's
//! `CFBundleDisplayName`, else its `CFBundleName`, else the process's name.
//! **Window tabbing** is off for the process: AppKit adds no tab items and
//! merges no windows into tabs.
//!
//! **Cost.** Building it allocates (about 30 items and their strings), once
//! at start; dropping it releases them. Nothing per frame.

use kui_types::{CommandId, Menu, Modifiers, NamedKey, Shortcut, ShortcutKey};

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
    /// Build `bar`, which must keep [`kui_types::check_bar`]'s rules, and
    /// make it the application's menus, its Quit sending to `quit`'s
    /// target. One bar at a time: the menus are the process's. Requests
    /// exist only on the main thread, so this runs there.
    pub fn install(bar: &[Menu], quit: QuitRequests) -> Self {
        debug_assert!(kui_types::check_bar(bar).is_ok(), "the bar breaks a rule");
        Self {
            #[cfg(target_os = "macos")]
            _menus: mac::Built::new(bar, &quit),
            quit,
        }
    }
}

/// The tag an app's item `id` carries: `id` plus one, since an item's tag
/// defaults to 0.
pub const fn tag(id: CommandId) -> isize {
    id.0 as isize + 1
}

/// The app's item a [`tag`] names, if it names one.
pub const fn command(tag: isize) -> Option<CommandId> {
    match tag {
        1..=0x1_0000 => Some(CommandId((tag - 1) as u16)),
        _ => None,
    }
}

/// The key equivalent and modifiers AppKit spells `shortcut` with; `None`
/// for a key this host does not know.
///
/// AppKit ignores Shift in the modifiers of a character key and reads it
/// from the character's case, so a letter held with Shift is spelled in
/// upper case, without Shift: `tests/menu_bar.rs` presses Redo's
/// Shift-Cmd-Z, which AppKit does not take when it is spelled `z` with the
/// Shift mask.
/// [`kui_types::check_bar`] refuses Shift with the other character keys.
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
        NamedKey::Enter => Some('\r'),
        // `NSBackspaceCharacter`: AppKit matches the Delete key's
        // `NSDeleteCharacter` to it, and shows the key's symbol.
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
    use kui_types::{Item, Menu, Modifiers, Shortcut};
    use objc2_06::rc::Retained;
    use objc2_06::runtime::{AnyObject, Sel};
    use objc2_06::{MainThreadMarker, sel};
    use objc2_app_kit_03::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem, NSWindow};
    use objc2_foundation_03::{NSBundle, NSProcessInfo, NSString};

    use super::{QuitRequests, key_equivalent, tag};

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
        /// The main menu; it holds the others.
        _main: Retained<NSMenu>,
        /// The app menu's Quit, whose target the drop clears.
        quit: Option<Retained<NSMenuItem>>,
        /// The app menu's Services item, whose submenu the drop takes back.
        services: Option<Retained<NSMenuItem>>,
    }

    impl Built {
        pub(super) fn new(bar: &[Menu], quit: &QuitRequests) -> Self {
            let mtm = quit.main_thread();
            let (target, action) = quit.quit_item();
            let app = NSApplication::sharedApplication(mtm);
            let name = app_name();
            let main = NSMenu::new(mtm);
            let (mut quit, mut services) = (None, None);
            for menu in bar {
                let (title, submenu) = match *menu {
                    Menu::App(items) => {
                        let built = app_menu(mtm, &app, &name, items, (target, action));
                        quit = Some(built.quit);
                        services = Some(built.services);
                        (name.as_str(), built.menu)
                    }
                    Menu::Edit => ("Edit", edit_menu(mtm)),
                    Menu::Window => {
                        let submenu = window_menu(mtm);
                        app.setWindowsMenu(Some(&submenu));
                        ("Window", submenu)
                    }
                    Menu::Own { title, items } => (title, own_menu(mtm, title, items)),
                    _ => continue,
                };
                let opener = NSMenuItem::new(mtm);
                opener.setTitle(&NSString::from_str(title));
                opener.setSubmenu(Some(&submenu));
                main.addItem(&opener);
            }
            app.setMainMenu(Some(&main));
            NSWindow::setAllowsAutomaticWindowTabbing(false, mtm);
            Self {
                mtm,
                _main: main,
                quit,
                services,
            }
        }
    }

    impl Drop for Built {
        fn drop(&mut self) {
            if let Some(quit) = &self.quit {
                // SAFETY: an item with no action sends nothing.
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

    /// The app's name, as its menu shows it.
    fn app_name() -> String {
        let bundle = NSBundle::mainBundle();
        ["CFBundleDisplayName", "CFBundleName"]
            .into_iter()
            .filter_map(|key| bundle.objectForInfoDictionaryKey(&NSString::from_str(key)))
            .filter_map(|value| value.downcast::<NSString>().ok())
            .map(|name| name.to_string())
            .find(|name| !name.trim().is_empty())
            .unwrap_or_else(|| NSProcessInfo::processInfo().processName().to_string())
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
        // SAFETY: AppKit's initializer. With no target, AppKit sends the
        // action to a responder that implements it, or greys the item.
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

    /// A menu titled `title`. AppKit finds the Edit and Window menus by
    /// their titles.
    fn titled(mtm: MainThreadMarker, title: &str) -> Retained<NSMenu> {
        NSMenu::initWithTitle(mtm.alloc(), &NSString::from_str(title))
    }

    /// Add the app's `items` to `menu`, each sending `kuiCommand:` with its
    /// tag.
    fn add_own(mtm: MainThreadMarker, menu: &NSMenu, items: &[Item]) {
        for own in items {
            let Some(id) = own.id() else {
                menu.addItem(&NSMenuItem::separatorItem(mtm));
                continue;
            };
            let added = item(mtm, own.title(), Some(sel!(kuiCommand:)), own.shortcut());
            added.setTag(tag(id));
            menu.addItem(&added);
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

    /// The app menu, with the app's `items` after About, and its Quit item,
    /// which sends `quit`'s action to its target.
    fn app_menu(
        mtm: MainThreadMarker,
        app: &NSApplication,
        name: &str,
        items: &[Item],
        quit: (&AnyObject, Sel),
    ) -> AppMenu {
        let [hide, hide_others, quit_chord] = Menu::app(&[]).built_in_chords() else {
            unreachable!("the app menu's built-in chords are Hide, Hide Others and Quit")
        };
        let menu = titled(mtm, name);
        let about = format!("About {name}");
        menu.addItem(&item(
            mtm,
            &about,
            Some(sel!(orderFrontStandardAboutPanel:)),
            None,
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        if !items.is_empty() {
            add_own(mtm, &menu, items);
            menu.addItem(&NSMenuItem::separatorItem(mtm));
        }
        // AppKit keeps the Services menu it was first given (an earlier
        // bar's drop freed it).
        let services = app
            .servicesMenu()
            .unwrap_or_else(|| titled(mtm, "Services"));
        let opener = item(mtm, "Services", None, None);
        opener.setSubmenu(Some(&services));
        menu.addItem(&opener);
        app.setServicesMenu(Some(&services));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let hide_title = format!("Hide {name}");
        menu.addItem(&item(mtm, &hide_title, Some(sel!(hide:)), Some(*hide)));
        menu.addItem(&item(
            mtm,
            "Hide Others",
            Some(sel!(hideOtherApplications:)),
            Some(*hide_others),
        ));
        menu.addItem(&item(
            mtm,
            "Show All",
            Some(sel!(unhideAllApplications:)),
            None,
        ));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        let quit_title = format!("Quit {name}");
        let (target, action) = quit;
        let quit_item = item(mtm, &quit_title, Some(action), Some(*quit_chord));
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

    /// The Edit menu.
    fn edit_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
        let [undo, redo, cut, copy, paste, select_all] = Menu::Edit.built_in_chords() else {
            unreachable!("Edit's built-in chords are its six items'")
        };
        let menu = titled(mtm, "Edit");
        menu.addItem(&item(mtm, "Undo", Some(sel!(undo:)), Some(*undo)));
        menu.addItem(&item(mtm, "Redo", Some(sel!(redo:)), Some(*redo)));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(mtm, "Cut", Some(sel!(cut:)), Some(*cut)));
        menu.addItem(&item(mtm, "Copy", Some(sel!(copy:)), Some(*copy)));
        menu.addItem(&item(mtm, "Paste", Some(sel!(paste:)), Some(*paste)));
        menu.addItem(&item(
            mtm,
            "Select All",
            Some(sel!(selectAll:)),
            Some(*select_all),
        ));
        menu
    }

    /// The Window menu.
    fn window_menu(mtm: MainThreadMarker) -> Retained<NSMenu> {
        let [minimize, close] = Menu::Window.built_in_chords() else {
            unreachable!("Window's built-in chords are Minimize's and Close's")
        };
        let menu = titled(mtm, "Window");
        menu.addItem(&item(
            mtm,
            "Minimize",
            Some(sel!(performMiniaturize:)),
            Some(*minimize),
        ));
        menu.addItem(&item(mtm, "Zoom", Some(sel!(performZoom:)), None));
        menu.addItem(&item(mtm, "Close", Some(sel!(performClose:)), Some(*close)));
        menu.addItem(&NSMenuItem::separatorItem(mtm));
        menu.addItem(&item(
            mtm,
            "Bring All to Front",
            Some(sel!(arrangeInFront:)),
            None,
        ));
        menu
    }

    /// One of the app's menus.
    fn own_menu(mtm: MainThreadMarker, title: &str, items: &[Item]) -> Retained<NSMenu> {
        let menu = titled(mtm, title);
        add_own(mtm, &menu, items);
        menu
    }
}

#[cfg(test)]
mod tests {
    use kui_types::{CommandId, Modifiers, NamedKey, Shortcut, ShortcutKey};

    use super::{command, key_equivalent, tag};

    /// A tag names its id and back; 0, an item's default, names none.
    #[test]
    fn a_tag_names_its_item() {
        for id in [0, 1, 41, u16::MAX] {
            assert_eq!(command(tag(CommandId(id))), Some(CommandId(id)));
        }
        assert_eq!(tag(CommandId(0)), 1, "tags start at 1");
        for bad in [0, -1, 0x1_0001, isize::MAX, isize::MIN] {
            assert_eq!(command(bad), None, "{bad}");
        }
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
