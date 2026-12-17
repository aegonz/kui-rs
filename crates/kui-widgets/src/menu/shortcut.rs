//! A shortcut as a menu row writes it (design 1.4 §3, §5.1): one function,
//! by platform, so a row and the menu bar cannot disagree.
//!
//! - **macOS:** the signs of Control, Option, Shift and Command, in that
//!   order and with nothing between them, then the key: `⌃⌥⇧⌘K`. Keys with a
//!   sign of their own use it (`↩`, `⌫`, `⎋`, the arrows).
//! - **Windows and Linux:** the names of Ctrl, Alt, Shift and the Windows
//!   (Super) key, in that order, joined by `+`, then the key:
//!   `Ctrl+Alt+Shift+Win+K` on Windows, `Ctrl+Alt+Shift+Super+K` on Linux.
//!
//! A letter is written upper case. The text is kept inline
//! ([`ShortcutText`]): writing one allocates nothing.

use std::fmt;

use kui_types::{Modifiers, NamedKey, Shortcut, ShortcutKey};

/// Whose rules a shortcut is written by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyRules {
    /// macOS: signs.
    Mac,
    /// Windows: names joined by `+`, the Windows key as `Win`.
    Windows,
    /// Linux: names joined by `+`, the Windows key as `Super`.
    Linux,
}

impl KeyRules {
    /// The rules of the platform this build is for.
    pub const HERE: Self = if cfg!(target_os = "macos") {
        Self::Mac
    } else if cfg!(target_os = "windows") {
        Self::Windows
    } else {
        Self::Linux
    };

    /// The text of `modifier` (one of [`Modifiers`]' four; empty for any
    /// other value). The `+` that joins the names on Windows and Linux is
    /// the writer's, not part of it.
    const fn modifier(self, modifier: Modifiers) -> &'static str {
        const META: u8 = Modifiers::META.bits();
        const ALT: u8 = Modifiers::ALT.bits();
        const SHIFT: u8 = Modifiers::SHIFT.bits();
        const PRIMARY: u8 = Modifiers::PRIMARY.bits();
        let mac = matches!(self, Self::Mac);
        match modifier.bits() {
            // Control on macOS, the Windows key elsewhere.
            META if mac => "\u{2303}",
            META if matches!(self, Self::Windows) => "Win",
            META => "Super",
            // Option on macOS.
            ALT if mac => "\u{2325}",
            ALT => "Alt",
            SHIFT if mac => "\u{21E7}",
            SHIFT => "Shift",
            // Command on macOS, Ctrl elsewhere.
            PRIMARY if mac => "\u{2318}",
            PRIMARY => "Ctrl",
            _ => "",
        }
    }

    /// The order the modifiers are written in: Control, Option, Shift,
    /// Command on macOS; Ctrl, Alt, Shift, the Windows key elsewhere.
    const fn order(self) -> [Modifiers; 4] {
        match self {
            Self::Mac => [
                Modifiers::META,
                Modifiers::ALT,
                Modifiers::SHIFT,
                Modifiers::PRIMARY,
            ],
            Self::Windows | Self::Linux => [
                Modifiers::PRIMARY,
                Modifiers::ALT,
                Modifiers::SHIFT,
                Modifiers::META,
            ],
        }
    }

    /// `key`'s text by name, `None` for a function key (written `F` and its
    /// number).
    const fn named(self, key: NamedKey) -> Option<&'static str> {
        let mac = matches!(self, Self::Mac);
        Some(match key {
            NamedKey::Enter if mac => "\u{21A9}",
            NamedKey::Enter => "Enter",
            NamedKey::Tab if mac => "\u{21E5}",
            NamedKey::Tab => "Tab",
            NamedKey::Space => "Space",
            NamedKey::Backspace if mac => "\u{232B}",
            NamedKey::Backspace => "Backspace",
            NamedKey::Delete if mac => "\u{2326}",
            NamedKey::Delete => "Del",
            NamedKey::Escape if mac => "\u{238B}",
            NamedKey::Escape => "Esc",
            NamedKey::ArrowUp if mac => "\u{2191}",
            NamedKey::ArrowUp => "Up",
            NamedKey::ArrowDown if mac => "\u{2193}",
            NamedKey::ArrowDown => "Down",
            NamedKey::ArrowLeft if mac => "\u{2190}",
            NamedKey::ArrowLeft => "Left",
            NamedKey::ArrowRight if mac => "\u{2192}",
            NamedKey::ArrowRight => "Right",
            NamedKey::Home if mac => "\u{2196}",
            NamedKey::Home => "Home",
            NamedKey::End if mac => "\u{2198}",
            NamedKey::End => "End",
            NamedKey::PageUp if mac => "\u{21DE}",
            NamedKey::PageUp => "PgUp",
            NamedKey::PageDown if mac => "\u{21DF}",
            NamedKey::PageDown => "PgDn",
            NamedKey::Insert => "Ins",
            NamedKey::CapsLock if mac => "\u{21EA}",
            NamedKey::CapsLock => "Caps Lock",
            NamedKey::NumLock if mac => "\u{2327}",
            NamedKey::NumLock => "Num Lock",
            NamedKey::ScrollLock => "Scroll Lock",
            NamedKey::PrintScreen => "PrtSc",
            NamedKey::Pause => "Pause",
            NamedKey::ContextMenu => "Menu",
            // A modifier as the key: its own text.
            NamedKey::Control => self.modifier(if mac {
                Modifiers::META
            } else {
                Modifiers::PRIMARY
            }),
            NamedKey::Alt => self.modifier(Modifiers::ALT),
            NamedKey::Shift => self.modifier(Modifiers::SHIFT),
            NamedKey::Super => self.modifier(if mac {
                Modifiers::PRIMARY
            } else {
                Modifiers::META
            }),
            // F1 to F20, and a key added later: by number, or "?".
            _ => return None,
        })
    }
}

/// The most bytes a shortcut's text takes: Linux's four names and their
/// `+`s (21), and a key of at most 12 bytes (an upper-case letter that is
/// three characters; `Scroll Lock` is 11).
const CAP: usize = 40;

/// The function keys' texts, F1 to F20.
const FUNCTION: [&str; 20] = [
    "F1", "F2", "F3", "F4", "F5", "F6", "F7", "F8", "F9", "F10", "F11", "F12", "F13", "F14", "F15",
    "F16", "F17", "F18", "F19", "F20",
];

/// A shortcut's text ([`shortcut_text`]), inline.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct ShortcutText {
    bytes: [u8; CAP],
    len: u8,
}

impl ShortcutText {
    const EMPTY: Self = Self {
        bytes: [0; CAP],
        len: 0,
    };

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        // Only whole `str`s are pushed, and a cut falls between them.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }

    /// Add `text`, or nothing when it does not fit (a debug build stops).
    fn push(&mut self, text: &str) {
        let at = usize::from(self.len);
        let end = at + text.len();
        debug_assert!(end <= CAP, "a shortcut's text past {CAP} bytes");
        if let (true, Ok(len)) = (end <= CAP, u8::try_from(end)) {
            self.bytes[at..end].copy_from_slice(text.as_bytes());
            self.len = len;
        }
    }

    fn push_char(&mut self, c: char) {
        self.push(c.encode_utf8(&mut [0; 4]));
    }
}

impl fmt::Debug for ShortcutText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

impl fmt::Display for ShortcutText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// `shortcut` as a menu row writes it under `rules` (the module doc);
/// [`KeyRules::HERE`] for this platform's.
#[must_use]
pub fn shortcut_text(shortcut: Shortcut, rules: KeyRules) -> ShortcutText {
    let mut text = ShortcutText::EMPTY;
    let mac = rules == KeyRules::Mac;
    for modifier in rules.order() {
        if shortcut.modifiers.contains(modifier) {
            text.push(rules.modifier(modifier));
            if !mac {
                text.push("+");
            }
        }
    }
    let named = match shortcut.key {
        ShortcutKey::Char(' ') => Some(NamedKey::Space),
        ShortcutKey::Char(c) => {
            for upper in c.to_uppercase() {
                text.push_char(upper);
            }
            return text;
        }
        ShortcutKey::Function(n) => NamedKey::function(n),
        ShortcutKey::Named(key) => Some(key),
        // A key added later.
        _ => None,
    };
    match named.map(|key| (key, rules.named(key))) {
        Some((_, Some(name))) => text.push(name),
        Some((key, None)) => match NamedKey::FUNCTION.iter().position(|&f| f == key) {
            Some(index) => text.push(FUNCTION[index]),
            None => text.push("?"),
        },
        None => text.push("?"),
    }
    text
}

#[cfg(test)]
mod tests {
    use kui_types::{Modifiers, NamedKey, Shortcut, ShortcutKey};

    use super::{KeyRules, shortcut_text};

    const ALL_RULES: [KeyRules; 3] = [KeyRules::Mac, KeyRules::Windows, KeyRules::Linux];

    fn text(key: ShortcutKey, bits: u8, rules: KeyRules) -> String {
        let mut modifiers = Modifiers::NONE;
        for (bit, m) in [
            (1, Modifiers::PRIMARY),
            (2, Modifiers::SHIFT),
            (4, Modifiers::ALT),
            (8, Modifiers::META),
        ] {
            if bits & bit != 0 {
                modifiers = modifiers.with(m);
            }
        }
        shortcut_text(Shortcut::new(key, modifiers), rules).to_string()
    }

    /// E2b-4: all 16 sets of modifiers, on each platform's rules, in each
    /// platform's order: Control, Option, Shift, Command on macOS; Ctrl,
    /// Alt, Shift and the Windows key elsewhere.
    #[test]
    fn every_set_of_modifiers_is_written_in_its_platforms_order() {
        let k = ShortcutKey::Char('k');
        for bits in 0..16_u8 {
            let mut mac = String::new();
            let mut win = String::new();
            let mut linux = String::new();
            // META, ALT, SHIFT, PRIMARY on macOS.
            for (bit, sign) in [(8, "⌃"), (4, "⌥"), (2, "⇧"), (1, "⌘")] {
                if bits & bit != 0 {
                    mac.push_str(sign);
                }
            }
            // PRIMARY, ALT, SHIFT, META elsewhere.
            for (bit, w, l) in [
                (1, "Ctrl+", "Ctrl+"),
                (4, "Alt+", "Alt+"),
                (2, "Shift+", "Shift+"),
                (8, "Win+", "Super+"),
            ] {
                if bits & bit != 0 {
                    win.push_str(w);
                    linux.push_str(l);
                }
            }
            for (rules, mut want) in [
                (KeyRules::Mac, mac),
                (KeyRules::Windows, win),
                (KeyRules::Linux, linux),
            ] {
                want.push('K');
                assert_eq!(text(k, bits, rules), want, "{rules:?} {bits:04b}");
            }
        }
    }

    /// E2b-4: every named key has a text of its own on each platform's
    /// rules, none "?" and none empty, and the ones a menu shows most are
    /// written as the platform writes them.
    #[test]
    fn every_named_key_is_written() {
        for &rules in &ALL_RULES {
            let mut seen = std::collections::HashSet::new();
            for &key in NamedKey::ALL {
                let written = text(ShortcutKey::Named(key), 1, rules);
                assert!(
                    !written.ends_with('?') && !written.ends_with('+') && written.len() > 1,
                    "{rules:?} {key:?}: {written:?}"
                );
                assert!(
                    seen.insert(written.clone()),
                    "{rules:?} {key:?}: {written:?} twice"
                );
            }
        }
        let mac = |key| text(ShortcutKey::Named(key), 0, KeyRules::Mac);
        let pc = |key| text(ShortcutKey::Named(key), 0, KeyRules::Windows);
        for (key, on_mac, on_pc) in [
            (NamedKey::Enter, "↩", "Enter"),
            (NamedKey::Escape, "⎋", "Esc"),
            (NamedKey::Backspace, "⌫", "Backspace"),
            (NamedKey::Delete, "⌦", "Del"),
            (NamedKey::Tab, "⇥", "Tab"),
            (NamedKey::Space, "Space", "Space"),
            (NamedKey::ArrowLeft, "←", "Left"),
            (NamedKey::PageDown, "⇟", "PgDn"),
            (NamedKey::F1, "F1", "F1"),
            (NamedKey::F12, "F12", "F12"),
            (NamedKey::F20, "F20", "F20"),
        ] {
            assert_eq!(
                (mac(key).as_str(), pc(key).as_str()),
                (on_mac, on_pc),
                "{key:?}"
            );
        }
    }

    /// A letter is upper case, a space is "Space", and a function key by
    /// number is the named one's text; past F20 it is "?".
    #[test]
    fn letters_space_and_function_keys() {
        let duplicate = Shortcut::new(ShortcutKey::Char('d'), Modifiers::PRIMARY);
        assert_eq!(shortcut_text(duplicate, KeyRules::Mac).as_str(), "⌘D");
        assert_eq!(
            shortcut_text(duplicate, KeyRules::Windows).as_str(),
            "Ctrl+D"
        );
        assert_eq!(
            text(ShortcutKey::Char(' '), 1, KeyRules::Linux),
            "Ctrl+Space"
        );
        assert_eq!(text(ShortcutKey::Char('ß'), 0, KeyRules::Mac), "SS");
        assert_eq!(text(ShortcutKey::Function(7), 3, KeyRules::Mac), "⇧⌘F7");
        assert_eq!(text(ShortcutKey::Function(21), 0, KeyRules::Mac), "?");
        let longest = text(
            ShortcutKey::Named(NamedKey::ScrollLock),
            15,
            KeyRules::Linux,
        );
        assert_eq!(longest, "Ctrl+Alt+Shift+Super+Scroll Lock");
    }
}
