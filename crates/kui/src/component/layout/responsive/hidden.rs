//! [`ResponsiveHidden`] subtree visibility gate.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, CommandProvider, Element, EventContext, EventHandler, EventOutcome, InputEvent,
    Lifecycle, OverlayProvider, View,
};
use crate::input::CommandBinding;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::overlay::OverlayRequest;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::Responsive;

use super::shared::collect_overlay_requests_recursive;

/// Hide a subtree based on responsive conditions.
#[derive(Clone, Debug)]
pub struct ResponsiveHidden<V> {
    child: V,
    hidden: Responsive<bool>,
}

impl<V> ResponsiveHidden<V> {
    /// Create responsive hidden wrapper.
    #[inline]
    pub const fn new(child: V, hidden: Responsive<bool>) -> Self {
        Self { child, hidden }
    }
}

impl<V: View> View for ResponsiveHidden<V> {
    type Element = ResponsiveHiddenElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ResponsiveHiddenElement {
            id: ElementId::new(),
            child: self.child.build_any(ctx),
            hidden: self.hidden.clone(),
            resolved_hidden: false,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let hidden_changed = element.hidden != self.hidden;
        element.hidden = self.hidden.clone();
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if hidden_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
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
            RebuildOutcome::StructureChanged
        };
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ResponsiveHidden`].
pub struct ResponsiveHiddenElement {
    id: ElementId,
    child: ElementNode,
    hidden: Responsive<bool>,
    resolved_hidden: bool,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for ResponsiveHiddenElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        self.resolved_hidden = *self.hidden.resolve(&ctx.style_context());
        if self.resolved_hidden {
            self.child_bounds = Rect::ZERO;
            return constraints.constrain(Size::ZERO);
        }
        // Single-pass: lay out the child (owner caches it), then record its
        // LOCAL bounds at the resolved size (folded in from layout_children).
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(child_size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        if !self.resolved_hidden {
            self.child.render(ctx, size);
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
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
}

impl OverlayProvider for ResponsiveHiddenElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if !self.resolved_hidden {
            collect_overlay_requests_recursive(self.child.as_ref(), requests);
        }
    }

    fn allows_overlay_descendant_collection(&self) -> bool {
        false
    }
}

impl CommandProvider for ResponsiveHiddenElement {
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        if !self.resolved_hidden {
            self.child.collect_keyboard_commands(commands);
        }
    }
}

impl Lifecycle for ResponsiveHiddenElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }
}

impl EventHandler for ResponsiveHiddenElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if self.resolved_hidden {
            EventOutcome::ignored()
        } else {
            self.child.on_event(event, ctx, bounds)
        }
    }
}
