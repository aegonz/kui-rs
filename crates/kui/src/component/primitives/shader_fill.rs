//! Leaf view that paints a registered paint-flavor user shader.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, View};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::render::{Primitive, RenderContext, ShaderId, ShaderUniforms};

/// A leaf view that fills its layout bounds with a registered
/// paint-flavor user shader.
///
/// `shader_id` must have been registered with
/// [`ShaderFlavor::Paint`](crate::render::ShaderFlavor::Paint). Pass new
/// `uniforms` across rebuilds for per-frame parameter updates; the
/// rebuild diff detects the change and the renderer rebuilds the bind
/// groups for the next frame.
///
/// By default this view fills the available proposal. Use `.fixed_size`
/// to clamp to a specific size — combine with `.frame(width, height)`
/// upstream for the SwiftUI-style sizing chain.
///
/// Mirrors Flutter's `CustomPaint` with a `FragmentShader` painter.
#[derive(Debug, Clone)]
pub struct ShaderFillView {
    shader_id: ShaderId,
    uniforms: ShaderUniforms,
    fixed_size: Option<Size>,
}

impl ShaderFillView {
    /// Create a shader-fill view.
    #[inline]
    pub fn new(shader_id: ShaderId, uniforms: ShaderUniforms) -> Self {
        Self {
            shader_id,
            uniforms,
            fixed_size: None,
        }
    }

    /// Pin this view's natural size. Without it, the view fills the
    /// parent's proposal — useful as a background painter wrapped in
    /// `.frame(...)`, but a pinned size keeps the paint local.
    #[inline]
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.fixed_size = Some(Size::new(width, height));
        self
    }
}

impl View for ShaderFillView {
    type Element = ShaderFillElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ShaderFillElement {
            id: ElementId::new(),
            shader_id: self.shader_id,
            uniforms: self.uniforms.clone(),
            fixed_size: self.fixed_size,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = element.shader_id != self.shader_id
            || element.uniforms != self.uniforms
            || element.fixed_size != self.fixed_size;
        element.shader_id = self.shader_id;
        element.uniforms = self.uniforms.clone();
        element.fixed_size = self.fixed_size;
        element.dirty.clear_rebuild();
        changed
    }
}

/// Element backing [`ShaderFillView`].
pub struct ShaderFillElement {
    id: ElementId,
    shader_id: ShaderId,
    uniforms: ShaderUniforms,
    fixed_size: Option<Size>,
    dirty: DirtyFlags,
}

impl Element for ShaderFillElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let desired = if let Some(size) = self.fixed_size {
            size
        } else {
            // Fill available space (zero on unbounded axes), matching the old
            // `proposal.to_finite(0.0, 0.0)`.
            Size::new(
                if constraints.has_bounded_width() {
                    constraints.max.width
                } else {
                    0.0
                },
                if constraints.has_bounded_height() {
                    constraints.max.height
                } else {
                    0.0
                },
            )
        };
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        // C1 Phase 5(Shader): carry the current context transform on the
        // emitted primitive; the tessellator and damage tracker resolve to
        // world coords via `world_bounds()`.
        let bounds = Rect::new(Point::ZERO, size);
        let transform = ctx.current_transform();
        ctx.add(Primitive::Shader(
            crate::render::ShaderPrimitive::new(bounds, self.shader_id, self.uniforms.clone())
                .transform(transform),
        ));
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
