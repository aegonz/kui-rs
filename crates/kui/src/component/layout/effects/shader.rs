//! User-shader effect wrapper ([`ShaderEffect`]) and its element.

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

/// A user-shader effect wrapper.
///
/// Wraps `content` in a [`GroupEffect::Shader`] group. The renderer
/// renders the wrapped subtree into a scratch texture and runs the
/// registered fragment shader to composite it back into the parent
/// pass — Flutter's `ShaderMask` / SwiftUI `colorEffect` analog.
///
/// `shader_id` must have been registered with
/// [`ShaderFlavor::Effect`](crate::render::ShaderFlavor::Effect). Pass
/// new `uniforms` values across rebuilds to drive per-frame parameter
/// updates; the rebuild diff detects the change, and the renderer stages
/// the new values with the frame's other uniforms and writes them before
/// the frame's passes run. A warm frame makes no new bind group for them.
pub struct ShaderEffect<Content> {
    content: Content,
    shader_id: crate::render::ShaderId,
    uniforms: crate::render::ShaderUniforms,
}

impl<Content: View> ShaderEffect<Content> {
    /// Create a shader-effect wrapper.
    #[inline]
    pub fn new(
        content: Content,
        shader_id: crate::render::ShaderId,
        uniforms: crate::render::ShaderUniforms,
    ) -> Self {
        Self {
            content,
            shader_id,
            uniforms,
        }
    }
}

impl<Content: View> View for ShaderEffect<Content> {
    type Element = ShaderEffectElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ShaderEffectElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: vec![Rect::ZERO],
            shader_id: self.shader_id,
            uniforms: self.uniforms.clone(),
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
        let changed = element.shader_id != self.shader_id || element.uniforms != self.uniforms;
        element.shader_id = self.shader_id;
        element.uniforms = self.uniforms.clone();
        element.dirty.clear_rebuild();
        let own = if changed {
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

/// Element backing [`ShaderEffect`].
pub struct ShaderEffectElement {
    pub(super) id: ElementId,
    pub(super) child: ElementNode,
    pub(super) child_bounds: Vec<Rect>,
    pub(super) shader_id: crate::render::ShaderId,
    pub(super) uniforms: crate::render::ShaderUniforms,
    pub(super) retained: RetainedRemovals,
    pub(super) dirty: DirtyFlags,
}

impl Element for ShaderEffectElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: lay the child out under the same constraints and
        // adopt its size. The child fills this element at the local origin.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds[0] = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut crate::render::RenderContext, size: Size) {
        ctx.with_shader_effect(self.shader_id, self.uniforms.clone(), |ctx| {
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

impl Lifecycle for ShaderEffectElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ShaderEffectElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
