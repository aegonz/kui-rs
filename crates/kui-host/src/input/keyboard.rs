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

use kui_types::TextCommand;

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
/// | Function | F1-F12 | Shortcuts |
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

/// Named keys that don't produce visible characters.
///
/// This enum covers all standard non-character keys found on modern
/// keyboards. Keys are grouped by function for easier understanding.
///
/// # Navigation Keys
///
/// ```text
/// ┌──────┬──────┬──────┐
/// │ Home │  ↑   │ PgUp │
/// ├──────┼──────┼──────┤
/// │  ←   │      │  →   │
/// ├──────┼──────┼──────┤
/// │ End  │  ↓   │ PgDn │
/// └──────┴──────┴──────┘
/// ```
///
/// # Modifier Keys
///
/// Modifier keys change the meaning of other keys when held:
///
/// - **Shift**: Uppercase letters, alternate symbols
/// - **Control**: Keyboard shortcuts (Ctrl+C, Ctrl+V)
/// - **Alt**: Application menus, alternate functions
/// - **Super/Meta**: OS-level shortcuts (Windows key, Command key)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NamedKey {
    /// A named key winit reported but kui does not classify yet.
    Unidentified,

    // === Modifier Keys ===
    /// The Alt key (Option on macOS).
    Alt,
    /// The Caps Lock key.
    CapsLock,
    /// The Control key.
    Control,
    /// The Shift key.
    Shift,
    /// The Super/Meta key (Windows key, Command key on macOS).
    Super,

    // === Whitespace Keys ===
    /// The Enter/Return key.
    Enter,
    /// The Tab key.
    Tab,
    /// The Space bar.
    Space,

    // === Navigation Keys ===
    /// The up arrow key.
    ArrowUp,
    /// The down arrow key.
    ArrowDown,
    /// The left arrow key.
    ArrowLeft,
    /// The right arrow key.
    ArrowRight,
    /// The Home key.
    Home,
    /// The End key.
    End,
    /// The Page Up key.
    PageUp,
    /// The Page Down key.
    PageDown,

    // === Editing Keys ===
    /// The Backspace key.
    Backspace,
    /// The Delete key.
    Delete,
    /// The Insert key.
    Insert,

    // === Function Keys ===
    /// The Escape key.
    Escape,
    /// Function key F1.
    F1,
    /// Function key F2.
    F2,
    /// Function key F3.
    F3,
    /// Function key F4.
    F4,
    /// Function key F5.
    F5,
    /// Function key F6.
    F6,
    /// Function key F7.
    F7,
    /// Function key F8.
    F8,
    /// Function key F9.
    F9,
    /// Function key F10.
    F10,
    /// Function key F11.
    F11,
    /// Function key F12.
    F12,

    // === Lock Keys ===
    /// The Num Lock key.
    NumLock,
    /// The Scroll Lock key.
    ScrollLock,

    // === Misc Keys ===
    /// The Print Screen key.
    PrintScreen,
    /// The Pause/Break key.
    Pause,
    /// The Context Menu key (usually between right Alt and Ctrl).
    ContextMenu,
}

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

/// Converts a winit logical key to a kui `Key`.
///
/// This handles the conversion from winit's key representation to our
/// simplified `Key` enum, mapping named keys and character keys appropriately.
impl From<winit::keyboard::Key> for Key {
    fn from(key: winit::keyboard::Key) -> Self {
        use winit::keyboard::Key as WinitKey;

        match key {
            WinitKey::Character(s) => {
                // Get the first character from the string
                if let Some(c) = s.chars().next() {
                    Key::Character(c)
                } else {
                    Key::Unidentified
                }
            }
            WinitKey::Named(named) => {
                let named = NamedKey::from(named);
                if named == NamedKey::Unidentified {
                    Key::Unidentified
                } else {
                    Key::Named(named)
                }
            }
            _ => Key::Unidentified,
        }
    }
}

/// Converts a winit named key to a kui `NamedKey`.
impl From<winit::keyboard::NamedKey> for NamedKey {
    fn from(key: winit::keyboard::NamedKey) -> Self {
        use winit::keyboard::NamedKey as WinitNamed;

        match key {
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

            // Lock keys
            WinitNamed::NumLock => NamedKey::NumLock,
            WinitNamed::ScrollLock => NamedKey::ScrollLock,

            // Misc
            WinitNamed::PrintScreen => NamedKey::PrintScreen,
            WinitNamed::Pause => NamedKey::Pause,
            WinitNamed::ContextMenu => NamedKey::ContextMenu,

            // Keep unknown named keys distinct; they must never masquerade as Escape.
            _ => NamedKey::Unidentified,
        }
    }
}

#[cfg(test)]
mod tests;
