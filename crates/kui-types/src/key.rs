//! The keys that have a name: one vocabulary for the host's key events,
//! the core's and a menu's shortcuts.
//!
//! The host names a key event's logical key with it, the core dispatches
//! that key, and a menu item names its shortcut's key with it, so a
//! shortcut and the key event that presses it name the same key. That is
//! why the type lives here, where all three can name it.

/// A physical key on the keyboard, as a USB HID keyboard usage (page `0x07`).
///
/// Physical codes name a key's position on the keyboard independent of layout
/// or modifiers, so hotkey bindings (such as Option+letter, keypad digits,
/// or F13–F20) and press/release pairing agree across platforms and layouts.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct KeyCode(pub u16);

impl KeyCode {
    /// Letter A (`0x04`).
    pub const KEY_A: Self = Self(0x04);
    /// Letter B (`0x05`).
    pub const KEY_B: Self = Self(0x05);
    /// Letter C (`0x06`).
    pub const KEY_C: Self = Self(0x06);
    /// Letter D (`0x07`).
    pub const KEY_D: Self = Self(0x07);
    /// Letter E (`0x08`).
    pub const KEY_E: Self = Self(0x08);
    /// Letter F (`0x09`).
    pub const KEY_F: Self = Self(0x09);
    /// Letter G (`0x0A`).
    pub const KEY_G: Self = Self(0x0A);
    /// Letter H (`0x0B`).
    pub const KEY_H: Self = Self(0x0B);
    /// Letter I (`0x0C`).
    pub const KEY_I: Self = Self(0x0C);
    /// Letter J (`0x0D`).
    pub const KEY_J: Self = Self(0x0D);
    /// Letter K (`0x0E`).
    pub const KEY_K: Self = Self(0x0E);
    /// Letter L (`0x0F`).
    pub const KEY_L: Self = Self(0x0F);
    /// Letter M (`0x10`).
    pub const KEY_M: Self = Self(0x10);
    /// Letter N (`0x11`).
    pub const KEY_N: Self = Self(0x11);
    /// Letter O (`0x12`).
    pub const KEY_O: Self = Self(0x12);
    /// Letter P (`0x13`).
    pub const KEY_P: Self = Self(0x13);
    /// Letter Q (`0x14`).
    pub const KEY_Q: Self = Self(0x14);
    /// Letter R (`0x15`).
    pub const KEY_R: Self = Self(0x15);
    /// Letter S (`0x16`).
    pub const KEY_S: Self = Self(0x16);
    /// Letter T (`0x17`).
    pub const KEY_T: Self = Self(0x17);
    /// Letter U (`0x18`).
    pub const KEY_U: Self = Self(0x18);
    /// Letter V (`0x19`).
    pub const KEY_V: Self = Self(0x19);
    /// Letter W (`0x1A`).
    pub const KEY_W: Self = Self(0x1A);
    /// Letter X (`0x1B`).
    pub const KEY_X: Self = Self(0x1B);
    /// Letter Y (`0x1C`).
    pub const KEY_Y: Self = Self(0x1C);
    /// Letter Z (`0x1D`).
    pub const KEY_Z: Self = Self(0x1D);

    /// Top-row digit 1 (`0x1E`).
    pub const DIGIT_1: Self = Self(0x1E);
    /// Top-row digit 2 (`0x1F`).
    pub const DIGIT_2: Self = Self(0x1F);
    /// Top-row digit 3 (`0x20`).
    pub const DIGIT_3: Self = Self(0x20);
    /// Top-row digit 4 (`0x21`).
    pub const DIGIT_4: Self = Self(0x21);
    /// Top-row digit 5 (`0x22`).
    pub const DIGIT_5: Self = Self(0x22);
    /// Top-row digit 6 (`0x23`).
    pub const DIGIT_6: Self = Self(0x23);
    /// Top-row digit 7 (`0x24`).
    pub const DIGIT_7: Self = Self(0x24);
    /// Top-row digit 8 (`0x25`).
    pub const DIGIT_8: Self = Self(0x25);
    /// Top-row digit 9 (`0x26`).
    pub const DIGIT_9: Self = Self(0x26);
    /// Top-row digit 0 (`0x27`).
    pub const DIGIT_0: Self = Self(0x27);

    /// Main Return / Enter (`0x28`).
    pub const ENTER: Self = Self(0x28);
    /// Escape (`0x29`).
    pub const ESCAPE: Self = Self(0x29);
    /// Backspace / macOS Delete (`0x2A`).
    pub const BACKSPACE: Self = Self(0x2A);
    /// Tab (`0x2B`).
    pub const TAB: Self = Self(0x2B);
    /// Space bar (`0x2C`).
    pub const SPACE: Self = Self(0x2C);
    /// Minus / underscore (`0x2D`).
    pub const MINUS: Self = Self(0x2D);
    /// Equal / plus (`0x2E`).
    pub const EQUAL: Self = Self(0x2E);
    /// Left bracket (`0x2F`).
    pub const BRACKET_LEFT: Self = Self(0x2F);
    /// Right bracket (`0x30`).
    pub const BRACKET_RIGHT: Self = Self(0x30);
    /// Backslash (`0x31`).
    pub const BACKSLASH: Self = Self(0x31);
    /// Semicolon (`0x33`).
    pub const SEMICOLON: Self = Self(0x33);
    /// Quote / apostrophe (`0x34`).
    pub const QUOTE: Self = Self(0x34);
    /// Backquote / grave (`0x35`).
    pub const BACKQUOTE: Self = Self(0x35);
    /// Comma (`0x36`).
    pub const COMMA: Self = Self(0x36);
    /// Period (`0x37`).
    pub const PERIOD: Self = Self(0x37);
    /// Slash (`0x38`).
    pub const SLASH: Self = Self(0x38);
    /// Caps Lock (`0x39`).
    pub const CAPS_LOCK: Self = Self(0x39);

    /// Function key F1 (`0x3A`).
    pub const F1: Self = Self(0x3A);
    /// Function key F2 (`0x3B`).
    pub const F2: Self = Self(0x3B);
    /// Function key F3 (`0x3C`).
    pub const F3: Self = Self(0x3C);
    /// Function key F4 (`0x3D`).
    pub const F4: Self = Self(0x3D);
    /// Function key F5 (`0x3E`).
    pub const F5: Self = Self(0x3E);
    /// Function key F6 (`0x3F`).
    pub const F6: Self = Self(0x3F);
    /// Function key F7 (`0x40`).
    pub const F7: Self = Self(0x40);
    /// Function key F8 (`0x41`).
    pub const F8: Self = Self(0x41);
    /// Function key F9 (`0x42`).
    pub const F9: Self = Self(0x42);
    /// Function key F10 (`0x43`).
    pub const F10: Self = Self(0x43);
    /// Function key F11 (`0x44`).
    pub const F11: Self = Self(0x44);
    /// Function key F12 (`0x45`).
    pub const F12: Self = Self(0x45);

    /// Print Screen (`0x46`).
    pub const PRINT_SCREEN: Self = Self(0x46);
    /// Scroll Lock (`0x47`).
    pub const SCROLL_LOCK: Self = Self(0x47);
    /// Pause (`0x48`).
    pub const PAUSE: Self = Self(0x48);
    /// Insert (`0x49`).
    pub const INSERT: Self = Self(0x49);
    /// Home (`0x4A`).
    pub const HOME: Self = Self(0x4A);
    /// Page Up (`0x4B`).
    pub const PAGE_UP: Self = Self(0x4B);
    /// Forward Delete (`0x4C`).
    pub const DELETE: Self = Self(0x4C);
    /// End (`0x4D`).
    pub const END: Self = Self(0x4D);
    /// Page Down (`0x4E`).
    pub const PAGE_DOWN: Self = Self(0x4E);
    /// Right arrow (`0x4F`).
    pub const ARROW_RIGHT: Self = Self(0x4F);
    /// Left arrow (`0x50`).
    pub const ARROW_LEFT: Self = Self(0x50);
    /// Down arrow (`0x51`).
    pub const ARROW_DOWN: Self = Self(0x51);
    /// Up arrow (`0x52`).
    pub const ARROW_UP: Self = Self(0x52);

    /// Num Lock / Clear (`0x53`).
    pub const NUM_LOCK: Self = Self(0x53);
    /// Keypad divide (`0x54`).
    pub const NUMPAD_DIVIDE: Self = Self(0x54);
    /// Keypad multiply (`0x55`).
    pub const NUMPAD_MULTIPLY: Self = Self(0x55);
    /// Keypad subtract (`0x56`).
    pub const NUMPAD_SUBTRACT: Self = Self(0x56);
    /// Keypad add (`0x57`).
    pub const NUMPAD_ADD: Self = Self(0x57);
    /// Keypad Enter (`0x58`).
    pub const NUMPAD_ENTER: Self = Self(0x58);
    /// Keypad 1 (`0x59`).
    pub const NUMPAD_1: Self = Self(0x59);
    /// Keypad 2 (`0x5A`).
    pub const NUMPAD_2: Self = Self(0x5A);
    /// Keypad 3 (`0x5B`).
    pub const NUMPAD_3: Self = Self(0x5B);
    /// Keypad 4 (`0x5C`).
    pub const NUMPAD_4: Self = Self(0x5C);
    /// Keypad 5 (`0x5D`).
    pub const NUMPAD_5: Self = Self(0x5D);
    /// Keypad 6 (`0x5E`).
    pub const NUMPAD_6: Self = Self(0x5E);
    /// Keypad 7 (`0x5F`).
    pub const NUMPAD_7: Self = Self(0x5F);
    /// Keypad 8 (`0x60`).
    pub const NUMPAD_8: Self = Self(0x60);
    /// Keypad 9 (`0x61`).
    pub const NUMPAD_9: Self = Self(0x61);
    /// Keypad 0 (`0x62`).
    pub const NUMPAD_0: Self = Self(0x62);
    /// Keypad decimal (`0x63`).
    pub const NUMPAD_DECIMAL: Self = Self(0x63);
    /// ISO extra key between Left Shift and Z (`0x64`).
    pub const INTL_BACKSLASH: Self = Self(0x64);
    /// Context menu / Application (`0x65`).
    pub const CONTEXT_MENU: Self = Self(0x65);
    /// Keypad equal (`0x67`).
    pub const NUMPAD_EQUAL: Self = Self(0x67);

    /// Function key F13 (`0x68`).
    pub const F13: Self = Self(0x68);
    /// Function key F14 (`0x69`).
    pub const F14: Self = Self(0x69);
    /// Function key F15 (`0x6A`).
    pub const F15: Self = Self(0x6A);
    /// Function key F16 (`0x6B`).
    pub const F16: Self = Self(0x6B);
    /// Function key F17 (`0x6C`).
    pub const F17: Self = Self(0x6C);
    /// Function key F18 (`0x6D`).
    pub const F18: Self = Self(0x6D);
    /// Function key F19 (`0x6E`).
    pub const F19: Self = Self(0x6E);
    /// Function key F20 (`0x6F`).
    pub const F20: Self = Self(0x6F);
    /// Function key F21 (`0x70`).
    pub const F21: Self = Self(0x70);
    /// Function key F22 (`0x71`).
    pub const F22: Self = Self(0x71);
    /// Function key F23 (`0x72`).
    pub const F23: Self = Self(0x72);
    /// Function key F24 (`0x73`).
    pub const F24: Self = Self(0x73);

    /// Volume mute (`0x7F`).
    pub const AUDIO_VOLUME_MUTE: Self = Self(0x7F);
    /// Volume up (`0x80`).
    pub const AUDIO_VOLUME_UP: Self = Self(0x80);
    /// Volume down (`0x81`).
    pub const AUDIO_VOLUME_DOWN: Self = Self(0x81);
    /// Keypad comma (`0x85`), as on Brazilian and Japanese keypads.
    pub const NUMPAD_COMMA: Self = Self(0x85);
    /// International 1, the JIS Ro key (`0x87`).
    pub const INTL_RO: Self = Self(0x87);
    /// International 2, the JIS Kana mode key (`0x88`).
    pub const KANA_MODE: Self = Self(0x88);
    /// International 3, the JIS Yen key (`0x89`).
    pub const INTL_YEN: Self = Self(0x89);
    /// International 4, the JIS Convert key (`0x8A`).
    pub const CONVERT: Self = Self(0x8A);
    /// International 5, the JIS Non-convert key (`0x8B`).
    pub const NON_CONVERT: Self = Self(0x8B);
    /// Language 1 (`0x90`): Kana on a Mac JIS keyboard, Han/Yeong on a
    /// Korean one.
    pub const LANG1: Self = Self(0x90);
    /// Language 2 (`0x91`): Eisu on a Mac JIS keyboard, Hanja on a Korean
    /// one.
    pub const LANG2: Self = Self(0x91);
    /// Language 3, Katakana (`0x92`).
    pub const LANG3: Self = Self(0x92);
    /// Language 4, Hiragana (`0x93`).
    pub const LANG4: Self = Self(0x93);
    /// Language 5, Zenkaku/Hankaku (`0x94`).
    pub const LANG5: Self = Self(0x94);

    /// Left Control (`0xE0`).
    pub const CONTROL_LEFT: Self = Self(0xE0);
    /// Left Shift (`0xE1`).
    pub const SHIFT_LEFT: Self = Self(0xE1);
    /// Left Alt / Option (`0xE2`).
    pub const ALT_LEFT: Self = Self(0xE2);
    /// Left Super / Command (`0xE3`).
    pub const SUPER_LEFT: Self = Self(0xE3);
    /// Right Control (`0xE4`).
    pub const CONTROL_RIGHT: Self = Self(0xE4);
    /// Right Shift (`0xE5`).
    pub const SHIFT_RIGHT: Self = Self(0xE5);
    /// Right Alt / Option (`0xE6`).
    pub const ALT_RIGHT: Self = Self(0xE6);
    /// Right Super / Command (`0xE7`).
    pub const SUPER_RIGHT: Self = Self(0xE7);

    /// Whether this usage is one of the eight modifier keys (`0xE0..=0xE7`).
    #[must_use]
    pub const fn is_modifier(self) -> bool {
        self.0 >= Self::CONTROL_LEFT.0 && self.0 <= Self::SUPER_RIGHT.0
    }
}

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
    use super::{KeyCode, NamedKey};

    #[test]
    fn key_code_hid_usages_match_usb_page_07() {
        assert_eq!(KeyCode::KEY_A.0, 0x04);
        assert_eq!(KeyCode::KEY_Z.0, 0x1D);
        assert_eq!(KeyCode::DIGIT_1.0, 0x1E);
        assert_eq!(KeyCode::DIGIT_0.0, 0x27);
        assert_eq!(KeyCode::ENTER.0, 0x28);
        assert_eq!(KeyCode::ESCAPE.0, 0x29);
        assert_eq!(KeyCode::NUMPAD_ENTER.0, 0x58);
        assert_eq!(KeyCode::NUMPAD_0.0, 0x62);
        assert_eq!(KeyCode::F13.0, 0x68);
        assert_eq!(KeyCode::F24.0, 0x73);
        assert_eq!(KeyCode::AUDIO_VOLUME_MUTE.0, 0x7F);
        assert_eq!(KeyCode::NUMPAD_COMMA.0, 0x85);
        assert_eq!(KeyCode::INTL_RO.0, 0x87);
        assert_eq!(KeyCode::INTL_YEN.0, 0x89);
        assert_eq!(KeyCode::NON_CONVERT.0, 0x8B);
        assert_eq!(KeyCode::LANG1.0, 0x90);
        assert_eq!(KeyCode::LANG5.0, 0x94);
        assert!(KeyCode::SHIFT_LEFT.is_modifier());
        assert!(KeyCode::SUPER_RIGHT.is_modifier());
        assert!(!KeyCode::KEY_A.is_modifier());
        assert!(!KeyCode::F13.is_modifier());
    }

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
