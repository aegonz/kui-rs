//! Cursor style modifiers.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::input::CursorStyle;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Flexibility, Point, Rect, Size};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

type CursorAtFn = Arc<dyn Fn(Point, Rect) -> Option<CursorStyle> + Send + Sync>;

#[derive(Clone)]
enum CursorResolver {
    Static(CursorStyle),
    Dynamic(CursorAtFn),
}

impl CursorResolver {
    #[inline]
    fn resolve(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        match self {
            Self::Static(cursor) => Some(*cursor),
            Self::Dynamic(resolve) => resolve(local_pos, bounds),
        }
    }

    #[inline]
    fn static_cursor(&self) -> Option<CursorStyle> {
        match self {
            Self::Static(cursor) => Some(*cursor),
            Self::Dynamic(_) => None,
        }
    }
}

/// A wrapper that requests a cursor style for its content.
#[derive(Clone)]
pub struct CursorArea<V> {
    child: V,
    resolver: CursorResolver,
}

impl<V: View> CursorArea<V> {
    /// Create a cursor style wrapper.
    #[inline]
    pub fn new(child: V, cursor: CursorStyle) -> Self {
        Self {
            child,
            resolver: CursorResolver::Static(cursor),
        }
    }

    /// Create a position-dependent cursor style wrapper.
    ///
    /// The resolver receives a position in this wrapper's local coordinate
    /// space plus this wrapper's absolute bounds. Returning `None` means this
    /// wrapper has no cursor opinion at that point, so ancestors/default can
    /// inherit normally.
    #[inline]
    pub fn at<F>(child: V, resolve: F) -> Self
    where
        F: Fn(Point, Rect) -> Option<CursorStyle> + Send + Sync + 'static,
    {
        Self {
            child,
            resolver: CursorResolver::Dynamic(Arc::new(resolve)),
        }
    }
}

impl<V: View> View for CursorArea<V> {
    type Element = CursorAreaElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        CursorAreaElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            child_bounds: Rect::ZERO,
            resolver: self.resolver.clone(),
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
        element.resolver = self.resolver.clone();

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            // Cursor style does not affect layout or rendering. The
            // ViewContainer refreshes the cursor after non-layout rebuilds
            // when the pointer is stationary, so keep cursor-only changes
            // off the layout invalidation path.
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                crate::component::ElementNode::from_view(&self.child, ctx),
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

/// Element backing [`CursorArea`].
pub struct CursorAreaElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    resolver: CursorResolver,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for CursorAreaElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child fills this element. Lay it out under
        // the same constraints (the owner caches it) and store its LOCAL bounds
        // at origin (0, 0).
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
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

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn flexibility(&self) -> Flexibility {
        self.child.flexibility()
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn cursor_style(&self) -> Option<CursorStyle> {
        self.resolver.static_cursor()
    }

    fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
        self.resolver.resolve(local_pos, bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Lifecycle for CursorAreaElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for CursorAreaElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }

    fn on_gesture(
        &mut self,
        gesture: &crate::gesture::Gesture,
        ctx: &EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        self.child.on_gesture(gesture, ctx, bounds)
    }
}
