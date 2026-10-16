//! Keyboard command declaration wrapper.

use std::sync::Arc;

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    CommandContext, CommandProvider, Element, EventContext, EventHandler, EventOutcome, InputEvent,
    Lifecycle, View,
};
use crate::input::{Command, CommandBinding, CommandDescriptor, CommandState};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

type CommandValidator = dyn Fn(&Command, CommandState) -> CommandState + Send + Sync;
type SharedCommandValidator = Arc<CommandValidator>;

/// A wrapper that declares keyboard commands for a view subtree.
#[derive(Clone)]
pub struct KeyboardCommand<V> {
    child: V,
    bindings: Vec<CommandBinding>,
    action: Arc<dyn Fn() + Send + Sync>,
    validator: SharedCommandValidator,
}

impl<V: View> KeyboardCommand<V> {
    /// Create a command wrapper with one binding.
    pub fn new<F>(child: V, binding: CommandBinding, action: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self {
            child,
            bindings: vec![binding],
            action: Arc::new(action),
            validator: Arc::new(|_, state| state),
        }
    }

    /// Create a command wrapper from a menu-ready descriptor.
    pub fn from_descriptor<F>(child: V, descriptor: CommandDescriptor, action: F) -> Self
    where
        F: Fn() + Send + Sync + 'static,
    {
        Self {
            child,
            bindings: descriptor.bindings(),
            action: Arc::new(action),
            validator: Arc::new(|_, state| state),
        }
    }

    /// Add another shortcut binding that invokes the same action.
    #[must_use]
    pub fn binding(mut self, binding: CommandBinding) -> Self {
        self.bindings.push(binding);
        self
    }

    /// Add dynamic validation for this command declaration.
    #[must_use]
    pub fn validate_with<F>(mut self, validator: F) -> Self
    where
        F: Fn(&Command, CommandState) -> CommandState + Send + Sync + 'static,
    {
        self.validator = Arc::new(validator);
        self
    }
}

impl<V: View> View for KeyboardCommand<V> {
    type Element = KeyboardCommandElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        KeyboardCommandElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            bindings: self.bindings.clone(),
            action: self.action.clone(),
            validator: self.validator.clone(),
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): callback/config rebinds are
    /// not user-visible changes; the child's outcome passes through and
    /// a child type switch (element replacement) is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        element.bindings.clone_from(&self.bindings);
        element.action = self.action.clone();
        element.validator = self.validator.clone();

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            crate::component::RebuildOutcome::StructureChanged
        };

        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`KeyboardCommand`].
pub struct KeyboardCommandElement {
    id: ElementId,
    child: ElementNode,
    bindings: Vec<CommandBinding>,
    action: Arc<dyn Fn() + Send + Sync>,
    validator: SharedCommandValidator,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for KeyboardCommandElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: pass constraints straight through to the child
        // (the owner caches it), then mirror the child's size as our own. The
        // child sits at our local origin, matching the full-bounds rect the old
        // `layout_children` stored.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(crate::layout::Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl CommandProvider for KeyboardCommandElement {
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        commands.extend(self.bindings.iter().filter_map(|binding| {
            let mut binding = binding.clone();
            binding.state = (self.validator)(&binding.command, binding.state);
            binding.state.is_visible().then_some(binding)
        }));
    }

    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.bindings.iter().any(|binding| {
            binding.command == *command
                && (self.validator)(&binding.command, binding.state).can_run()
        }) {
            (self.action)();
            EventOutcome::handled()
        } else {
            EventOutcome::ignored()
        }
    }
}

impl Lifecycle for KeyboardCommandElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for KeyboardCommandElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::component::View;
    use crate::component::primitives::{Empty, TextView};
    use crate::environment::Environment;
    use crate::input::{Key, Modifiers, PhysicalKey, PhysicalKeyCode, Shortcut};

    fn binding(id: &str, key: char) -> CommandBinding {
        CommandBinding::new(
            Command::new(id),
            Shortcut::logical(Key::Character(key), Modifiers::empty()),
        )
    }

    #[test]
    fn binding_builder_collects_visible_bindings_with_validation_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = KeyboardCommand::new(Empty, binding("app.primary", 'p'), || {})
            .binding(binding("app.secondary", 's').disabled())
            .binding(binding("app.alternate", 'a'));
        let element = view.build(&mut ctx);
        let mut commands = Vec::new();

        element.collect_keyboard_commands(&mut commands);

        assert_eq!(commands.len(), 3);
        assert_eq!(commands[0].command.id(), "app.primary");
        assert_eq!(commands[1].command.id(), "app.secondary");
        assert!(!commands[1].state.can_run());
        assert_eq!(commands[2].command.id(), "app.alternate");
    }

    #[test]
    fn validator_can_hide_or_disable_commands() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = KeyboardCommand::new(Empty, binding("app.primary", 'p'), || {})
            .binding(binding("app.hidden", 'h'))
            .validate_with(|command, state| {
                if command.id() == "app.hidden" {
                    CommandState::HIDDEN
                } else {
                    state.disabled()
                }
            });
        let element = view.build(&mut ctx);
        let mut commands = Vec::new();

        element.collect_keyboard_commands(&mut commands);

        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command.id(), "app.primary");
        assert!(!commands[0].state.can_run());
    }

    #[test]
    fn on_command_runs_matching_enabled_binding_only() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let called = Arc::new(AtomicBool::new(false));
        let called_for_action = called.clone();
        let view = KeyboardCommand::new(Empty, binding("app.run", 'r'), move || {
            called_for_action.store(true, Ordering::SeqCst);
        });
        let mut element = view.build(&mut ctx);
        let command_ctx = CommandContext::new(crate::input::CommandScope::Focused, None);

        assert_eq!(
            element.on_command(&Command::new("app.other"), &command_ctx, Rect::ZERO),
            EventOutcome::ignored()
        );
        assert!(!called.load(Ordering::SeqCst));

        assert_eq!(
            element.on_command(&Command::new("app.run"), &command_ctx, Rect::ZERO),
            EventOutcome::handled()
        );
        assert!(called.load(Ordering::SeqCst));
    }

    #[test]
    fn rebuild_replaces_child_when_view_type_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let initial = KeyboardCommand::new(Empty, binding("app.run", 'r'), || {});
        let mut element = initial.build(&mut ctx);
        let replacement =
            KeyboardCommand::new(TextView::new("replacement"), binding("app.run", 'r'), || {});

        assert!(replacement.rebuild(&mut element, &mut ctx));
        assert_eq!(element.children().len(), 1);
    }

    #[test]
    fn rebuild_updates_bindings_when_child_type_matches() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let initial = KeyboardCommand::new(Empty, binding("app.old", 'o'), || {});
        let mut element = initial.build(&mut ctx);
        let called = Arc::new(AtomicBool::new(false));
        let called_for_action = called.clone();
        let replacement = KeyboardCommand::new(
            Empty,
            CommandBinding::new(
                Command::new("app.new"),
                Shortcut::physical(
                    PhysicalKey::Code(PhysicalKeyCode::KeyN),
                    Modifiers::primary_shortcut(),
                ),
            ),
            move || called_for_action.store(true, Ordering::SeqCst),
        );
        let mut commands = Vec::new();
        let command_ctx = CommandContext::new(crate::input::CommandScope::Focused, None);

        assert!(!replacement.rebuild(&mut element, &mut ctx));
        element.collect_keyboard_commands(&mut commands);
        assert_eq!(
            element.on_command(&Command::new("app.new"), &command_ctx, Rect::ZERO),
            EventOutcome::handled()
        );

        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command.id(), "app.new");
        assert!(called.load(Ordering::SeqCst));
    }
}
