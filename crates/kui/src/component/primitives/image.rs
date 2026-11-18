//! Static bitmap image view.

use std::sync::Arc;

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Accessible, Element, View};
use crate::image::{ImageDocument, ImageFit, ImageSampling};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::render::{ImagePrimitive, Primitive, RenderContext};

/// A view that renders decoded bitmap image documents.
#[derive(Debug, Clone)]
pub struct ImageView {
    document: Arc<ImageDocument>,
    fixed_size: Option<Size>,
    fit: ImageFit,
    sampling: ImageSampling,
    opacity: f32,
    accessibility_label: Option<String>,
}

impl ImageView {
    /// Create a new image view.
    #[inline]
    pub fn new(document: Arc<ImageDocument>) -> Self {
        Self {
            document,
            fixed_size: None,
            fit: ImageFit::Contain,
            sampling: ImageSampling::Linear,
            opacity: 1.0,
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
    pub const fn fit(mut self, fit: ImageFit) -> Self {
        self.fit = fit;
        self
    }

    /// Set texture sampling behavior.
    #[inline]
    pub const fn sampling(mut self, sampling: ImageSampling) -> Self {
        self.sampling = sampling;
        self
    }

    /// Set opacity.
    #[inline]
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Set an accessibility label for this image instance.
    #[inline]
    pub fn accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

impl View for ImageView {
    type Element = ImageElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        ImageElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: Arc::clone(&self.document),
            fixed_size: self.fixed_size,
            fit: self.fit,
            sampling: self.sampling,
            opacity: self.opacity,
            accessibility_label: self.accessibility_label.clone(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = !Arc::ptr_eq(&element.document, &self.document)
            || element.fixed_size != self.fixed_size
            || element.fit != self.fit
            || element.sampling != self.sampling
            || element.opacity != self.opacity
            || element.accessibility_label != self.accessibility_label;

        element.document = Arc::clone(&self.document);
        element.fixed_size = self.fixed_size;
        element.fit = self.fit;
        element.sampling = self.sampling;
        element.opacity = self.opacity;
        element.accessibility_label = self.accessibility_label.clone();
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing [`ImageView`].
#[derive(Debug)]
pub struct ImageElement {
    id: ElementId,
    dirty: DirtyFlags,
    document: Arc<ImageDocument>,
    fixed_size: Option<Size>,
    fit: ImageFit,
    sampling: ImageSampling,
    opacity: f32,
    accessibility_label: Option<String>,
}

impl Element for ImageElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Intrinsic sizing: the image's natural size (or a pinned size),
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
        if size.width <= 0.0 || size.height <= 0.0 || self.opacity <= 0.0 {
            return;
        }

        let placement = image_placement(self.document.size(), size, self.fit);
        if placement.bounds.width() <= 0.0 || placement.bounds.height() <= 0.0 {
            return;
        }

        // C1 Phase 5(Image): carry the current context transform on the
        // emitted primitive so the tessellator and damage tracker resolve
        // to world coords via `world_bounds()`. Identity transform is a
        // no-op so existing scenes behave identically.
        let transform = ctx.current_transform();
        let mut primitive = ImagePrimitive::new(Arc::clone(&self.document), placement.bounds)
            .transform(transform)
            .opacity(self.opacity)
            .sampling(self.sampling);
        if let Some(source) = placement.source_rect {
            primitive = primitive.source_rect(source);
        }

        let should_clip = matches!(self.fit, ImageFit::Cover | ImageFit::None);
        if should_clip {
            ctx.with_clip(Rect::from_xywh(0.0, 0.0, size.width, size.height), |ctx| {
                ctx.add(Primitive::Image(primitive));
            });
        } else {
            ctx.add(Primitive::Image(primitive));
        }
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

impl Accessible for ImageElement {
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

#[derive(Debug, Clone, Copy, PartialEq)]
struct ImagePlacement {
    bounds: Rect,
    source_rect: Option<Rect>,
}

fn image_placement(document_size: Size, target_size: Size, fit: ImageFit) -> ImagePlacement {
    match fit {
        ImageFit::Contain => {
            let scale = (target_size.width / document_size.width)
                .min(target_size.height / document_size.height);
            let size = Size::new(document_size.width * scale, document_size.height * scale);
            ImagePlacement {
                bounds: centered_rect(size, target_size),
                source_rect: None,
            }
        }
        ImageFit::Cover => {
            let scale = (target_size.width / document_size.width)
                .max(target_size.height / document_size.height);
            let visible = Size::new(target_size.width / scale, target_size.height / scale);
            let source = Rect::from_xywh(
                (document_size.width - visible.width) * 0.5,
                (document_size.height - visible.height) * 0.5,
                visible.width,
                visible.height,
            );
            ImagePlacement {
                bounds: Rect::from_xywh(0.0, 0.0, target_size.width, target_size.height),
                source_rect: Some(source),
            }
        }
        ImageFit::Fill => ImagePlacement {
            bounds: Rect::from_xywh(0.0, 0.0, target_size.width, target_size.height),
            source_rect: None,
        },
        ImageFit::None => ImagePlacement {
            bounds: Rect::new(Point::ZERO, document_size),
            source_rect: None,
        },
    }
}

fn centered_rect(size: Size, container: Size) -> Rect {
    Rect::from_xywh(
        (container.width - size.width) * 0.5,
        (container.height - size.height) * 0.5,
        size.width,
        size.height,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{Element, LayoutCtx, View};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;

    fn image_document() -> Arc<ImageDocument> {
        Arc::new(ImageDocument::from_bytes(16, 16, 1.0, vec![255; 16 * 16 * 4]).unwrap())
    }

    #[test]
    fn image_view_emits_texture_primitive_with_sampler() {
        let view = ImageView::new(image_document())
            .size(20.0, 20.0)
            .sampling(ImageSampling::Nearest)
            .opacity(0.5);
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);
        let size = element.layout(
            BoxConstraints::tight(Size::new(20.0, 20.0)),
            &mut layout_ctx,
        );
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, size);

        let [Primitive::Image(image)] = render_ctx.primitives() else {
            panic!("expected image primitive");
        };
        assert_eq!(image.sampling, ImageSampling::Nearest);
        assert_eq!(image.opacity, 0.5);
    }

    #[test]
    fn cover_fit_selects_center_source_crop() {
        let placement = image_placement(
            Size::new(20.0, 10.0),
            Size::new(10.0, 10.0),
            ImageFit::Cover,
        );

        assert_eq!(placement.bounds, Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        assert_eq!(
            placement.source_rect,
            Some(Rect::from_xywh(5.0, 0.0, 10.0, 10.0))
        );
    }

    #[test]
    fn image_view_accessibility_uses_image_role() {
        let view = ImageView::new(image_document()).accessibility_label("Logo");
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
    fn image_view_rebuild_updates_fit_sampling_opacity_and_dirty_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = ImageView::new(image_document()).build(&mut build_ctx);
        let replacement = ImageView::new(image_document())
            .fixed_size(Size::new(10.0, 10.0))
            .fit(ImageFit::Cover)
            .sampling(ImageSampling::Nearest)
            .opacity(2.0)
            .accessibility_label("Replacement");

        let _ = element.element_id();
        assert!(element.dirty_flags().rebuild_needed());
        assert!(replacement.rebuild(&mut element, &mut build_ctx));
        assert!(!element.dirty_flags().rebuild_needed());
        assert!(element.dirty_flags_mut().is_some());

        let size = element.layout(BoxConstraints::unbounded(), &mut layout_ctx);
        assert_eq!(size, Size::new(10.0, 10.0));

        let mut render_ctx = RenderContext::new();
        element.render(&mut render_ctx, size);

        let [Primitive::Group(group)] = render_ctx.primitives() else {
            panic!("cover fit should clip image output");
        };
        assert!(group.clip.is_some());
        let [Primitive::Image(image)] = group.primitives.as_slice() else {
            panic!("expected clipped image primitive");
        };
        assert_eq!(image.sampling, ImageSampling::Nearest);
        assert_eq!(image.opacity, 1.0);
        assert!(image.source_rect.is_some());
    }

    #[test]
    fn image_view_uses_document_accessibility_label_and_intrinsic_size() {
        let document = Arc::new(
            ImageDocument::from_bytes(16, 8, 1.0, vec![255; 16 * 8 * 4])
                .unwrap()
                .with_accessibility_label("Document label"),
        );
        let view = ImageView::new(document);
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
    fn image_view_skips_empty_or_transparent_targets() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let element = ImageView::new(image_document())
            .opacity(0.0)
            .build(&mut build_ctx);
        let mut render_ctx = RenderContext::new();

        element.render(&mut render_ctx, Size::new(16.0, 16.0));
        element.render(&mut render_ctx, Size::ZERO);

        assert!(render_ctx.primitives().is_empty());
    }

    #[test]
    fn image_placement_supports_fill_and_none() {
        let document = Size::new(16.0, 8.0);
        let target = Size::new(24.0, 24.0);

        let fill = image_placement(document, target, ImageFit::Fill);
        assert_eq!(fill.bounds, Rect::from_xywh(0.0, 0.0, 24.0, 24.0));
        assert_eq!(fill.source_rect, None);

        let none = image_placement(document, target, ImageFit::None);
        assert_eq!(none.bounds, Rect::new(Point::ZERO, document));
        assert_eq!(none.source_rect, None);
    }
}
