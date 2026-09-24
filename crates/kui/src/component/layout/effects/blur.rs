//! Static Gaussian [`Blur`] wrapper and its element.

use super::reconcile_child;
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;

/// A static Gaussian blur wrapper.
///
/// Renders the content into the framework's blur effect; the renderer
/// converts this to an offscreen pass + separable Gaussian. Sub-pixel
/// radii (`< 0.5`) skip the wrap entirely.
#[derive(Debug, Clone)]
pub struct Blur<Content> {
    content: Content,
    radius: f32,
}

impl<Content: View> Blur<Content> {
    /// Create a blur wrapper.
    #[inline]
    pub fn new(content: Content, radius: f32) -> Self {
        Self { content, radius }
    }
}

impl<Content: View> View for Blur<Content> {
    type Element = BlurElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        BlurElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            radius: self.radius,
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
        let radius_changed = (element.radius - self.radius).abs() > f32::EPSILON;
        element.radius = self.radius;
        element.dirty.clear_rebuild();
        let own = if radius_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(reconcile_child(
            &self.content,
            &mut element.child,
            element.child_bounds[0],
            &mut element.retained,
            ctx,
        ))
    }
}

/// Element backing [`Blur`].
pub struct BlurElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) radius: f32,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for BlurElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child takes the full proposed box, and our
        // size is the child's size. Record the child at our local origin.
        let size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, size);
        size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        ctx.with_blur(self.radius, |ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render(ctx, size);
        });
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

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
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

impl Lifecycle for BlurElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for BlurElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
