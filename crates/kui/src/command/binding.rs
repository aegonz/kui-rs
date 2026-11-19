//! Keyboard command identity and bindings: commands, their scopes, state
//! and descriptors, and the shortcuts bound to them. Routing commands to
//! elements is the UI's work, so this sits apart from the key vocabulary
//! in `input/keyboard.rs`; `kui::input` re-exports it.

use crate::input::{Key, KeyboardEvent, Modifiers, PhysicalKey};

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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{NamedKey, PhysicalKeyCode};

    #[test]
    fn shortcut_matches_logical_pressed_event_and_ignores_repeat_by_default() {
        let shortcut = Shortcut::logical(Key::Character('s'), Modifiers::empty());
        let event = KeyboardEvent::Pressed {
            key: Key::Character('s'),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyS),
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        };
        let repeat_event = KeyboardEvent::Pressed {
            key: Key::Character('s'),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyS),
            modifiers: Modifiers::empty(),
            repeat: true,
            text: None,
        };

        assert!(shortcut.matches_event(&event));
        assert!(!shortcut.matches_event(&repeat_event));
        assert!(shortcut.repeat(true).matches_event(&repeat_event));
    }

    #[test]
    fn shortcut_matches_physical_key_across_logical_layouts() {
        let shortcut =
            Shortcut::physical(PhysicalKey::Code(PhysicalKeyCode::KeyQ), Modifiers::empty());
        let event = KeyboardEvent::Pressed {
            key: Key::Character('a'),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyQ),
            modifiers: Modifiers::empty(),
            repeat: false,
            text: Some("a".to_string()),
        };

        assert!(shortcut.matches_event(&event));
    }

    #[test]
    fn shortcut_ignores_non_pressed_events() {
        let shortcut = Shortcut::logical(Key::Character('s'), Modifiers::empty());
        let event = KeyboardEvent::Released {
            key: Key::Character('s'),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyS),
            modifiers: Modifiers::empty(),
        };

        assert!(!shortcut.matches_event(&event));
    }

    #[test]
    fn command_binding_keeps_command_and_shortcut_together() {
        let command = Command::new("orders.cancel_all");
        let shortcut = Shortcut::logical(Key::Named(NamedKey::Escape), Modifiers::empty());
        let binding = CommandBinding::new(command, shortcut);

        assert_eq!(binding.command.id(), "orders.cancel_all");
        assert_eq!(
            binding.shortcut.key,
            ShortcutKey::Logical(Key::Named(NamedKey::Escape))
        );
    }

    #[test]
    fn command_binding_builder_sets_scope_enabled_and_modal_policy() {
        let command = Command::from(String::from("app.save"));
        let shortcut = Shortcut::logical(Key::Character('s'), Modifiers::primary_shortcut());
        let event = KeyboardEvent::Pressed {
            key: Key::Character('s'),
            physical_key: PhysicalKey::Code(PhysicalKeyCode::KeyS),
            modifiers: Modifiers::primary_shortcut(),
            repeat: false,
            text: None,
        };

        let binding = CommandBinding::new(command, shortcut)
            .scene()
            .modal_policy(CommandModalPolicy::AvailableInModal);

        assert_eq!(binding.command.id(), "app.save");
        assert_eq!(binding.scope, CommandScope::Scene);
        assert!(binding.state.enabled);
        assert_eq!(binding.modal_policy, CommandModalPolicy::AvailableInModal);
        assert!(binding.modal_policy.allows_when_modal());
        assert!(binding.matches_event(&event));

        let disabled = binding.clone().disabled();
        assert!(!disabled.state.enabled);
        assert!(!disabled.matches_event(&event));

        assert_eq!(
            disabled.enabled(true).focused().scope,
            CommandScope::Focused
        );
        assert_eq!(binding.clone().window().scope, CommandScope::Window);
        assert_eq!(
            binding.clone().application().scope,
            CommandScope::Application
        );
        assert!(!CommandModalPolicy::BlockedByModal.allows_when_modal());
    }

    #[test]
    fn command_descriptor_expands_to_bindings_with_metadata() {
        let shortcut = Shortcut::logical(Key::Character('p'), Modifiers::primary_shortcut());
        let descriptor = CommandDescriptor::new("app.palette", "Command Palette")
            .shortcut(shortcut.clone())
            .application()
            .disabled()
            .available_in_modal();

        let bindings = descriptor.bindings();

        assert_eq!(bindings.len(), 1);
        assert_eq!(bindings[0].command.id(), "app.palette");
        assert_eq!(bindings[0].title, "Command Palette");
        assert_eq!(bindings[0].shortcut, shortcut);
        assert_eq!(bindings[0].scope, CommandScope::Application);
        assert!(!bindings[0].state.can_run());
        assert_eq!(
            bindings[0].modal_policy,
            CommandModalPolicy::AvailableInModal
        );
    }

    #[test]
    fn text_edit_command_ids_are_stable() {
        assert_eq!(Command::text_copy().id(), "kui.text.copy");
        assert_eq!(Command::text_cut().id(), "kui.text.cut");
        assert_eq!(Command::text_paste().id(), "kui.text.paste");
        assert_eq!(Command::TEXT_COPY_ID, "kui.text.copy");
        assert_eq!(Command::TEXT_CUT_ID, "kui.text.cut");
        assert_eq!(Command::TEXT_PASTE_ID, "kui.text.paste");
    }
}
