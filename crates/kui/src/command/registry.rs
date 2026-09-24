//! App-level registry mapping command ids to handlers and metadata.
//!
//! [`CommandRegistry`] is the imperative-control surface for the
//! command/keyboard system. Where the in-tree
//! [`crate::input::CommandBinding`] declarations and the
//! [`crate::command::CommandResolver`](super::CommandResolver) handle
//! "the user pressed Cmd+S, find the closest binding," the registry handles
//! "an external surface (command palette, toolbar, menu) wants to invoke
//! `kui.file.save` by id, regardless of focus."
//!
//! # Why a registry on top of bindings
//!
//! - **Command palette**: a Cmd+K-style flat list needs to enumerate every
//!   *known* command in the app, not only those whose declaring elements are
//!   currently mounted. The registry is that flat list.
//! - **Toolbar / menu items**: a button can render itself based on a command
//!   descriptor (title, shortcut, enabled state) and dispatch by id without
//!   knowing the underlying handler.
//! - **Tests and scripting**: external test harnesses can fire commands by id
//!   instead of synthesising key events.
//!
//! # Conflict policy
//!
//! Re-registering the same [`crate::input::Command`] id replaces the previous
//! handler and descriptor — registries are mutable knobs, not append-only
//! event streams. [`Self::invoke`] returns `false` when the id isn't
//! registered, so callers can decide whether absence is a programming error
//! or expected (e.g. an optional plugin command).

use std::sync::Arc;

use parking_lot::RwLock;
use rustc_hash::FxHashMap;

use crate::input::{Command, CommandDescriptor};

type CommandHandler = Arc<dyn Fn() + Send + Sync>;

/// One registered command — descriptor for surfaces that present it, plus the
/// handler the registry invokes when the command fires.
#[derive(Clone)]
pub struct RegisteredCommand {
    descriptor: CommandDescriptor,
    handler: CommandHandler,
}

impl RegisteredCommand {
    /// User-visible metadata (title, shortcuts, scope).
    #[inline]
    #[must_use]
    pub fn descriptor(&self) -> &CommandDescriptor {
        &self.descriptor
    }

    /// Run the registered handler.
    #[inline]
    pub fn invoke(&self) {
        (self.handler)();
    }
}

impl std::fmt::Debug for RegisteredCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredCommand")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

/// Thread-safe registry of commands. Cheap to clone (`Arc` inside) so
/// component services and external surfaces can share one instance.
#[derive(Clone, Default)]
pub struct CommandRegistry {
    inner: Arc<RwLock<FxHashMap<Command, RegisteredCommand>>>,
}

impl std::fmt::Debug for CommandRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandRegistry")
            .field("count", &self.len())
            .finish_non_exhaustive()
    }
}

impl CommandRegistry {
    /// Empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a command. Replaces the handler/descriptor for any prior
    /// registration of the same [`Command`] id; returns the previous entry
    /// when one existed.
    pub fn register<F>(
        &self,
        descriptor: CommandDescriptor,
        handler: F,
    ) -> Option<RegisteredCommand>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let entry = RegisteredCommand {
            descriptor: descriptor.clone(),
            handler: Arc::new(handler),
        };
        self.inner.write().insert(descriptor.command, entry)
    }

    /// Remove a command by id. Returns the removed entry if present.
    pub fn unregister(&self, command: &Command) -> Option<RegisteredCommand> {
        self.inner.write().remove(command)
    }

    /// Invoke a command by id. Returns `true` if the command was registered
    /// and executed, `false` if no entry exists for that id.
    pub fn invoke(&self, command: &Command) -> bool {
        let handler = self.inner.read().get(command).cloned();
        if let Some(entry) = handler {
            entry.invoke();
            true
        } else {
            false
        }
    }

    /// Look up a registered command without invoking it.
    pub fn get(&self, command: &Command) -> Option<RegisteredCommand> {
        self.inner.read().get(command).cloned()
    }

    /// Snapshot of every registered descriptor. Order is not guaranteed; sort
    /// by `title` if a deterministic palette ordering is needed.
    #[must_use]
    pub fn descriptors(&self) -> Vec<CommandDescriptor> {
        self.inner
            .read()
            .values()
            .map(|entry| entry.descriptor.clone())
            .collect()
    }

    /// Total number of registered commands.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    /// Whether the registry contains no registrations.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }

    /// Drop every registration. Useful for tests and for re-seeding the
    /// registry on hot-reload.
    pub fn clear(&self) {
        self.inner.write().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn descriptor(id: &str, title: &str) -> CommandDescriptor {
        CommandDescriptor::new(Command::new(id), title)
    }

    #[test]
    fn empty_registry_has_no_descriptors() {
        let registry = CommandRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.descriptors().is_empty());
    }

    #[test]
    fn registering_a_command_lets_invoke_run_the_handler() {
        let registry = CommandRegistry::new();
        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();
        registry.register(descriptor("kui.file.save", "Save"), move || {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });
        assert!(registry.invoke(&Command::new("kui.file.save")));
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn invoking_an_unregistered_command_returns_false() {
        let registry = CommandRegistry::new();
        assert!(!registry.invoke(&Command::new("kui.nope")));
    }

    #[test]
    fn re_registering_replaces_handler_and_returns_previous() {
        let registry = CommandRegistry::new();
        let first_calls = Arc::new(AtomicU32::new(0));
        let second_calls = Arc::new(AtomicU32::new(0));
        let f = first_calls.clone();
        registry.register(descriptor("kui.demo", "Demo"), move || {
            f.fetch_add(1, Ordering::Relaxed);
        });
        let s = second_calls.clone();
        let prev = registry.register(descriptor("kui.demo", "Demo (v2)"), move || {
            s.fetch_add(1, Ordering::Relaxed);
        });
        assert!(prev.is_some());
        assert!(registry.invoke(&Command::new("kui.demo")));
        assert_eq!(first_calls.load(Ordering::Relaxed), 0);
        assert_eq!(second_calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn unregister_removes_the_command_and_returns_previous_entry() {
        let registry = CommandRegistry::new();
        let counter = Arc::new(AtomicU32::new(0));
        let counter_clone = counter.clone();
        registry.register(descriptor("kui.toggle", "Toggle"), move || {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });
        let removed = registry.unregister(&Command::new("kui.toggle"));
        assert!(removed.is_some());
        assert!(!registry.invoke(&Command::new("kui.toggle")));
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn descriptors_returns_every_registration() {
        let registry = CommandRegistry::new();
        registry.register(descriptor("kui.a", "Alpha"), || {});
        registry.register(descriptor("kui.b", "Beta"), || {});
        registry.register(descriptor("kui.c", "Gamma"), || {});
        let mut titles: Vec<_> = registry
            .descriptors()
            .into_iter()
            .map(|d| d.title)
            .collect();
        titles.sort();
        assert_eq!(titles, vec!["Alpha", "Beta", "Gamma"]);
    }

    #[test]
    fn clone_shares_registry_state() {
        let registry = CommandRegistry::new();
        let other = registry.clone();
        registry.register(descriptor("kui.shared", "Shared"), || {});
        assert_eq!(other.len(), 1);
        other.unregister(&Command::new("kui.shared"));
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn clear_removes_every_registration() {
        let registry = CommandRegistry::new();
        registry.register(descriptor("kui.a", "Alpha"), || {});
        registry.register(descriptor("kui.b", "Beta"), || {});
        registry.clear();
        assert!(registry.is_empty());
    }

    #[test]
    fn get_returns_descriptor_without_invoking() {
        let registry = CommandRegistry::new();
        let counter = Arc::new(AtomicU32::new(0));
        let c = counter.clone();
        registry.register(descriptor("kui.peek", "Peek"), move || {
            c.fetch_add(1, Ordering::Relaxed);
        });
        let entry = registry.get(&Command::new("kui.peek")).unwrap();
        assert_eq!(entry.descriptor().title, "Peek");
        assert_eq!(counter.load(Ordering::Relaxed), 0);
    }
}
