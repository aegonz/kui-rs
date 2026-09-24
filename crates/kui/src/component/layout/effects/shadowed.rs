//! Universal [`Shadowed`] wrapper applying a [`Shadow`] to any subtree.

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

/// A universal shadow wrapper that applies a [`Shadow`](crate::style::Shadow)
/// to any subtree.
///
/// V1 ships a specialized fast path: when the wrapped subtree renders to a
/// single `Rect`, `Circle`, or `Text` primitive, the shadow is emitted via
/// the corresponding existing renderer path. For other subtrees the shadow
/// is suppressed (with a debug-level trace) until the FBO-backed v2
/// fallback lands. The same fast-path covers `.shadow` on icons, badges,
/// and labels — the 90% of real call sites.
#[derive(Debug, Clone)]
pub struct Shadowed<Content> {
    content: Content,
    shadow: crate::style::Shadow,
}

impl<Content: View> Shadowed<Content> {
    /// Wrap `content` with a [`Shadow`](crate::style::Shadow).
    #[inline]
    pub const fn new(content: Content, shadow: crate::style::Shadow) -> Self {
        Self { content, shadow }
    }
}

impl<Content: View> View for Shadowed<Content> {
    type Element = ShadowedElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ShadowedElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            shadow: self.shadow,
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
        let shadow_changed = element.shadow != self.shadow;
        if shadow_changed {
            element.shadow = self.shadow;
        }
        element.dirty.clear_rebuild();
        let own = if shadow_changed {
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

/// Element backing [`Shadowed`].
pub struct ShadowedElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) shadow: crate::style::Shadow,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for ShadowedElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: lay the child out under the same constraints and
        // adopt its size. The child fills this element at the local origin.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: Size) {
        let buffer = ctx.record_to_buffer(|ctx| {
            self.retained.render_untranslated(ctx, size);
            self.child.render(ctx, size);
        });

        if self.shadow.is_none() {
            for prim in buffer {
                ctx.add(prim);
            }
            return;
        }

        Self::emit_with_shadow(ctx, buffer, self.shadow);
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

impl ShadowedElement {
    fn emit_with_shadow(
        ctx: &mut crate::render::RenderContext,
        buffer: Vec<crate::render::Primitive>,
        shadow: crate::style::Shadow,
    ) {
        use crate::render::Primitive;

        // Peer through single-child no-effect groups so a clipped text /
        // rect / circle still routes through the specialized path. The
        // shadow always emits *before* the group so the shadow itself is
        // not clipped — only the underlying shape is.
        if buffer.len() == 1
            && let Primitive::Group(group) = &buffer[0]
            && group.effect.is_none()
            && group.primitives.len() == 1
        {
            let inner_kind = ShadowedElement::inner_kind(&group.primitives[0]);
            if let Some(prim) = inner_kind {
                Self::emit_shadow_for(ctx, prim, shadow);
                ctx.add(
                    buffer.into_iter().next().unwrap_or_else(|| {
                        unreachable!("single-element buffer just inspected above")
                    }),
                );
                return;
            }
        }

        match buffer.as_slice() {
            [
                Primitive::Rect(_)
                | Primitive::Circle(_)
                | Primitive::Text(_)
                | Primitive::Image(_)
                | Primitive::StaticGraphic(_),
            ] => {
                let kind = ShadowedElement::inner_kind(&buffer[0]).expect("matched above");
                Self::emit_shadow_for(ctx, kind, shadow);
                for prim in buffer {
                    ctx.add(prim);
                }
            }
            _ => {
                buffer.is_empty();
                for prim in buffer {
                    ctx.add(prim);
                }
            }
        }
    }

    fn inner_kind(prim: &crate::render::Primitive) -> Option<InnerKind<'_>> {
        use crate::render::Primitive;
        match prim {
            Primitive::Rect(r) => Some(InnerKind::Rect(r)),
            Primitive::Circle(c) => Some(InnerKind::Circle(c)),
            Primitive::Text(t) => Some(InnerKind::Text(t)),
            // C1 Phase 5(Image/StaticGraphic): `bounds` are local — pass
            // world bounds so the synthesized Shadow primitive
            // (constructed below with identity transform) lands at the
            // right screen position. Same shape as the Rect arm.
            Primitive::Image(image) => Some(InnerKind::ImageBounds(image.world_bounds())),
            Primitive::StaticGraphic(graphic) => {
                Some(InnerKind::ImageBounds(graphic.world_bounds()))
            }
            _ => None,
        }
    }

    fn emit_shadow_for(
        ctx: &mut crate::render::RenderContext,
        prim: InnerKind<'_>,
        shadow: crate::style::Shadow,
    ) {
        use crate::layout::CornerRadii;
        use crate::render::{Primitive, ShadowPrimitive};

        match prim {
            InnerKind::Rect(rect) => {
                // Propagate the rect's transform so the shadow's local→world
                // mapping matches the source rect (C1 Phase 5). Without this
                // the shadow would render at local origin when the rect is
                // transformed — the same bug class as cd8230fa.
                let shadow_prim = ShadowPrimitive::new(rect.bounds, rect.corner_radii, shadow)
                    .transform(rect.transform);
                ctx.add(Primitive::Shadow(shadow_prim));
            }
            InnerKind::Circle(circle) => {
                let radius = circle.radius_x.min(circle.radius_y);
                let shadow_prim =
                    ShadowPrimitive::new(circle.bounds(), CornerRadii::all(radius), shadow);
                ctx.add(Primitive::Shadow(shadow_prim));
            }
            InnerKind::Text(text) => {
                let mut shadow_text = text.clone();
                shadow_text.position = crate::layout::Point::new(
                    text.position.x + shadow.offset_x,
                    text.position.y + shadow.offset_y,
                );
                std::sync::Arc::make_mut(&mut shadow_text.style).color = shadow.color;
                ctx.add(Primitive::Text(shadow_text));
            }
            InnerKind::ImageBounds(bounds) => {
                // Images and static graphics are rect-bounded; shadow
                // their bounding box. The renderer's alpha-aware shadow
                // shader (a future phase) will derive a shadow from the
                // actual alpha mask; v1 approximates with a rect drop
                // shadow which is correct for opaque rectangular images
                // and conservative for non-rectangular artwork.
                let shadow_prim = ShadowPrimitive::new(bounds, CornerRadii::ZERO, shadow);
                ctx.add(Primitive::Shadow(shadow_prim));
            }
        }
    }
}

enum InnerKind<'a> {
    Rect(&'a crate::render::RectPrimitive),
    Circle(&'a crate::render::CirclePrimitive),
    Text(&'a crate::render::TextPrimitive),
    ImageBounds(crate::layout::Rect),
}

impl Lifecycle for ShadowedElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ShadowedElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
