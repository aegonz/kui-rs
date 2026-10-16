//! Keyboard command dispatch for [`ViewContainer`].

use crate::command::{CommandResolver, KeyboardInputResolution, KeyboardInputResolver};
use crate::component::{CommandContext, EventOutcome, InputEvent};
use crate::input::{Command, CommandDiagnostic, CommandScope, CommandSnapshot};

use super::ViewContainer;

impl ViewContainer {
    /// Return a snapshot of visible commands declared by the current tree.
    pub fn command_snapshot(&self) -> CommandSnapshot {
        self.reconciler
            .root()
            .map_or_else(CommandSnapshot::default, |root| {
                CommandResolver::snapshot(
                    root,
                    self.cached_focus_path.as_deref(),
                    self.active_scene_id.as_ref(),
                )
            })
    }

    /// Every command candidate in the current tree, with the reasons each
    /// would or would not resolve.
    ///
    /// Unlike [`Self::command_snapshot`], nothing is filtered out — a command
    /// that silently does nothing appears here with the cause named
    /// (`scope_admitted` / `modal_blocked` / `enabled`). Surfaced over the
    /// devtools channel as the `commands` verb.
    pub fn command_diagnostics(&self) -> Vec<CommandDiagnostic> {
        self.reconciler.root().map_or_else(Vec::new, |root| {
            CommandResolver::diagnostics(
                root,
                self.cached_focus_path.as_deref(),
                self.active_scene_id.as_ref(),
            )
        })
    }

    /// Resolve only high-level commands for a keyboard event.
    ///
    /// This is used by the framework dispatch pipeline before Tab traversal
    /// and raw focused keyboard delivery.
    pub(super) fn route_keyboard_command(&mut self, event: &InputEvent) -> EventOutcome {
        self.refresh_focus_path_after_layout();

        let resolution = {
            let Some(root) = self.reconciler.root() else {
                return EventOutcome::ignored();
            };
            KeyboardInputResolver::resolve(
                root,
                event,
                self.cached_focus_path.as_deref(),
                self.active_scene_id.as_ref(),
            )
        };

        match resolution {
            KeyboardInputResolution::Command(resolution) => {
                self.dispatch_keyboard_command(resolution)
            }
            KeyboardInputResolution::FocusedInput | KeyboardInputResolution::Ignored => {
                EventOutcome::ignored()
            }
        }
    }

    /// Dispatch a command to the focused element, as if it had been triggered
    /// by a menu or toolbar rather than a keyboard chord.
    ///
    /// Routes to the focused element (the target for edit commands like
    /// copy/cut/paste). Returns `EventOutcome::ignored()` when nothing is
    /// focused or the focused element doesn't handle the command.
    ///
    /// Only the focused element itself is consulted — ancestor command
    /// bindings and scene/window-scoped commands are not resolved here;
    /// this is for edit-style commands the focused element handles directly.
    ///
    /// Note: dispatch targets the *currently* focused element. If an overlay
    /// interaction blurred the field (e.g. a `blur_on_outside_press` field
    /// losing focus to a menu click), this returns `ignored` — menu glue must
    /// keep focus on the field (or restore it) before dispatching.
    pub fn dispatch_command(&mut self, command: Command) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        self.refresh_focus_path_after_layout();
        let Some(focused_id) = self.interaction_state.focused() else {
            return EventOutcome::ignored();
        };
        let Some(path) = self.id_to_path.get(&focused_id).cloned() else {
            return EventOutcome::ignored();
        };
        let outcome = {
            let Some((element, bounds)) = self.element_at_path_mut(&path) else {
                return EventOutcome::ignored();
            };
            // A stale map entry must not deliver to whatever element now
            // lives at the old path.
            if element.element_id() != focused_id {
                return EventOutcome::ignored();
            }
            let context = CommandContext::new(CommandScope::Focused, Some(focused_id))
                .with_current_opt(Some(element.element_id()));
            let outcome = element.on_command(&command, &context, bounds);
            let invalidate_captures = super::event_dispatch::route_source_invalidation(
                element,
                &outcome,
                &dirty_registry,
            );
            self.invalidate_event_boundaries(invalidate_captures, &path);
            outcome
        };
        // Mirror the keyboard path: handled commands apply their invalidation
        // (layout/redraw/focus requests) through the same channel.
        if outcome.is_handled() {
            self.apply_event_result(&outcome);
        }
        outcome
    }

    fn dispatch_keyboard_command(
        &mut self,
        resolution: crate::command::CommandResolution,
    ) -> EventOutcome {
        let focused_id = self.interaction_state.focused();
        let scope = resolution.binding.scope;
        let command = resolution.binding.command;
        self.dispatch_command_to_path(&resolution.path, command, scope, focused_id)
    }

    pub(super) fn dispatch_command_to_path(
        &mut self,
        path: &[usize],
        command: Command,
        scope: CommandScope,
        focused_id: Option<crate::interaction::ElementId>,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        // Permissive like every sibling consumer of a cached path
        // (audit G4): the accessibility `Action::Click` handler feeds
        // this `cached_focus_path`, which can be stale in the
        // rebuild→layout window — a command to a path that no longer
        // resolves must miss, never abort the app.
        let Some((element, bounds)) = self.element_at_path_mut(path) else {
            return EventOutcome::ignored();
        };

        let context =
            CommandContext::new(scope, focused_id).with_current_opt(Some(element.element_id()));
        let outcome = element.on_command(&command, &context, bounds);
        let invalidate_captures =
            super::event_dispatch::route_source_invalidation(element, &outcome, &dirty_registry);
        self.invalidate_event_boundaries(invalidate_captures, path);
        outcome
    }
}
