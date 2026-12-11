//! How the view fires a chord the menu holds (F-563).
//!
//! Through the menu's own key-equivalent search, which highlights the
//! item's menu title in the bar, or by the view's own find of the item,
//! sent with the highlight or without it. Every build takes [`ROUTE`],
//! the one switch point: `send`, the view's find with no highlight. A dev
//! build's switch picks another arm.
//!
//! F-563's window run (run-1, 2026-12-01) put a taken chord's 27-38 ms
//! before its action, and only for a chord that follows another closely (a
//! rapid pair, a held key's repeats): AppKit makes a key equivalent wait
//! while the previous one's title highlight still runs. A lone press waits
//! 0.5-4 ms. Headless, the wait follows the highlight: `menu` and `item`
//! keep 60-70 ms on the presses of a rapid burst, `send` takes under
//! 0.3 ms on every press. So the route is `send` until the owner-attended
//! window run confirms it (it also shows whether AppKit then delays the
//! next key-down's delivery, which headless cannot); a reversal is
//! [`ROUTE`]'s one line. A dev build fires the same chords each way,
//! switched at run time, and the view's search line names the arm
//! (`fire`).
//!
//! **The arms** ([`Fire`]) take the wait apart: the search and the
//! highlight, the highlight alone, or neither.
//! - `menu`: the main menu's `performKeyEquivalent:`, which finds the
//!   item, validates it, highlights its menu's title and sends its action.
//!   The other arms fall back to it when they find no item.
//! - `item`: the view finds the item itself (`find`: the first item of
//!   the main menu, depth first, whose key equivalent and modifiers
//!   `takes` the key-down), validates it as AppKit does (its target along
//!   the responder chain, then that target's `validateMenuItem:`), and
//!   asks the item's menu to send its action
//!   (`performActionForItemAtIndex:`). The menu sends it along the same
//!   chain, with the item as sender, and posts its will-send and did-send
//!   notices. No search, but the highlight: NSMenu.h says a direct call
//!   "will also highlight the menu (if present in the main menu)".
//! - `send`: as `item`, but the application sends the action
//!   (`sendAction:to:from:`): no search, no highlight and no notice. The
//!   no-flash arm, and the route ([`ROUTE`]). Its key press touches no
//!   AppKit state: `sendAction:to:from:` reads no enabled state, so the
//!   view's validation is not mirrored into the item (`item` mirrors it,
//!   as `performActionForItemAtIndex:` obeys it; `menu` leaves it to
//!   AppKit's own search, which updates the item itself).
//!
//! The view's arms fire a chord only when its key types one character
//! with its modifiers and without them, up to a letter's case (so a
//! layout whose Command layer types another character, and Option's and
//! Control's characters, are left to AppKit), and an item takes it; any
//! other chord falls back to the menu's search, and the line says so
//! (`fell_back`). So does a chord whose first item AppKit may match by
//! other rules (a hidden item it still matches, a key equivalent it may
//! localize or mirror), and one whose item validates off: AppKit
//! goes on past that item to a later one on the same chord, and its search
//! runs inside the view's offer, so a chord it takes is told. KUI's items
//! keep AppKit's default (localized), so a digit or punctuation chord
//! (Cmd-comma, Cmd-1) goes by the menu's search: the route's gain is on
//! letters and the layout-free keys. The menu's own search also fires the
//! prime (the first chord a new bar or an
//! activation offers, whose search fills the menus AppKit fills lazily
//! before the walk) and every chord while a menu fills itself (the chord
//! table is open): the find reads the bar as the walk saw it.
//!
//! **Why fire the live item, and not a detached menu.** A menu outside the
//! bar would keep AppKit's key-equivalent machinery, the part under
//! suspicion (the wait showed headless too, with no bar on screen), and
//! would need a copy of every item, kept in step with the live bar
//! (AppKit's Window and Services items, a user's App Shortcuts, the
//! window's enabled and checked bits), with the copies as senders. Firing
//! the live item takes away the search, and in `send` the highlight too:
//! the same item, sender, responder chain and validation run, and `send`
//! is the route KUI takes (it matches the chord from the live bar and
//! sends it).
//!
//! **The switch** ([`fire`]): `KUI_DEV_MENU_FIRE` ([`FIRE_VAR`]), `menu`,
//! `item` or `send` (unset: [`ROUTE`]), read once as the bar is
//! installed; [`set_fire`] changes it at run time (menu_edit's digit
//! keys). Dev builds and the `testing` feature only: a release build
//! always fires by [`ROUTE`], a constant, and [`set_fire`] does nothing
//! there.
//!
//! **Cost.** Per search the view makes, in the arms that find the item
//! (the route among them): a walk of the main menu's items (a few dozen;
//! its time, hit or miss, is the line's `find_micros`, tens of
//! microseconds), one target lookup and one validation, in place of
//! AppKit's own search, which walks the same items. The view reads the
//! chord once, for the gate and the find ([`crate::app::menu_chords::Chord`]),
//! and skips the walk where it could only miss or fall back: a chord the
//! chord table holds no item on, by its key alone (a "wild" bar, one with
//! a localizable item such as Settings… on Cmd-comma, searches every
//! character chord), goes straight to the menu's search
//! ([`crate::app::menu_chords::Gated::held`]); so does a localizable chord
//! while no item opted out of localization
//! ([`crate::app::menu_chords::ChordTable::opted_out`]). Release builds
//! read no switch; dev builds add one relaxed load.

/// How the view fires a chord it searches the menu for (module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Fire {
    /// The main menu's `performKeyEquivalent:`, with the title highlight.
    /// The other arms' fall back.
    Menu = 0,
    /// The item found by the view, its action sent by its menu
    /// (`performActionForItemAtIndex:`): no search, but the highlight.
    Item = 1,
    /// The item found by the view, its action sent by the application
    /// (`sendAction:to:from:`): no search, no highlight, no menu notice.
    /// The route ([`ROUTE`]).
    Send = 2,
}

impl Fire {
    /// Every arm, in the switch's order.
    pub const ALL: [Self; 3] = [Self::Menu, Self::Item, Self::Send];

    /// The arm a switch value names: `menu`, `item` or `send`.
    pub fn named(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fire| fire.name() == value)
    }

    /// The arm's switch value, as the search line names it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Menu => "menu",
            Self::Item => "item",
            Self::Send => "send",
        }
    }
}

/// The route: the arm every build fires a chord by, unless a dev build's
/// switch picks another (F-563). The one switch point: `send` until
/// F-563's window run confirms or reverses it (module doc).
///
/// AppKit's automatic key-equivalent localization stays on for KUI's
/// items (`allowsAutomaticKeyEquivalentLocalization`, AppKit's default),
/// as it is right on layouts other than US. So under `send` a digit or
/// punctuation chord (Cmd-comma, Cmd-1 to Cmd-9) still goes by the menu's
/// own search and flashes its menu's title, as in any native app; the
/// route's gain is on letters and the layout-free keys.
pub const ROUTE: Fire = Fire::Send;

/// The switch's environment variable: `menu`, `item` or `send`
/// ([`Fire`]); unset, [`ROUTE`]. Read in dev builds only.
pub const FIRE_VAR: &str = "KUI_DEV_MENU_FIRE";

/// The arm in force. Release builds: [`ROUTE`], a constant. Dev builds:
/// [`FIRE_VAR`] as read once ([`read_switch`]), or as [`set_fire`] last
/// set it. One relaxed load once read.
#[inline]
pub fn fire() -> Fire {
    #[cfg(not(any(debug_assertions, feature = "testing")))]
    {
        ROUTE
    }
    #[cfg(any(debug_assertions, feature = "testing"))]
    {
        switch::fire()
    }
}

/// Read the switch now, unless it was read or set already: the bar reads
/// it as it is installed, so no key-down pays the read. Release builds:
/// nothing.
#[inline]
pub fn read_switch() {
    #[cfg(any(debug_assertions, feature = "testing"))]
    let _ = switch::fire();
}

/// Set the arm from now on, from any thread (menu_edit's digit keys, the
/// tests); whether it took. Release builds keep [`ROUTE`]: false.
pub fn set_fire(fire: Fire) -> bool {
    #[cfg(any(debug_assertions, feature = "testing"))]
    {
        switch::set(fire);
        true
    }
    #[cfg(not(any(debug_assertions, feature = "testing")))]
    {
        let _ = fire;
        false
    }
}

/// The switch's store: unread, or a [`Fire`] as its `u8`.
#[cfg(any(debug_assertions, feature = "testing"))]
mod switch {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::Fire;

    static FIRE: AtomicU8 = AtomicU8::new(UNREAD);
    const UNREAD: u8 = u8::MAX;

    /// The arm, read on the first call.
    pub fn fire() -> Fire {
        match FIRE.load(Ordering::Relaxed) {
            1 => Fire::Item,
            2 => Fire::Send,
            UNREAD => {
                let read = read();
                match FIRE.compare_exchange(
                    UNREAD,
                    read as u8,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => read,
                    Err(_) => fire(),
                }
            }
            _ => Fire::Menu,
        }
    }

    /// The switch's value: [`super::FIRE_VAR`] in a dev build, the route
    /// ([`super::ROUTE`]) when unset or unknown (a warning names the
    /// values); the route in a release build with the testing hooks.
    pub(super) fn read() -> Fire {
        #[cfg(debug_assertions)]
        {
            let value = std::env::var(super::FIRE_VAR).ok();
            let fire = value.as_deref().map_or(Some(super::ROUTE), Fire::named);
            let Some(fire) = fire else {
                tracing::warn!(
                    value = value.as_deref().unwrap_or_default(),
                    "{} takes menu, item or send: {}",
                    super::FIRE_VAR,
                    super::ROUTE.name()
                );
                return super::ROUTE;
            };
            tracing::debug!(
                fire = fire.name(),
                "the menu fire switch ({})",
                super::FIRE_VAR
            );
            fire
        }
        #[cfg(not(debug_assertions))]
        {
            super::ROUTE
        }
    }

    /// Set the arm.
    pub fn set(fire: Fire) {
        FIRE.store(fire as u8, Ordering::Relaxed);
    }
}

/// A key equivalent, or a typed key-down, as the no-flash arms compare
/// them: one UTF-16 unit, and the modifiers held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Keyed {
    /// The item's key equivalent, or the key-down's characters with no
    /// modifiers but Shift.
    pub unit: u16,
    /// Command.
    pub command: bool,
    /// Option.
    pub option: bool,
    /// Control.
    pub control: bool,
    /// Shift.
    pub shift: bool,
}

/// The unit an item names for the typed `unit`.
///
/// AppKit matches some two apart: a typed Delete (U+007F) takes an item on
/// Backspace (U+0008), a typed Forward Delete (U+F728) one on U+007F
/// (Apple's spelling of it), the keypad's Enter one on Return, Shift-Tab's
/// backtab one on Tab ([`crate::app::menu::key_equivalent`]). Any other
/// unit names itself.
/// Unlike the chord table's fold ([`crate::app::menu_chords::fold`]), no
/// letter case and no mirrored pair is folded: this one matches exactly.
pub(crate) const fn item_unit(unit: u16) -> u16 {
    match unit {
        0x7F => 0x08,
        0xF728 => 0x7F,
        0x03 => 0x0D,
        0x19 => 0x09,
        _ => unit,
    }
}

/// Whether the item whose key equivalent is `item` takes the typed `key`.
///
/// As AppKit matches the chords a KUI bar holds: Command, Option and
/// Control equal, and the unit equal ([`item_unit`]). A letter is matched
/// by its case, which carries Shift (`Z` is Shift-Cmd-Z). Shift's own bit,
/// the key's or the item's, counts only for a function key (the arrows,
/// F1 to F35, Home, End, Page Up and Down, Forward Delete) and for Delete,
/// as AppKit reads it ([`crate::app::menu::key_equivalent`]):
/// Shift-Cmd-Delete does not take Cmd-Delete's item, Shift-Cmd-Return
/// does take Cmd-Return's, and an item on `z` or `[` with the Shift mask
/// takes Cmd-Z or Cmd-[ (kui-host's `tests/menu_bar.rs`,
/// `appkit_reads_shift_from_the_character`).
pub(crate) const fn takes(item: Keyed, key: Keyed) -> bool {
    let shift_counts = matches!(key.unit, 0x7F | 0x08 | 0xF700..=0xF8FF);
    item.command == key.command
        && item.option == key.option
        && item.control == key.control
        && (item.unit == key.unit || item.unit == item_unit(key.unit))
        && (!shift_counts || item.shift == key.shift)
}

/// Whether a key-down's characters, `typed`, and its characters with no
/// modifiers but Shift, `ignoring`, are one character, up to an ASCII
/// letter's case (Command may type a shifted letter in lower case). The
/// view's arms fire only such a key-down: on a layout whose Command layer
/// types another character, AppKit may match the item by that one.
pub(crate) const fn one_character(typed: u16, ignoring: u16) -> bool {
    /// `unit` in lower case when an ASCII capital.
    const fn lower(unit: u16) -> u16 {
        if matches!(unit, 0x41..=0x5A) {
            unit + 0x20
        } else {
            unit
        }
    }
    lower(typed) == lower(ignoring)
}

#[cfg(target_os = "macos")]
pub(crate) use mac::{find, fire_item};
#[cfg(all(target_os = "macos", feature = "testing"))]
#[doc(hidden)]
pub use mac::{finds, flips};

#[cfg(target_os = "macos")]
mod mac {
    use std::ops::ControlFlow;

    use objc2_06::rc::Retained;
    use objc2_06::runtime::AnyObject;
    use objc2_06::{Message, msg_send, sel};
    use objc2_app_kit_03::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuItem};

    use super::{Fire, Keyed, one_character, takes};
    use crate::app::menu_chords::{Chord, localizes, mirrors};

    /// The item a chord fires, found in the main menu ([`find`]).
    #[derive(Debug)]
    pub(crate) struct Found {
        /// The menu that holds it.
        menu: Retained<NSMenu>,
        /// Its index there.
        index: isize,
        /// The item.
        item: Retained<NSMenuItem>,
    }

    /// The deepest menu searched; deeper ones are not.
    const DEPTH: u8 = 16;

    #[cfg(feature = "testing")]
    thread_local! {
        /// The walks [`find`] started ([`finds`]).
        static FINDS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The walks of the main menu `find` started so far on this thread,
    /// for tests that check a chord is fired with no walk.
    #[cfg(feature = "testing")]
    pub fn finds() -> u32 {
        FINDS.with(std::cell::Cell::get)
    }

    #[cfg(feature = "testing")]
    thread_local! {
        /// The `setEnabled:` calls `fire_item` made ([`flips`]).
        static FLIPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// The `setEnabled:` calls the view's arms made so far on this thread.
    ///
    /// Each mirrors a chord's validation into its item: one per
    /// open-then-chord cycle on the `item` arm (an item the open greyed),
    /// none on the `send` route, whose key press changes no item's state.
    /// AppKit's own search (the `menu` arm) updates the item itself,
    /// uncounted. For tests that count a chord's AppKit calls.
    #[cfg(feature = "testing")]
    pub fn flips() -> u32 {
        FLIPS.with(std::cell::Cell::get)
    }

    /// `flags`' four modifiers and `unit` as [`Keyed`].
    fn keyed(unit: u16, flags: NSEventModifierFlags) -> Keyed {
        Keyed {
            unit,
            command: flags.contains(NSEventModifierFlags::Command),
            option: flags.contains(NSEventModifierFlags::Option),
            control: flags.contains(NSEventModifierFlags::Control),
            shift: flags.contains(NSEventModifierFlags::Shift),
        }
    }

    /// The item of `main`, the main menu, that the key-down whose chord
    /// is `chord` ([`Chord::of`], read once for the gate) fires.
    ///
    /// The first, depth first, that is not hidden and whose key equivalent
    /// [`takes`] the key-down's characters with no modifiers but Shift.
    /// `None` when no item does, and for a key-down whose characters are
    /// not one unit, or not the same character with its modifiers and
    /// without them ([`one_character`]): the caller falls back to the
    /// menu's search. `None` too when the first item that takes it is one
    /// AppKit may match otherwise, so only its search can say which item
    /// fires: a hidden item it still matches
    /// (`allowsKeyEquivalentWhenHidden`), a key equivalent it may localize
    /// to the layout ([`localizes`]) or mirror in a right-to-left interface
    /// ([`mirrors`]).
    ///
    /// A localizable chord is `None` with no walk unless `opt_out` (an item
    /// opted out of localization,
    /// [`crate::app::menu_chords::ChordTable::opted_out`]; true when the
    /// chord table cannot tell): the item that takes it has its unit, so
    /// it is one AppKit may localize.
    pub(crate) fn find(main: &NSMenu, chord: &Chord, opt_out: bool) -> Option<Found> {
        let (Some(unit), Some(typed)) = (chord.ignoring, chord.typed) else {
            return None;
        };
        if !one_character(typed, unit) || (localizes(unit) && !opt_out) {
            return None;
        }
        #[cfg(feature = "testing")]
        FINDS.with(|finds| finds.set(finds.get().wrapping_add(1)));
        let key = Keyed {
            unit,
            command: chord.mods.command(),
            option: chord.mods.option(),
            control: chord.mods.control(),
            shift: chord.shift,
        };
        match search(main, key, 0) {
            ControlFlow::Break(found) => found,
            ControlFlow::Continue(()) => None,
        }
    }

    /// [`find`]'s walk of `menu`, `depth` menus below the main menu: on to
    /// the next menu when no item takes the key, else the item, or `None`
    /// to leave the chord to AppKit's search.
    fn search(menu: &NSMenu, key: Keyed, depth: u8) -> ControlFlow<Option<Found>> {
        if depth > DEPTH {
            return ControlFlow::Continue(());
        }
        for index in 0..menu.numberOfItems() {
            let Some(item) = menu.itemAtIndex(index) else {
                continue;
            };
            let hidden = item.isHidden();
            if let Some(submenu) = item.submenu() {
                // A hidden submenu is not searched: an accepted residual
                // (MT-24's release check). An item inside it that keeps
                // its key equivalent when hidden
                // (`allowsKeyEquivalentWhenHidden`) may be the one AppKit
                // matches; then a later shown item on the same chord fires
                // here instead. KUI's bars hide no submenu, so only a bar
                // AppKit or the app changed could meet it.
                if !hidden && let done @ ControlFlow::Break(_) = search(&submenu, key, depth + 1) {
                    return done;
                }
                continue;
            }
            if hidden && !item.allowsKeyEquivalentWhenHidden() {
                continue;
            }
            let equivalent = item.keyEquivalent();
            if equivalent.length() != 1 {
                continue;
            }
            let held = keyed(
                equivalent.characterAtIndex(0),
                item.keyEquivalentModifierMask(),
            );
            if takes(held, key) {
                let other = hidden
                    || (localizes(held.unit) && item.allowsAutomaticKeyEquivalentLocalization())
                    || (mirrors(held.unit)
                        && item.allowsAutomaticKeyEquivalentMirroring()
                        && right_to_left(menu));
                return ControlFlow::Break((!other).then(|| Found {
                    menu: menu.retain(),
                    index,
                    item,
                }));
            }
        }
        ControlFlow::Continue(())
    }

    /// Whether `menu` lays out right to left (its
    /// `userInterfaceLayoutDirection`, the application's unless set), where
    /// AppKit mirrors a key equivalent that allows it.
    fn right_to_left(menu: &NSMenu) -> bool {
        // SAFETY: NSMenu's property (macOS 10.11 and later): an `NSInteger`
        // out, `NSUserInterfaceLayoutDirectionRightToLeft` being 1.
        let direction: isize = unsafe { msg_send![menu, userInterfaceLayoutDirection] };
        direction == 1
    }

    /// Fire `found` by `fire`, a no-flash arm; whether it was taken: false
    /// when the item validates off (no action, no target along the chain,
    /// or the target's validation says no), as AppKit declines it.
    ///
    /// The validation is AppKit's for a menu that enables its items: the
    /// target the application would send the action to
    /// (`targetForAction:to:from:`, the item's own or the responder
    /// chain's), then its `validateMenuItem:`, else its
    /// `validateUserInterfaceItem:`, else on. `item` ([`Fire::Item`])
    /// leaves the answer in the item's enabled state, as AppKit's
    /// validation does, because `performActionForItemAtIndex:` obeys it (an
    /// item an earlier validation greyed sends nothing): one `setEnabled:`
    /// when the last menu open left the item the other way. `send`
    /// ([`Fire::Send`], the route) does not: `sendAction:to:from:` reads no
    /// enabled state, nothing is shown during a chord, and the next open,
    /// or AppKit's own search, validates the item again; so its key press
    /// changes no item's state. A menu that does not enable its items reads
    /// the item's own enabled state. `send` sends the action to the target
    /// the validation resolved, so the responder chain is walked once (the
    /// item's own target when its menu does not enable its items).
    /// [`Fire::Menu`] fires nothing here: false; under it AppKit's own
    /// `performKeyEquivalent:` validates and updates the item, which is
    /// AppKit's, not the view's, to change.
    pub(crate) fn fire_item(app: &NSApplication, found: &Found, fire: Fire) -> bool {
        let Found { menu, index, item } = found;
        let Some(action) = item.action() else {
            return false;
        };
        let target = item.target();
        let sender: &AnyObject = item;
        let (on, to) = if menu.autoenablesItems() {
            // SAFETY: the item's own action selector, its own target (or
            // nil) and the item as sender: the call AppKit makes to
            // validate it.
            let to =
                unsafe { app.targetForAction_to_from(action, target.as_deref(), Some(sender)) };
            let on = to.as_deref().is_some_and(|to| validates(to, item));
            if fire == Fire::Item && item.isEnabled() != on {
                #[cfg(feature = "testing")]
                FLIPS.with(|flips| flips.set(flips.get().wrapping_add(1)));
                item.setEnabled(on);
            }
            (on, to)
        } else {
            (item.isEnabled(), None)
        };
        if !on {
            return false;
        }
        match fire {
            Fire::Item => menu.performActionForItemAtIndex(*index),
            Fire::Send => {
                // SAFETY: the item's own action and the item as sender, as
                // its menu sends them, to the target the validation
                // resolved (the one `sendAction:to:from:` would find from
                // the item's own), else the item's own; the action is an
                // action method (an object in, nothing out) of whoever
                // answers it.
                let to = to.as_deref().or(target.as_deref());
                let _ = unsafe { app.sendAction_to_from(action, to, Some(sender)) };
            }
            Fire::Menu => return false,
        }
        true
    }

    /// Whether `target` validates `item` on, as AppKit asks it.
    fn validates(target: &AnyObject, item: &NSMenuItem) -> bool {
        let answers = |selector| {
            // SAFETY: NSObject's method, which every object answers: a
            // selector in, a `BOOL` out.
            let answers: bool = unsafe { msg_send![target, respondsToSelector: selector] };
            answers
        };
        if answers(sel!(validateMenuItem:)) {
            // SAFETY: NSMenuItemValidation's method, which the target
            // answers: an item in, a `BOOL` out.
            return unsafe { msg_send![target, validateMenuItem: item] };
        }
        if answers(sel!(validateUserInterfaceItem:)) {
            // SAFETY: NSUserInterfaceValidations' method, which the target
            // answers: an item in, a `BOOL` out.
            return unsafe { msg_send![target, validateUserInterfaceItem: item] };
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{Fire, Keyed, item_unit, one_character, takes};
    use crate::app::menu_chords::fold;

    const fn key(unit: u16) -> Keyed {
        Keyed {
            unit,
            command: true,
            option: false,
            control: false,
            shift: false,
        }
    }

    const fn shifted(keyed: Keyed) -> Keyed {
        Keyed {
            shift: true,
            ..keyed
        }
    }

    /// Unset, a dev build's switch reads the route (F-563's one switch
    /// point), as a release build fires by it: the switch's default and the
    /// release constant are one value. Skipped when the shell set the
    /// switch.
    #[cfg(any(debug_assertions, feature = "testing"))]
    #[test]
    fn an_unset_switch_reads_the_route() {
        if std::env::var_os(super::FIRE_VAR).is_some() {
            return;
        }
        assert_eq!(super::switch::read(), super::ROUTE);
    }

    /// A release build fires by the route, a constant its switch cannot
    /// change.
    #[cfg(not(any(debug_assertions, feature = "testing")))]
    #[test]
    fn a_release_build_fires_by_the_route() {
        assert_eq!(super::fire(), super::ROUTE);
        assert!(!super::set_fire(Fire::Menu), "no switch in a release build");
        assert_eq!(super::fire(), super::ROUTE);
    }

    /// The switch's values name the three arms, and only they.
    #[test]
    fn the_switch_names_three_arms() {
        for fire in Fire::ALL {
            assert_eq!(Fire::named(fire.name()), Some(fire));
        }
        for value in ["", "Menu", "flash", "noflash", "item ", "0"] {
            assert_eq!(Fire::named(value), None, "{value:?}");
        }
    }

    /// A letter is matched by its case, which carries Shift, whatever
    /// Shift's bit says: `z` takes Cmd-Z, `Z` Shift-Cmd-Z, and neither the
    /// other.
    #[test]
    fn a_letter_matches_by_its_case() {
        let (z, upper) = (key(u16::from(b'z')), key(u16::from(b'Z')));
        assert!(takes(z, z), "Cmd-Z takes Undo");
        assert!(takes(upper, shifted(upper)), "Shift-Cmd-Z takes Redo");
        assert!(!takes(z, shifted(upper)), "Shift-Cmd-Z is not Undo");
        assert!(!takes(upper, z), "Cmd-Z is not Redo");
        assert!(takes(upper, upper), "Shift's bit ignored for a letter");
    }

    /// An item's Shift mask is left out for a character key, as AppKit
    /// leaves it out (`tests/menu_bar.rs`, `z` with Shift takes Cmd-Z): an
    /// item on `z` or `[` with Shift takes Cmd-Z or Cmd-[, and not
    /// Shift-Cmd-Z or Shift-Cmd-[, which type `Z` and `{`.
    #[test]
    fn an_items_shift_is_left_out_for_a_character() {
        let (z, open) = (key(u16::from(b'z')), key(u16::from(b'[')));
        assert!(takes(shifted(z), z), "z with Shift takes Cmd-Z");
        assert!(!takes(shifted(z), shifted(key(u16::from(b'Z')))));
        assert!(takes(shifted(open), open), "[ with Shift takes Cmd-[");
        assert!(!takes(shifted(open), shifted(key(u16::from(b'{')))));
    }

    /// A key-down is fired by the view only when it types one character
    /// with its modifiers and without them, up to a letter's case.
    #[test]
    fn one_character_up_to_a_letters_case() {
        let unit = |c: u8| u16::from(c);
        assert!(one_character(unit(b'k'), unit(b'k')));
        assert!(one_character(unit(b'z'), unit(b'Z')), "Shift-Cmd-Z");
        assert!(one_character(0x7F, 0x7F), "Delete");
        assert!(one_character(0xF702, 0xF702), "Left");
        assert!(!one_character(unit(b'c'), unit(b'j')), "a Command layer");
        assert!(!one_character(0x0B, unit(b'k')), "Control's character");
        assert!(!one_character(unit(b'['), unit(b'{')), "not a letter");
        assert!(!one_character(0x02DA, unit(b'k')), "Option's character");
    }

    /// Command, Option and Control must be equal.
    #[test]
    fn the_modifiers_must_be_equal() {
        let k = key(u16::from(b'k'));
        let (option, control) = (Keyed { option: true, ..k }, Keyed { control: true, ..k });
        let bare = Keyed {
            command: false,
            ..k
        };
        assert!(!takes(k, option), "Option");
        assert!(!takes(k, control), "Control");
        assert!(!takes(bare, k), "an item without Command");
        assert!(takes(control, control), "Control on both");
    }

    /// A typed Delete takes an item on Backspace, a typed Forward Delete
    /// one on U+007F; Shift counts for both, and for the arrows; it does
    /// not for Return.
    #[test]
    fn delete_and_function_keys_count_shift() {
        let backspace = key(0x08);
        assert!(takes(backspace, key(0x7F)), "Cmd-Delete");
        assert!(!takes(backspace, shifted(key(0x7F))), "Shift-Cmd-Delete");
        assert!(takes(key(0x7F), key(0xF728)), "Cmd-Forward Delete");
        let left = key(0xF702);
        assert!(takes(left, left));
        assert!(!takes(left, shifted(left)), "Shift-Cmd-Left");
        let enter = key(0x0D);
        assert!(takes(enter, shifted(enter)), "Shift-Cmd-Return");
        assert!(takes(enter, key(0x03)), "the keypad's Enter");
        assert!(takes(key(0x09), key(0x19)), "backtab");
    }

    /// Unlike the chord table's fold, which leans to a search, the match is
    /// exact: no mirrored pair and no letter case folds (the fold's control
    /// folds both).
    #[test]
    fn no_mirrored_pair_matches() {
        let (left, right) = (0xF702, 0xF703);
        assert_eq!(fold(left), fold(right), "the table folds the pair");
        assert!(!takes(key(left), key(right)), "Cmd-Right is not Cmd-Left");
        let (open, close) = (u16::from(b'['), u16::from(b']'));
        assert_eq!(fold(open), fold(close));
        assert!(!takes(key(open), key(close)));
        assert_eq!(fold(u16::from(b'A')), fold(u16::from(b'a')));
        assert_eq!(item_unit(u16::from(b'A')), u16::from(b'A'));
    }
}
