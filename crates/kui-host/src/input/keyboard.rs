//! Keyboard input types and events.
//!
//! This module provides platform-independent types for keyboard input handling,
//! including key identification, modifier state tracking, and comprehensive
//! keyboard events.
//!
//! # Key Types
//!
//! Keyboard input distinguishes between two concepts:
//!
//! - **Physical keys**: The actual key on the keyboard (scan code), independent
//!   of keyboard layout. A key in the top-left of the letter area is always
//!   the same physical key, regardless of whether the layout maps it to 'Q',
//!   'A', or another character.
//!
//! - **Logical keys**: The meaning of the key based on current keyboard layout
//!   and modifier state. This is what the user expects to type.
//!
//! This module exposes both **logical keys** for text/meaning and
//! **physical keys** for layout-independent shortcuts.
//!
//! # Event Flow
//!
//! ```text
//! Physical Key Press
//!        │
//!        ▼
//! OS Keyboard Driver
//!        │
//!        ▼
//! Layout Translation ──► Logical Key + Modifiers
//!        │
//!        ▼
//! KeyboardEvent::Pressed { key, modifiers, ... }
//! ```

use std::fmt;

use kui_types::{KeyCode, TextCommand};

pub use winit::keyboard::KeyCode as PhysicalKeyCode;
/// A key press's text: up to 23 bytes inline, and a longer one shared, so
/// taking or cloning one never allocates (winit's `SmolStr`, the type of
/// winit's own key text).
pub use winit::keyboard::SmolStr as KeyText;

/// Identifies the physical key location on the keyboard.
///
/// Physical keys are stable across keyboard layouts and are the right choice
/// for hotkey systems where the physical key position matters more than the
/// produced character.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PhysicalKey {
    /// A known physical key code from the platform/windowing backend.
    Code(PhysicalKeyCode),
    /// The platform did not provide a usable physical key identity.
    Unidentified,
}

impl PhysicalKey {
    /// The platform's code for the key (on macOS, the virtual key code),
    /// the same for its press, repeats and release whatever the layout or
    /// the modifiers held. It is winit's code for this [`PhysicalKeyCode`],
    /// so keys winit names alike share one: on macOS the ISO section key
    /// and the grave key are both `Backquote`, code 0x32. `None` for an
    /// unidentified key, for a key winit has no code for (macOS's Caps
    /// Lock), and on a platform winit gives no codes on.
    #[inline]
    pub fn scancode(self) -> Option<u32> {
        match self {
            Self::Code(code) => platform_scancode(code),
            Self::Unidentified => None,
        }
    }

    /// The platform-independent USB HID keyboard usage ([`KeyCode`], page
    /// `0x07`) for this physical key, or `None` when unidentified or not in
    /// the standard keyboard/keypad usage set.
    #[inline]
    #[must_use]
    pub const fn key_code(self) -> Option<KeyCode> {
        match self {
            Self::Code(code) => winit_to_key_code(code),
            Self::Unidentified => None,
        }
    }

    /// The physical key corresponding to USB HID keyboard usage `code`, or
    /// [`Self::Unidentified`] when no winit key code maps to `code`.
    #[inline]
    #[must_use]
    pub const fn from_key_code(code: KeyCode) -> Self {
        match key_code_to_winit(code) {
            Some(winit_code) => Self::Code(winit_code),
            None => Self::Unidentified,
        }
    }
}

macro_rules! key_code_map {
    ($($winit:ident => $hid:ident),* $(,)?) => {
        const fn winit_to_key_code(code: PhysicalKeyCode) -> Option<KeyCode> {
            match code {
                $(PhysicalKeyCode::$winit => Some(KeyCode::$hid),)*
                _ => None,
            }
        }

        const fn key_code_to_winit(code: KeyCode) -> Option<PhysicalKeyCode> {
            match code {
                $(KeyCode::$hid => Some(PhysicalKeyCode::$winit),)*
                _ => None,
            }
        }
    };
}

key_code_map! {
    KeyA => KEY_A,
    KeyB => KEY_B,
    KeyC => KEY_C,
    KeyD => KEY_D,
    KeyE => KEY_E,
    KeyF => KEY_F,
    KeyG => KEY_G,
    KeyH => KEY_H,
    KeyI => KEY_I,
    KeyJ => KEY_J,
    KeyK => KEY_K,
    KeyL => KEY_L,
    KeyM => KEY_M,
    KeyN => KEY_N,
    KeyO => KEY_O,
    KeyP => KEY_P,
    KeyQ => KEY_Q,
    KeyR => KEY_R,
    KeyS => KEY_S,
    KeyT => KEY_T,
    KeyU => KEY_U,
    KeyV => KEY_V,
    KeyW => KEY_W,
    KeyX => KEY_X,
    KeyY => KEY_Y,
    KeyZ => KEY_Z,
    Digit1 => DIGIT_1,
    Digit2 => DIGIT_2,
    Digit3 => DIGIT_3,
    Digit4 => DIGIT_4,
    Digit5 => DIGIT_5,
    Digit6 => DIGIT_6,
    Digit7 => DIGIT_7,
    Digit8 => DIGIT_8,
    Digit9 => DIGIT_9,
    Digit0 => DIGIT_0,
    Enter => ENTER,
    Escape => ESCAPE,
    Backspace => BACKSPACE,
    Tab => TAB,
    Space => SPACE,
    Minus => MINUS,
    Equal => EQUAL,
    BracketLeft => BRACKET_LEFT,
    BracketRight => BRACKET_RIGHT,
    Backslash => BACKSLASH,
    Semicolon => SEMICOLON,
    Quote => QUOTE,
    Backquote => BACKQUOTE,
    Comma => COMMA,
    Period => PERIOD,
    Slash => SLASH,
    CapsLock => CAPS_LOCK,
    F1 => F1,
    F2 => F2,
    F3 => F3,
    F4 => F4,
    F5 => F5,
    F6 => F6,
    F7 => F7,
    F8 => F8,
    F9 => F9,
    F10 => F10,
    F11 => F11,
    F12 => F12,
    PrintScreen => PRINT_SCREEN,
    ScrollLock => SCROLL_LOCK,
    Pause => PAUSE,
    Insert => INSERT,
    Home => HOME,
    PageUp => PAGE_UP,
    Delete => DELETE,
    End => END,
    PageDown => PAGE_DOWN,
    ArrowRight => ARROW_RIGHT,
    ArrowLeft => ARROW_LEFT,
    ArrowDown => ARROW_DOWN,
    ArrowUp => ARROW_UP,
    NumLock => NUM_LOCK,
    NumpadDivide => NUMPAD_DIVIDE,
    NumpadMultiply => NUMPAD_MULTIPLY,
    NumpadSubtract => NUMPAD_SUBTRACT,
    NumpadAdd => NUMPAD_ADD,
    NumpadEnter => NUMPAD_ENTER,
    Numpad1 => NUMPAD_1,
    Numpad2 => NUMPAD_2,
    Numpad3 => NUMPAD_3,
    Numpad4 => NUMPAD_4,
    Numpad5 => NUMPAD_5,
    Numpad6 => NUMPAD_6,
    Numpad7 => NUMPAD_7,
    Numpad8 => NUMPAD_8,
    Numpad9 => NUMPAD_9,
    Numpad0 => NUMPAD_0,
    NumpadDecimal => NUMPAD_DECIMAL,
    IntlBackslash => INTL_BACKSLASH,
    ContextMenu => CONTEXT_MENU,
    NumpadEqual => NUMPAD_EQUAL,
    F13 => F13,
    F14 => F14,
    F15 => F15,
    F16 => F16,
    F17 => F17,
    F18 => F18,
    F19 => F19,
    F20 => F20,
    F21 => F21,
    F22 => F22,
    F23 => F23,
    F24 => F24,
    AudioVolumeMute => AUDIO_VOLUME_MUTE,
    AudioVolumeUp => AUDIO_VOLUME_UP,
    AudioVolumeDown => AUDIO_VOLUME_DOWN,
    NumpadComma => NUMPAD_COMMA,
    IntlRo => INTL_RO,
    KanaMode => KANA_MODE,
    IntlYen => INTL_YEN,
    Convert => CONVERT,
    NonConvert => NON_CONVERT,
    Lang1 => LANG1,
    Lang2 => LANG2,
    Lang3 => LANG3,
    Lang4 => LANG4,
    Lang5 => LANG5,
    ControlLeft => CONTROL_LEFT,
    ShiftLeft => SHIFT_LEFT,
    AltLeft => ALT_LEFT,
    SuperLeft => SUPER_LEFT,
    ControlRight => CONTROL_RIGHT,
    ShiftRight => SHIFT_RIGHT,
    AltRight => ALT_RIGHT,
    SuperRight => SUPER_RIGHT,
}

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
fn platform_scancode(code: PhysicalKeyCode) -> Option<u32> {
    use winit::platform::scancode::PhysicalKeyExtScancode;
    code.to_scancode()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn platform_scancode(_code: PhysicalKeyCode) -> Option<u32> {
    None
}

impl From<winit::keyboard::PhysicalKey> for PhysicalKey {
    fn from(key: winit::keyboard::PhysicalKey) -> Self {
        match key {
            winit::keyboard::PhysicalKey::Code(code) => Self::Code(code),
            winit::keyboard::PhysicalKey::Unidentified(_) => Self::Unidentified,
        }
    }
}

/// Identifies a logical key on the keyboard.
///
/// `Key` represents what the user intends to type, considering the current
/// keyboard layout. For example, on a QWERTY layout pressing the top-left
/// letter key produces `Key::Character('q')`, while on AZERTY it produces
/// `Key::Character('a')`.
///
/// # Categories
///
/// | Category | Examples | Use Case |
/// |----------|----------|----------|
/// | Characters | `a`-`z`, `0`-`9`, symbols | Text input |
/// | Named | Enter, Escape, Tab | Commands, navigation |
/// | Function | F1-F20 | Shortcuts |
/// | Navigation | Arrows, Home, End | Cursor movement |
/// | Modifiers | Shift, Ctrl, Alt | Key combinations |
///
/// # Example
///
/// ```ignore
/// match key {
///     Key::Character(c) => {
///         text_buffer.push(c);
///     }
///     Key::Named(NamedKey::Enter) => {
///         submit_form();
///     }
///     Key::Named(NamedKey::Escape) => {
///         cancel_operation();
///     }
///     _ => {}
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// A character key that produces text input.
    ///
    /// The character is the logical output considering keyboard layout
    /// and dead key composition. For shifted characters (like 'A' or '!'),
    /// the character includes the shift transformation.
    ///
    /// # Note
    ///
    /// This is lowercase by default. The actual case depends on Shift/CapsLock
    /// state at the time of the event. Use `KeyboardEvent::text` for the
    /// final composed text.
    Character(char),

    /// A named key with a specific function.
    ///
    /// These are keys that don't produce visible characters but have
    /// specific meanings (Enter, Escape, arrow keys, etc.).
    Named(NamedKey),

    /// An unidentified or unknown key.
    ///
    /// This variant is used when the key cannot be identified. This can
    /// happen with exotic keyboards or when the OS doesn't provide
    /// enough information.
    Unidentified,
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Character(c) => write!(f, "{}", c),
            Key::Named(named) => write!(f, "{:?}", named),
            Key::Unidentified => write!(f, "Unidentified"),
        }
    }
}

/// A key with a name ([`Key::Named`]): kui-types' one, which the core's
/// key events and a menu's shortcuts name too.
pub use kui_types::NamedKey;

/// Tracks which modifier keys are currently held down.
///
/// Modifier state is provided with each keyboard event, allowing you to
/// detect key combinations like Ctrl+C or Shift+Click.
///
/// # Example
///
/// ```ignore
/// fn handle_key(key: Key, modifiers: Modifiers) {
///     match key {
///         Key::Character('c') if modifiers.control => {
///             copy_to_clipboard();
///         }
///         Key::Character('v') if modifiers.control => {
///             paste_from_clipboard();
///         }
///         Key::Character('s') if modifiers.control && modifiers.shift => {
///             save_as();
///         }
///         _ => {}
///     }
/// }
/// ```
///
/// # Platform Differences
///
/// - **macOS**: The Command key is mapped to `super`, Control to `control`
/// - **Windows/Linux**: The Windows/Super key is mapped to `super`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Modifiers {
    /// Whether a Shift key is held.
    pub shift: bool,
    /// Whether a Control key is held.
    pub control: bool,
    /// Whether an Alt key is held (Option on macOS).
    pub alt: bool,
    /// Whether a Super/Meta key is held (Command on macOS, Windows key).
    pub super_key: bool,
}

impl Modifiers {
    /// Creates a new `Modifiers` with no keys pressed.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Creates the platform-primary shortcut modifier.
    ///
    /// This is Command on macOS and Control on Windows/Linux.
    pub fn primary_shortcut() -> Self {
        let mut modifiers = Self::empty();
        #[cfg(target_os = "macos")]
        {
            modifiers.super_key = true;
        }
        #[cfg(not(target_os = "macos"))]
        {
            modifiers.control = true;
        }
        modifiers
    }

    /// Returns `true` if no modifier keys are pressed.
    pub fn is_empty(&self) -> bool {
        !self.shift && !self.control && !self.alt && !self.super_key
    }

    /// Returns `true` if the primary shortcut modifier is pressed.
    ///
    /// This is `Control` on Windows/Linux and `Super` (Command) on macOS.
    /// Use this for cross-platform keyboard shortcuts.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Works as Ctrl+S on Windows/Linux, Cmd+S on macOS
    /// if key == Key::Character('s') && modifiers.command_or_control() {
    ///     save_file();
    /// }
    /// ```
    #[cfg(target_os = "macos")]
    pub fn command_or_control(&self) -> bool {
        self.super_key
    }

    /// Returns `true` if the primary shortcut modifier is pressed.
    ///
    /// This is `Control` on Windows/Linux and `Super` (Command) on macOS.
    /// Use this for cross-platform keyboard shortcuts.
    #[cfg(not(target_os = "macos"))]
    pub fn command_or_control(&self) -> bool {
        self.control
    }
}

impl From<winit::keyboard::ModifiersState> for Modifiers {
    fn from(state: winit::keyboard::ModifiersState) -> Self {
        Self {
            shift: state.shift_key(),
            control: state.control_key(),
            alt: state.alt_key(),
            super_key: state.super_key(),
        }
    }
}

/// A keyboard-related input event.
///
/// `KeyboardEvent` represents all keyboard interactions including key presses,
/// releases, and text input from IME (Input Method Editor) composition.
///
/// # Event Types
///
/// | Variant | Description | When to Use |
/// |---------|-------------|-------------|
/// | [`Pressed`](KeyboardEvent::Pressed) | Key was pressed down | Shortcuts, navigation |
/// | [`Released`](KeyboardEvent::Released) | Key was released | End of key hold |
/// | [`ModifiersChanged`](KeyboardEvent::ModifiersChanged) | Modifier state changed | Update UI hints |
///
/// # Key Press vs Text Input
///
/// For text input, use the `text` field in `Pressed` events rather than
/// reconstructing text from key presses. The `text` field handles:
///
/// - Dead key composition (e.g., ´ + e = é)
/// - Platform-specific text transformations
///
/// While the focus takes text (on macOS), input methods' compositions,
/// their committed text and the editing commands keys stand for come as
/// [`InputEvent::Text`](super::InputEvent::Text) instead, and a key the
/// text system turned into commands carries no text and its first
/// command.
///
/// # Example
///
/// ```ignore
/// match event {
///     KeyboardEvent::Pressed { key, modifiers, text, .. } => {
///         // Handle keyboard shortcuts
///         if modifiers.command_or_control() {
///             match &key {
///                 Key::Character('c') => copy(),
///                 Key::Character('v') => paste(),
///                 _ => {}
///             }
///         }
///         // Handle text input
///         else if let Some(text) = text {
///             text_buffer.push_str(&text);
///         }
///     }
///     KeyboardEvent::Released { key, .. } => {
///         // Handle key release (e.g., stop repeating action)
///     }
///     KeyboardEvent::ModifiersChanged { modifiers } => {
///         // Update UI to show available shortcuts
///     }
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyboardEvent {
    /// A key was pressed down.
    ///
    /// This event fires once when a key is first pressed. If the key is
    /// held, the OS may send repeated `Pressed` events with `repeat: true`.
    ///
    /// # Fields
    ///
    /// - `key`: The logical key that was pressed
    /// - `physical_key`: Where the key is on the keyboard
    /// - `modifiers`: Modifier keys held at time of press
    /// - `repeat`: Whether this is a repeat event from holding the key
    /// - `text`: The text produced by this key press (if any)
    /// - `command`: The editing command the host's text system made of it
    Pressed {
        /// The logical key that was pressed.
        key: Key,
        /// The physical key location that was pressed.
        physical_key: PhysicalKey,
        /// Modifier keys held when this key was pressed.
        modifiers: Modifiers,
        /// `true` if this is a key repeat event.
        repeat: bool,
        /// Text produced by this key press, if any.
        ///
        /// This is `None` for non-text keys (arrows, function keys, etc.)
        /// and `Some` for keys that produce text input. A key's text is a
        /// few bytes, kept inline ([`KeyText`]). It is `None` too for a
        /// key the text system turned into a command: its text is not
        /// typed.
        text: Option<KeyText>,
        /// The editing command the host's text system picked for the key,
        /// when the focus takes text and it picked one it maps.
        command: Option<TextCommand>,
    },

    /// A key was released.
    ///
    /// This event fires once when a previously pressed key is released.
    /// No repeat events are generated for releases.
    ///
    /// # Fields
    ///
    /// - `key`: The logical key that was released
    /// - `modifiers`: Modifier keys held at time of release
    Released {
        /// The logical key that was released.
        key: Key,
        /// The physical key location that was released.
        physical_key: PhysicalKey,
        /// Modifier keys held when this key was released.
        modifiers: Modifiers,
    },

    /// The modifier key state changed.
    ///
    /// This event fires when modifier keys (Shift, Ctrl, Alt, Super) are
    /// pressed or released. Use this to update UI hints showing available
    /// keyboard shortcuts.
    ///
    /// # Fields
    ///
    /// - `modifiers`: The new modifier state
    ModifiersChanged {
        /// The new state of all modifier keys.
        modifiers: Modifiers,
    },
}

/// Converts a winit logical key to a kui `Key`: a character string to its
/// first character, a named key to kui's name for it, and anything else
/// (an empty string, a key kui does not name, a dead or unidentified key)
/// to [`Key::Unidentified`].
///
/// It reads the key by reference, so the translator converts a key event's
/// key without cloning its string.
impl From<&winit::keyboard::Key> for Key {
    fn from(key: &winit::keyboard::Key) -> Self {
        use winit::keyboard::Key as WinitKey;

        match key {
            WinitKey::Character(s) => s.chars().next().map_or(Key::Unidentified, Key::Character),
            WinitKey::Named(named) => named_key(*named).map_or(Key::Unidentified, Key::Named),
            _ => Key::Unidentified,
        }
    }
}

/// Converts an owned winit logical key as the borrowed one does.
impl From<winit::keyboard::Key> for Key {
    fn from(key: winit::keyboard::Key) -> Self {
        Self::from(&key)
    }
}

/// The kui name of winit's named key `key`; `None` for one kui does not
/// name, which must never masquerade as another (Escape, say).
pub(crate) const fn named_key(key: winit::keyboard::NamedKey) -> Option<NamedKey> {
    use winit::keyboard::NamedKey as WinitNamed;

    Some(match key {
        // Modifiers
        WinitNamed::Alt => NamedKey::Alt,
        WinitNamed::CapsLock => NamedKey::CapsLock,
        WinitNamed::Control => NamedKey::Control,
        WinitNamed::Shift => NamedKey::Shift,
        WinitNamed::Super => NamedKey::Super,

        // Whitespace
        WinitNamed::Enter => NamedKey::Enter,
        WinitNamed::Tab => NamedKey::Tab,
        WinitNamed::Space => NamedKey::Space,

        // Navigation
        WinitNamed::ArrowUp => NamedKey::ArrowUp,
        WinitNamed::ArrowDown => NamedKey::ArrowDown,
        WinitNamed::ArrowLeft => NamedKey::ArrowLeft,
        WinitNamed::ArrowRight => NamedKey::ArrowRight,
        WinitNamed::Home => NamedKey::Home,
        WinitNamed::End => NamedKey::End,
        WinitNamed::PageUp => NamedKey::PageUp,
        WinitNamed::PageDown => NamedKey::PageDown,

        // Editing
        WinitNamed::Backspace => NamedKey::Backspace,
        WinitNamed::Delete => NamedKey::Delete,
        WinitNamed::Insert => NamedKey::Insert,

        // Function keys
        WinitNamed::Escape => NamedKey::Escape,
        WinitNamed::F1 => NamedKey::F1,
        WinitNamed::F2 => NamedKey::F2,
        WinitNamed::F3 => NamedKey::F3,
        WinitNamed::F4 => NamedKey::F4,
        WinitNamed::F5 => NamedKey::F5,
        WinitNamed::F6 => NamedKey::F6,
        WinitNamed::F7 => NamedKey::F7,
        WinitNamed::F8 => NamedKey::F8,
        WinitNamed::F9 => NamedKey::F9,
        WinitNamed::F10 => NamedKey::F10,
        WinitNamed::F11 => NamedKey::F11,
        WinitNamed::F12 => NamedKey::F12,
        WinitNamed::F13 => NamedKey::F13,
        WinitNamed::F14 => NamedKey::F14,
        WinitNamed::F15 => NamedKey::F15,
        WinitNamed::F16 => NamedKey::F16,
        WinitNamed::F17 => NamedKey::F17,
        WinitNamed::F18 => NamedKey::F18,
        WinitNamed::F19 => NamedKey::F19,
        WinitNamed::F20 => NamedKey::F20,

        // Lock keys
        WinitNamed::NumLock => NamedKey::NumLock,
        WinitNamed::ScrollLock => NamedKey::ScrollLock,

        // Misc
        WinitNamed::PrintScreen => NamedKey::PrintScreen,
        WinitNamed::Pause => NamedKey::Pause,
        WinitNamed::ContextMenu => NamedKey::ContextMenu,

        _ => return None,
    })
}

#[cfg(test)]
mod tests;
