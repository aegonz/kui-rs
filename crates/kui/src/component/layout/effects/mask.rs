//! [`Mask`] wrapper that masks `content` by the alpha of `mask`.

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

/// A wrapper that masks `content` by the alpha channel of `mask`.
///
/// Mirrors SwiftUI `.mask(_:)` and CSS `mask:`. Hit-testing is
/// unaffected — the mask is a visual filter only.
///
/// v1 renderer note: the GPU multiply-by-alpha shader lands as a
/// follow-up renderer phase. Until then, the modifier emits the
/// `GroupEffect::Mask` primitive (so callers' code is forward-compatible)
/// and the renderer falls back to rendering the content unmasked
/// (with a debug-level trace).
#[derive(Debug, Clone)]
pub struct Mask<Content, MaskView> {
    content: Content,
    mask: MaskView,
}

impl<Content: View, MaskView: View> Mask<Content, MaskView> {
    /// Wrap `content` with `mask` as its alpha mask.
    #[inline]
    pub const fn new(content: Content, mask: MaskView) -> Self {
        Self { content, mask }
    }
}

impl<Content: View, MaskView: View> View for Mask<Content, MaskView> {
    type Element = MaskElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        MaskElement {
            id: ElementId::new(),
            content: self.content.build_any(ctx),
            mask: self.mask.build_any(ctx),
            child_bounds: vec![Rect::ZERO, Rect::ZERO],
            content_retained: RetainedRemovals::default(),
            mask_retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): both child slots' outcomes
    /// merge through.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        element.dirty.clear_rebuild();
        let content_outcome = reconcile_child(
            &self.content,
            &mut element.content,
            element.child_bounds[0],
            &mut element.content_retained,
            ctx,
        );
        let mask_outcome = reconcile_child(
            &self.mask,
            &mut element.mask,
            element.child_bounds[1],
            &mut element.mask_retained,
            ctx,
        );
        content_outcome.merge(mask_outcome)
    }
}

/// Element backing [`Mask`].
pub struct MaskElement {
    pub(super) id: ElementId,
    pub(super) content: ElementNode,
    pub(super) mask: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) content_retained: RetainedRemovals,
    pub(super) mask_retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for MaskElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Content drives the parent-facing size; the mask is then laid out to
        // cover the full content rectangle (tight to the resolved size) without
        // affecting our own size. Record both children at our local origin.
        let size = ctx.layout_child(&mut self.content, constraints, true);
        let _ = ctx.layout_child(&mut self.mask, BoxConstraints::tight(size), false);
        let local = Rect::new(Point::ZERO, size);
        self.child_bounds[0] = local;
        self.child_bounds[1] = local;
        size
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: Size) {
        ctx.with_mask(
            |ctx| {
                self.mask_retained.render_untranslated(ctx, size);
                self.mask.render(ctx, size);
            },
            |ctx| {
                self.content_retained.render_untranslated(ctx, size);
                self.content.render(ctx, size);
            },
        );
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
        // Only content participates in hit-testing / event walking.
        std::slice::from_ref(&self.content)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.content)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds[..1]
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

impl Lifecycle for MaskElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.content_retained.unmount_all();
        self.mask_retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.content_retained.prune_completed(ctx) | self.mask_retained.prune_completed(ctx)
    }
}

impl EventHandler for MaskElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Mask is visual only; only content participates in hit testing.
        self.content.on_event(event, ctx, bounds)
    }
}
