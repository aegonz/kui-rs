//! Keyboard shortcut wrapper that moves focus into a view subtree.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyElement, CommandContext, CommandProvider, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, Lifecycle, View,
};
use crate::input::{Command, CommandBinding};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A wrapper that focuses the first focusable descendant when a command runs.
#[derive(Clone)]
pub struct FocusShortcut<V> {
    child: V,
    binding: CommandBinding,
}

impl<V: View> FocusShortcut<V> {
    /// Create a focus shortcut wrapper with one command binding.
    #[must_use]
    pub fn new(child: V, binding: CommandBinding) -> Self {
        Self { child, binding }
    }
}

impl<V: View> View for FocusShortcut<V> {
    type Element = FocusShortcutElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        FocusShortcutElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            binding: self.binding.clone(),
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
        element.binding.clone_from(&self.binding);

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

/// Element backing for [`FocusShortcut`].
pub struct FocusShortcutElement {
    id: ElementId,
    child: ElementNode,
    binding: CommandBinding,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for FocusShortcutElement {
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

impl CommandProvider for FocusShortcutElement {
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        if self.binding.state.is_visible() {
            commands.push(self.binding.clone());
        }
    }

    fn on_command(
        &mut self,
        command: &Command,
        _ctx: &CommandContext,
        _bounds: Rect,
    ) -> EventOutcome {
        if self.binding.command != *command || !self.binding.state.can_run() {
            return EventOutcome::ignored();
        }

        first_focusable_descendant(self.child.as_ref())
            .map_or_else(EventOutcome::ignored, EventOutcome::focus)
    }
}

fn first_focusable_descendant(element: &dyn AnyElement) -> Option<ElementId> {
    if element.focus_behavior().can_focus() {
        return Some(element.element_id());
    }

    if element.is_semantic_boundary() {
        return None;
    }

    element
        .children()
        .iter()
        .find_map(|child| first_focusable_descendant(child.as_ref()))
}

impl Lifecycle for FocusShortcutElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for FocusShortcutElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::component::{Element, InteractionModifiers};
    use crate::composites::Button;
    use crate::environment::Environment;
    use crate::input::{Key, Modifiers, Shortcut};

    fn binding(id: &str, key: char) -> CommandBinding {
        CommandBinding::new(
            Command::new(id),
            Shortcut::logical(Key::Character(key), Modifiers::empty()),
        )
    }

    #[test]
    fn binding_is_collected_when_visible() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = FocusShortcut::new(Empty, binding("app.focus", 'f'));
        let element = view.build(&mut ctx);
        let mut commands = Vec::new();

        CommandProvider::collect_keyboard_commands(&element, &mut commands);

        assert_eq!(commands.len(), 1);
        assert_eq!(commands[0].command.id(), "app.focus");
    }

    #[test]
    fn command_focuses_first_focusable_descendant() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = Button::text("Focus").focus_on_keyboard_command(binding("app.focus", 'f'));
        let mut element = view.build(&mut ctx);
        let command_ctx = CommandContext::new(crate::input::CommandScope::Focused, None);
        let target_id = first_focusable_descendant(Element::children(&element)[0].as_ref())
            .expect("button should be focusable");

        assert_eq!(
            CommandProvider::on_command(
                &mut element,
                &Command::new("app.focus"),
                &command_ctx,
                Rect::ZERO,
            ),
            EventOutcome::focus(target_id)
        );
    }

    #[test]
    fn missing_focusable_descendant_ignores_command() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = FocusShortcut::new(Empty, binding("app.focus", 'f'));
        let mut element = view.build(&mut ctx);
        let command_ctx = CommandContext::new(crate::input::CommandScope::Focused, None);

        assert_eq!(
            CommandProvider::on_command(
                &mut element,
                &Command::new("app.focus"),
                &command_ctx,
                Rect::ZERO,
            ),
            EventOutcome::ignored()
        );
    }
}
