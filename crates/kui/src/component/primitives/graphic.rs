//! Static vector graphic view.

use std::sync::Arc;

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Accessible, Element, View};
use crate::graphic::{GraphicDocument, GraphicFit, GraphicQuality};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size};
use crate::render::RenderContext;
use crate::style::Color;

/// A view that renders static vector artwork such as logos or illustrations.
#[derive(Debug, Clone)]
pub struct GraphicView {
    document: Arc<GraphicDocument>,
    fixed_size: Option<Size>,
    fit: GraphicFit,
    quality: GraphicQuality,
    tint: Option<Color>,
    accessibility_label: Option<String>,
}

impl GraphicView {
    /// Create a new graphic view.
    #[inline]
    pub fn new(document: Arc<GraphicDocument>) -> Self {
        Self {
            document,
            fixed_size: None,
            fit: GraphicFit::Contain,
            quality: GraphicQuality::Automatic,
            tint: None,
            accessibility_label: None,
        }
    }

    /// Set an explicit layout size.
    #[inline]
    pub fn size(mut self, width: f32, height: f32) -> Self {
        self.fixed_size = Some(Size::new(width, height));
        self
    }

    /// Set an explicit layout size.
    #[inline]
    pub fn fixed_size(mut self, size: Size) -> Self {
        self.fixed_size = Some(size);
        self
    }

    /// Set fit behavior.
    #[inline]
    pub const fn fit(mut self, fit: GraphicFit) -> Self {
        self.fit = fit;
        self
    }

    /// Set quality behavior.
    #[inline]
    pub const fn quality(mut self, quality: GraphicQuality) -> Self {
        self.quality = quality;
        self
    }

    /// Tint the artwork at composite time. The rasterized texture is shared
    /// across tints; only the composite uniform varies. Tinting silhouettes
    /// the artwork in `color`, with `color.a` controlling the blend amount.
    #[inline]
    pub const fn tint(mut self, color: Color) -> Self {
        self.tint = Some(color);
        self
    }

    /// Set an accessibility label for this graphic instance.
    #[inline]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl View for GraphicView {
    type Element = GraphicElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        GraphicElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: Arc::clone(&self.document),
            fixed_size: self.fixed_size,
            fit: self.fit,
            quality: self.quality,
            tint: self.tint,
            accessibility_label: self.accessibility_label.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = !Arc::ptr_eq(&element.document, &self.document)
            || element.fixed_size != self.fixed_size
            || element.fit != self.fit
            || element.quality != self.quality
            || element.tint != self.tint
            || element.accessibility_label != self.accessibility_label;

        element.document = Arc::clone(&self.document);
        element.fixed_size = self.fixed_size;
        element.fit = self.fit;
        element.quality = self.quality;
        element.tint = self.tint;
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing [`GraphicView`].
#[derive(Debug)]
pub struct GraphicElement {
    id: ElementId,
    dirty: DirtyFlags,
    document: Arc<GraphicDocument>,
    fixed_size: Option<Size>,
    fit: GraphicFit,
    quality: GraphicQuality,
    tint: Option<Color>,
    accessibility_label: Option<String>,
}

impl Element for GraphicElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Intrinsic sizing: the artwork's natural size (or a pinned size),
        // clamped into the incoming constraints.
        let intrinsic = self.fixed_size.unwrap_or_else(|| self.document.size());
        constraints.constrain(intrinsic)
    }

    fn max_intrinsic_width(&self, _height: f32) -> f32 {
        self.fixed_size
            .map_or_else(|| self.document.size().width, |size| size.width)
    }

    fn max_intrinsic_height(&self, _width: f32) -> f32 {
        self.fixed_size
            .map_or_else(|| self.document.size().height, |size| size.height)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        let document_size = self.document.size();
        if size.width <= 0.0
            || size.height <= 0.0
            || document_size.width <= 0.0
            || document_size.height <= 0.0
        {
            return;
        }

        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        ctx.draw_static_graphic_with_tint(
            Arc::clone(&self.document),
            bounds,
            self.fit,
            self.quality,
            self.tint,
        );
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Accessible for GraphicElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let label = self
            .accessibility_label
            .as_deref()
            .or_else(|| self.document.accessibility_label())?;
        Some(
            AccessibilityNode::new(AccessibilityRole::Image)
                .element_id(self.id)
                .name(label),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{Element, LayoutCtx, View};
    use crate::environment::Environment;
    use crate::graphic::GraphicIntent;
    use crate::layout::LayoutOwner;
    use crate::render::Primitive;

    fn graphic_document() -> Arc<GraphicDocument> {
        Arc::new(
            GraphicDocument::from_svg(
                r##"<svg width="16" height="16" viewBox="0 0 16 16">
                    <circle cx="8" cy="8" r="7.5" fill="#fff"/>
                </svg>"##,
                GraphicIntent::Logo,
            )
            .unwrap(),
        )
    }

    #[test]
    fn graphic_view_emits_static_graphic_primitive_for_artwork() {
        let view = GraphicView::new(graphic_document()).size(16.0, 16.0);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(16.0, 16.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("expected static graphic primitive");
        };
        assert_eq!(graphic.bounds, Rect::from_xywh(0.0, 0.0, 16.0, 16.0));
        assert_eq!(graphic.fit, GraphicFit::Contain);
        assert_eq!(graphic.quality, GraphicQuality::Automatic);
        assert_eq!(graphic.tint, None);
    }

    #[test]
    fn graphic_view_propagates_tint_to_primitive() {
        let tint = Color::rgba(255, 0, 0, 200);
        let view = GraphicView::new(graphic_document())
            .size(16.0, 16.0)
            .tint(tint);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(16.0, 16.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("expected static graphic primitive");
        };
        assert_eq!(graphic.tint, Some(tint));
    }

    #[test]
    fn graphic_view_symbolic_quality_does_not_wrap_as_artwork() {
        let view = GraphicView::new(graphic_document())
            .size(16.0, 16.0)
            .quality(GraphicQuality::Symbolic);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(16.0, 16.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("expected static graphic primitive");
        };
        assert_eq!(graphic.quality, GraphicQuality::Symbolic);
    }

    #[test]
    fn graphic_view_accessibility_uses_image_role() {
        let view = GraphicView::new(graphic_document()).accessibility_label("Provider");
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let element = view.build(&mut build_ctx);

        assert_eq!(
            element.accessibility().unwrap().role,
            AccessibilityRole::Image
        );
    }

    #[test]
    fn graphic_view_rebuild_updates_fit_quality_and_dirty_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = GraphicView::new(graphic_document()).build(&mut build_ctx);
        let replacement = GraphicView::new(graphic_document())
            .fixed_size(Size::new(20.0, 10.0))
            .fit(GraphicFit::Cover)
            .quality(GraphicQuality::Pixelated)
            .accessibility_label("Replacement");

        let _ = element.element_id();
        assert!(element.dirty_flags().rebuild_needed());
        assert!(replacement.rebuild(&mut element, &mut build_ctx));
        assert!(!element.dirty_flags().rebuild_needed());
        assert!(element.dirty_flags_mut().is_some());

        let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
        assert_eq!(size, Size::new(20.0, 10.0));

        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);

        let [Primitive::StaticGraphic(graphic)] = render_ctx.primitives() else {
            panic!("expected static graphic primitive");
        };
        assert_eq!(graphic.fit, GraphicFit::Cover);
        assert_eq!(graphic.quality, GraphicQuality::Pixelated);
    }

    #[test]
    fn graphic_view_uses_document_accessibility_label_and_intrinsic_size() {
        let document = Arc::new(
            GraphicDocument::from_svg(
                r##"<svg width="16" height="8" viewBox="0 0 16 8">
                    <path d="M0 0H16V8H0Z" fill="#fff"/>
                </svg>"##,
                GraphicIntent::Illustration,
            )
            .unwrap()
            .with_accessibility_label("Document label"),
        );
        let view = GraphicView::new(document);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);

        assert_eq!(
            element.layout(BoxConstraints::unbounded(), &mut layout_ctx),
            Size::new(16.0, 8.0)
        );
        assert_eq!(
            element.accessibility().unwrap().name.as_deref(),
            Some("Document label")
        );
    }

    #[test]
    fn graphic_view_skips_empty_targets() {
        let view = GraphicView::new(graphic_document());
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let element = view.build(&mut build_ctx);
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, Size::ZERO);

        assert!(render_ctx.primitives().is_empty());
    }
}
