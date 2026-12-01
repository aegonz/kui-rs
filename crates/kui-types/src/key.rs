//! The keys that have a name: one vocabulary for the host's key events,
//! the core's and a menu's shortcuts.
//!
//! The host names a key event's logical key with it, the core dispatches
//! that key, and a menu item names its shortcut's key with it, so a
//! shortcut and the key event that presses it name the same key. That is
//! why the type lives here, where all three can name it.

/// Declares [`NamedKey`] and [`NamedKey::ALL`] from one list of keys, so a
/// key added to the enum is in `ALL` too, and a test that loops over `ALL`
/// (kui-host's spelling of a bar's keys) meets it.
macro_rules! named_keys {
    (
        $(#[$meta:meta])*
        pub enum NamedKey {
            $($(#[$doc:meta])* $key:ident,)*
        }
    ) => {
        $(#[$meta])*
        pub enum NamedKey {
            $($(#[$doc])* $key,)*
        }

        impl NamedKey {
            /// Every named key, in the order declared: `ALL[i] as usize`
            /// is `i`.
            pub const ALL: &'static [Self] = &[$(Self::$key),*];
        }
    };
}

named_keys! {
    /// A logical key with a name, W3C's for it (UI Events `key` values): a key
    /// that types no character, or whose character is not what it means.
    ///
    /// It is the key as the layout gives it, not the key's place on the
    /// keyboard. A keypad key is not named here: a keypad digit arrives as its
    /// character (`'1'`), and the keypad's own keys are told apart by their
    /// place, not by this name. A function key past F20 is not named either:
    /// a Mac keyboard has none.
    ///
    /// New keys may be added, so a match outside this crate needs a wildcard
    /// arm.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    #[non_exhaustive]
    pub enum NamedKey {
        /// Alt (Option on a Mac).
        Alt,
        /// Caps Lock.
        CapsLock,
        /// Control.
        Control,
        /// Shift.
        Shift,
        /// Super: Command on a Mac, the Windows key on a PC.
        Super,
        /// Enter: the main keyboard's Return key, or the keypad's Enter (a
        /// menu shortcut's Enter is Return's alone, [`crate::ShortcutKey::Named`]).
        Enter,
        /// Tab.
        Tab,
        /// The space bar.
        Space,
        /// Up arrow.
        ArrowUp,
        /// Down arrow.
        ArrowDown,
        /// Left arrow.
        ArrowLeft,
        /// Right arrow.
        ArrowRight,
        /// Home.
        Home,
        /// End.
        End,
        /// Page Up.
        PageUp,
        /// Page Down.
        PageDown,
        /// Backspace, the key that deletes backward (the Delete key on a Mac).
        Backspace,
        /// Delete, the key that deletes forward (Forward Delete on a Mac).
        Delete,
        /// Insert.
        Insert,
        /// Escape.
        Escape,
        /// F1.
        F1,
        /// F2.
        F2,
        /// F3.
        F3,
        /// F4.
        F4,
        /// F5.
        F5,
        /// F6.
        F6,
        /// F7.
        F7,
        /// F8.
        F8,
        /// F9.
        F9,
        /// F10.
        F10,
        /// F11.
        F11,
        /// F12.
        F12,
        /// F13. F13 to F20 are what a macro pad or a button array sends.
        F13,
        /// F14.
        F14,
        /// F15.
        F15,
        /// F16.
        F16,
        /// F17.
        F17,
        /// F18.
        F18,
        /// F19.
        F19,
        /// F20.
        F20,
        /// Num Lock.
        NumLock,
        /// Scroll Lock.
        ScrollLock,
        /// Print Screen.
        PrintScreen,
        /// Pause.
        Pause,
        /// The context menu key.
        ContextMenu,
    }
}

impl NamedKey {
    /// The function keys, F1 to F20, in order.
    pub const FUNCTION: [Self; 20] = [
        Self::F1,
        Self::F2,
        Self::F3,
        Self::F4,
        Self::F5,
        Self::F6,
        Self::F7,
        Self::F8,
        Self::F9,
        Self::F10,
        Self::F11,
        Self::F12,
        Self::F13,
        Self::F14,
        Self::F15,
        Self::F16,
        Self::F17,
        Self::F18,
        Self::F19,
        Self::F20,
    ];

    /// Function key `n`, F1 to F20; `None` for another number.
    pub const fn function(n: u8) -> Option<Self> {
        match n {
            1..=20 => Some(Self::FUNCTION[n as usize - 1]),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::NamedKey;

    /// Function key `n` is the `n`th, from F1 to F20, and no other number
    /// names one.
    #[test]
    fn function_keys_are_numbered_from_one_to_twenty() {
        assert_eq!(NamedKey::function(1), Some(NamedKey::F1));
        assert_eq!(NamedKey::function(12), Some(NamedKey::F12));
        assert_eq!(NamedKey::function(13), Some(NamedKey::F13));
        assert_eq!(NamedKey::function(20), Some(NamedKey::F20));
        assert_eq!(NamedKey::function(0), None, "no F0");
        assert_eq!(NamedKey::function(21), None, "past F20");
        for (n, key) in (1..=20).zip(NamedKey::FUNCTION) {
            assert_eq!(NamedKey::function(n), Some(key));
            assert_eq!(format!("{key:?}"), format!("F{n}"));
        }
    }

    /// `ALL` holds every key once, in the order declared, from Alt to the
    /// context menu key, with the function keys in a row.
    #[test]
    fn all_holds_every_key_once_in_order() {
        assert_eq!(NamedKey::ALL.len(), 45);
        for (i, key) in NamedKey::ALL.iter().enumerate() {
            assert_eq!(*key as usize, i, "{key:?}");
        }
        assert_eq!(NamedKey::ALL.first(), Some(&NamedKey::Alt));
        assert_eq!(NamedKey::ALL.last(), Some(&NamedKey::ContextMenu));
        let f1 = NamedKey::F1 as usize;
        assert_eq!(NamedKey::ALL[f1..f1 + 20], NamedKey::FUNCTION);
    }
}
