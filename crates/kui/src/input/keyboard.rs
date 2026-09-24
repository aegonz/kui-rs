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

pub use winit::keyboard::KeyCode as PhysicalKeyCode;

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

/// Scope in which a keyboard command participates.
///
/// The scopes are ordered like native responder systems: focused controls and
/// their ancestors get the first chance, then the active scene, then the
/// current window, and finally application fallbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommandScope {
    /// Command is available only when the provider is on the focused path.
    #[default]
    Focused,
    /// Command is available while the provider's scene subtree is active.
    Scene,
    /// Command is available anywhere in the current window.
    Window,
    /// Command is an app-level fallback routed through the focused KUI window.
    ///
    /// This is not an OS-wide hotkey. It participates only while the
    /// application has an active KUI window receiving keyboard input.
    Application,
}

/// Whether a command remains available while a blocking modal is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CommandModalPolicy {
    /// Commands outside the topmost blocking modal are hidden while it is active.
    #[default]
    BlockedByModal,
    /// Command remains available even when declared outside the active modal.
    AvailableInModal,
}

/// Runtime validation state for a command declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CommandState {
    /// Whether the command can currently run.
    pub enabled: bool,
    /// Whether command palettes and future menus should hide the command.
    pub hidden: bool,
}

impl CommandState {
    /// Enabled and visible command state.
    pub const ENABLED: Self = Self {
        enabled: true,
        hidden: false,
    };

    /// Disabled but visible command state.
    pub const DISABLED: Self = Self {
        enabled: false,
        hidden: false,
    };

    /// Hidden command state.
    pub const HIDDEN: Self = Self {
        enabled: false,
        hidden: true,
    };

    /// Return a copy with updated enabled state.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Return a disabled copy.
    #[must_use]
    pub const fn disabled(self) -> Self {
        self.enabled(false)
    }

    /// Return a copy with updated hidden state.
    #[must_use]
    pub const fn hidden(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        if hidden {
            self.enabled = false;
        }
        self
    }

    /// Return true when the command should be visible to command UIs.
    #[inline]
    pub const fn is_visible(self) -> bool {
        !self.hidden
    }

    /// Return true when the command can run.
    #[inline]
    pub const fn can_run(self) -> bool {
        self.enabled && !self.hidden
    }
}

impl Default for CommandState {
    fn default() -> Self {
        Self::ENABLED
    }
}

impl CommandModalPolicy {
    /// Return `true` when the command may run through a blocking modal.
    #[inline]
    pub const fn allows_when_modal(self) -> bool {
        matches!(self, Self::AvailableInModal)
    }
}

/// Stable command identifier for application-level actions.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Command {
    id: String,
}

impl Command {
    /// Built-in text editing command for selecting all editable text.
    pub const TEXT_SELECT_ALL_ID: &'static str = "kui.text.select_all";
    /// Built-in text editing command for copying the selection.
    pub const TEXT_COPY_ID: &'static str = "kui.text.copy";
    /// Built-in text editing command for cutting the selection.
    pub const TEXT_CUT_ID: &'static str = "kui.text.cut";
    /// Built-in text editing command for pasting clipboard text.
    pub const TEXT_PASTE_ID: &'static str = "kui.text.paste";
    /// Built-in command for activating the current control.
    pub const ACTIVATE_ID: &'static str = "kui.activate";

    /// Create a command identifier.
    pub fn new(id: impl Into<String>) -> Self {
        Self { id: id.into() }
    }

    /// Built-in text editing command for selecting all editable text.
    pub fn text_select_all() -> Self {
        Self::new(Self::TEXT_SELECT_ALL_ID)
    }

    /// Built-in command for copying the selection.
    pub fn text_copy() -> Self {
        Self::new(Self::TEXT_COPY_ID)
    }

    /// Built-in command for cutting the selection.
    pub fn text_cut() -> Self {
        Self::new(Self::TEXT_CUT_ID)
    }

    /// Built-in command for pasting clipboard text.
    pub fn text_paste() -> Self {
        Self::new(Self::TEXT_PASTE_ID)
    }

    /// Built-in command for activating the current control.
    pub fn activate() -> Self {
        Self::new(Self::ACTIVATE_ID)
    }

    /// Borrow the command identifier.
    pub fn id(&self) -> &str {
        &self.id
    }
}

/// Menu-ready command metadata plus validation defaults.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandDescriptor {
    /// Command to invoke.
    pub command: Command,
    /// User-visible command title for palettes or future menus.
    pub title: String,
    /// Shortcuts associated with the command.
    pub shortcuts: Vec<Shortcut>,
    /// Where the command participates in keyboard resolution.
    pub scope: CommandScope,
    /// Whether blocking modal presentation hides this command.
    pub modal_policy: CommandModalPolicy,
    /// Default validation state before provider-specific validation runs.
    pub state: CommandState,
}

impl CommandDescriptor {
    /// Create a command descriptor without shortcuts.
    pub fn new(command: impl Into<Command>, title: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            title: title.into(),
            shortcuts: Vec::new(),
            scope: CommandScope::Focused,
            modal_policy: CommandModalPolicy::BlockedByModal,
            state: CommandState::default(),
        }
    }

    /// Add one shortcut.
    #[must_use]
    pub fn shortcut(mut self, shortcut: Shortcut) -> Self {
        self.shortcuts.push(shortcut);
        self
    }

    /// Return a copy with updated command scope.
    #[must_use]
    pub fn scope(mut self, scope: CommandScope) -> Self {
        self.scope = scope;
        self
    }

    /// Make the command focused-context scoped.
    #[must_use]
    pub fn focused(self) -> Self {
        self.scope(CommandScope::Focused)
    }

    /// Make the command active-scene scoped.
    #[must_use]
    pub fn scene(self) -> Self {
        self.scope(CommandScope::Scene)
    }

    /// Make the command current-window scoped.
    #[must_use]
    pub fn window(self) -> Self {
        self.scope(CommandScope::Window)
    }

    /// Make the command application scoped for the active KUI window.
    #[must_use]
    pub fn application(self) -> Self {
        self.scope(CommandScope::Application)
    }

    /// Return a copy with updated command state.
    #[must_use]
    pub fn state(mut self, state: CommandState) -> Self {
        self.state = state;
        self
    }

    /// Return a copy with updated enabled state.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.state = self.state.enabled(enabled);
        self
    }

    /// Disable this command.
    #[must_use]
    pub fn disabled(self) -> Self {
        self.enabled(false)
    }

    /// Return a copy with updated modal availability.
    #[must_use]
    pub fn modal_policy(mut self, modal_policy: CommandModalPolicy) -> Self {
        self.modal_policy = modal_policy;
        self
    }

    /// Keep this command available even while a blocking modal is active.
    #[must_use]
    pub fn available_in_modal(self) -> Self {
        self.modal_policy(CommandModalPolicy::AvailableInModal)
    }

    /// Expand this descriptor into shortcut bindings for resolution.
    pub fn bindings(&self) -> Vec<CommandBinding> {
        self.shortcuts
            .iter()
            .cloned()
            .map(|shortcut| {
                CommandBinding::new(self.command.clone(), shortcut)
                    .title(self.title.clone())
                    .scope(self.scope)
                    .state(self.state)
                    .modal_policy(self.modal_policy)
            })
            .collect()
    }
}

/// Snapshot of commands currently declared by the mounted tree.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CommandSnapshot {
    /// Visible command descriptors.
    pub commands: Vec<CommandDescriptor>,
}

/// One command candidate plus the reasons it would or would not resolve.
///
/// [`CommandSnapshot`] lists only *available* commands, so a key that resolves
/// to nothing is indistinguishable from a key with no binding at all — and
/// absence has three different causes. This lists **every** candidate in the
/// tree with each cause reported separately, so "why did this key do nothing?"
/// is answerable from a running app rather than by reading the tree by hand.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandDiagnostic {
    /// The candidate's descriptor (id, title, shortcuts, scope, state).
    pub descriptor: CommandDescriptor,
    /// Pre-order index path of the declaring element.
    pub path: Vec<usize>,
    /// Passes the [`CommandScope`] test for the current focus path / scene.
    pub scope_admitted: bool,
    /// Hidden by the topmost blocking modal.
    pub modal_blocked: bool,
    /// The validator's answer ([`CommandState::can_run`]).
    pub enabled: bool,
}

impl From<&str> for Command {
    fn from(id: &str) -> Self {
        Self::new(id)
    }
}

impl From<String> for Command {
    fn from(id: String) -> Self {
        Self::new(id)
    }
}

/// Shortcut key identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ShortcutKey {
    /// Match by logical key meaning.
    Logical(Key),
    /// Match by physical key location.
    Physical(PhysicalKey),
}

/// Keyboard shortcut descriptor.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shortcut {
    /// Key identity to match.
    pub key: ShortcutKey,
    /// Required modifier state.
    pub modifiers: Modifiers,
    /// Whether repeated key-down events should trigger this shortcut.
    pub allow_repeat: bool,
}

impl Shortcut {
    /// Create a logical-key shortcut.
    pub fn logical(key: Key, modifiers: Modifiers) -> Self {
        Self {
            key: ShortcutKey::Logical(key),
            modifiers,
            allow_repeat: false,
        }
    }

    /// Create a physical-key shortcut.
    pub fn physical(key: PhysicalKey, modifiers: Modifiers) -> Self {
        Self {
            key: ShortcutKey::Physical(key),
            modifiers,
            allow_repeat: false,
        }
    }

    /// Allow repeated key-down events to match.
    pub fn repeat(mut self, allow_repeat: bool) -> Self {
        self.allow_repeat = allow_repeat;
        self
    }

    /// Returns true if this shortcut matches a keyboard event.
    pub fn matches_event(&self, event: &KeyboardEvent) -> bool {
        let KeyboardEvent::Pressed {
            key,
            physical_key,
            modifiers,
            repeat,
            ..
        } = event
        else {
            return false;
        };

        if self.modifiers != *modifiers || (*repeat && !self.allow_repeat) {
            return false;
        }

        match &self.key {
            ShortcutKey::Logical(expected) => expected == key,
            ShortcutKey::Physical(expected) => expected == physical_key,
        }
    }
}

/// Associates a command with a keyboard shortcut.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CommandBinding {
    /// Command to invoke.
    pub command: Command,
    /// User-visible title for command palettes or future menus.
    pub title: String,
    /// Shortcut that triggers the command.
    pub shortcut: Shortcut,
    /// Where the command participates in keyboard resolution.
    pub scope: CommandScope,
    /// Runtime validation state.
    pub state: CommandState,
    /// Whether blocking modal presentation hides this command.
    pub modal_policy: CommandModalPolicy,
}

impl CommandBinding {
    /// Create a command binding.
    pub fn new(command: Command, shortcut: Shortcut) -> Self {
        Self {
            title: command.id().to_string(),
            command,
            shortcut,
            scope: CommandScope::Focused,
            state: CommandState::default(),
            modal_policy: CommandModalPolicy::BlockedByModal,
        }
    }

    /// Return a copy with a user-visible command title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Return a copy with the provided command scope.
    #[must_use]
    pub fn scope(mut self, scope: CommandScope) -> Self {
        self.scope = scope;
        self
    }

    /// Make the command focused-context scoped.
    #[must_use]
    pub fn focused(self) -> Self {
        self.scope(CommandScope::Focused)
    }

    /// Make the command active-scene scoped.
    #[must_use]
    pub fn scene(self) -> Self {
        self.scope(CommandScope::Scene)
    }

    /// Make the command current-window scoped.
    #[must_use]
    pub fn window(self) -> Self {
        self.scope(CommandScope::Window)
    }

    /// Make the command application scoped for the active KUI window.
    #[must_use]
    pub fn application(self) -> Self {
        self.scope(CommandScope::Application)
    }

    /// Return a copy with updated validation state.
    #[must_use]
    pub fn state(mut self, state: CommandState) -> Self {
        self.state = state;
        self
    }

    /// Return a copy with updated enabled state.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.state = self.state.enabled(enabled);
        self
    }

    /// Disable this binding.
    #[must_use]
    pub fn disabled(self) -> Self {
        self.enabled(false)
    }

    /// Return a copy with updated modal availability.
    #[must_use]
    pub fn modal_policy(mut self, modal_policy: CommandModalPolicy) -> Self {
        self.modal_policy = modal_policy;
        self
    }

    /// Keep this command available even while a blocking modal is active.
    #[must_use]
    pub fn available_in_modal(self) -> Self {
        self.modal_policy(CommandModalPolicy::AvailableInModal)
    }

    /// Returns true when this enabled binding matches the keyboard event.
    pub fn matches_event(&self, event: &KeyboardEvent) -> bool {
        self.state.can_run() && self.shortcut.matches_event(event)
    }

    /// Convert this shortcut binding into a one-shortcut descriptor.
    pub fn descriptor(&self) -> CommandDescriptor {
        CommandDescriptor {
            command: self.command.clone(),
            title: self.title.clone(),
            shortcuts: vec![self.shortcut.clone()],
            scope: self.scope,
            modal_policy: self.modal_policy,
            state: self.state,
        }
    }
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
/// - IME input for CJK languages
/// - Platform-specific text transformations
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
    /// - `modifiers`: Modifier keys held at time of press
    /// - `repeat`: Whether this is a repeat event from holding the key
    /// - `text`: The text produced by this key press (if any)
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
        /// and `Some` for keys that produce text input.
        text: Option<String>,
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
