//! SVG view for parsed static vector documents.

use std::sync::Arc;

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{Element, View};
use crate::graphic::{GraphicFit, GraphicQuality};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Rect, Size, Transform2D};
use crate::render::{Primitive, RenderContext, VectorSupersamplingPolicy};
use crate::style::{Color, Stroke};
use crate::svg::SvgDocument;

/// A view that renders a parsed static SVG document.
#[derive(Debug, Clone)]
pub struct SvgView {
    document: Arc<SvgDocument>,
    tint: Option<Color>,
    fixed_size: Option<Size>,
}

impl SvgView {
    /// Create a new SVG view from a parsed document.
    #[inline]
    pub fn new(document: Arc<SvgDocument>) -> Self {
        Self {
            document,
            tint: None,
            fixed_size: None,
        }
    }

    /// Override all non-transparent fills and strokes with a tint color.
    #[inline]
    pub fn tint(mut self, color: Color) -> Self {
        self.tint = Some(color);
        self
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
}

impl View for SvgView {
    type Element = SvgElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        SvgElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: Arc::clone(&self.document),
            tint: self.tint,
            fixed_size: self.fixed_size,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        let changed = !Arc::ptr_eq(&element.document, &self.document)
            || element.tint != self.tint
            || element.fixed_size != self.fixed_size;

        element.document = Arc::clone(&self.document);
        element.tint = self.tint;
        element.fixed_size = self.fixed_size;
        element.dirty.clear_rebuild();

        changed
    }
}

/// Element backing for [`SvgView`].
#[derive(Debug)]
pub struct SvgElement {
    id: ElementId,
    dirty: DirtyFlags,
    document: Arc<SvgDocument>,
    tint: Option<Color>,
    fixed_size: Option<Size>,
}

impl Element for SvgElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Intrinsic sizing: the document's natural size (or a pinned size),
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

        let scale = (size.width / document_size.width).min(size.height / document_size.height);
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }

        // Tinted SvgView output silhouettes to a single color, so route it
        // through the rasterize-to-texture cache when the document has a
        // preserved SVG source. The cached texture is shared across tints
        // (only the composite uniform varies), and resvg's analytic AA
        // produces crisp output at the sizes where live Lyon tessellation
        // struggles.
        if let Some(tint) = self.tint
            && let Some(graphic) = self.document.as_graphic()
        {
            let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
            ctx.draw_static_graphic_with_tint(
                graphic,
                bounds,
                GraphicFit::Contain,
                GraphicQuality::Symbolic,
                Some(tint),
            );
            return;
        }

        let x = (size.width - document_size.width * scale) * 0.5;
        let y = (size.height - document_size.height * scale) * 0.5;
        let transform = Transform2D::translate(x, y).then(&Transform2D::scale_uniform(scale));

        let draw = |ctx: &mut RenderContext| {
            ctx.with_transform(transform, |ctx| {
                for primitive in self.document.primitives() {
                    if let Some(tint) = self.tint {
                        let tinted = tint_primitive(primitive, tint);
                        ctx.draw_primitive(&tinted);
                    } else {
                        ctx.draw_primitive(primitive);
                    }
                }
            });
        };

        let edge = size.width.max(size.height);
        if edge.is_finite() && edge <= VectorSupersamplingPolicy::SMALL_SYMBOLS.max_physical_edge {
            ctx.with_vector_supersampling(VectorSupersamplingPolicy::SMALL_SYMBOLS, draw);
        } else {
            draw(ctx);
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

fn tint_primitive(primitive: &Primitive, tint: Color) -> Primitive {
    match primitive {
        Primitive::Rect(rect) => {
            let mut rect = rect.clone();
            rect.fill = rect.fill.as_ref().map(|paint| tint_paint(paint, tint));
            rect.stroke = rect.stroke.map(|stroke| tint_stroke(stroke, tint));
            Primitive::Rect(rect)
        }
        Primitive::Circle(circle) => {
            let mut circle = circle.clone();
            circle.fill = circle.fill.map(|color| tint_color(color, tint));
            circle.stroke = circle.stroke.map(|stroke| tint_stroke(stroke, tint));
            Primitive::Circle(circle)
        }
        Primitive::Line(line) => {
            let mut line = line.clone();
            line.stroke = tint_stroke(line.stroke, tint);
            Primitive::Line(line)
        }
        Primitive::Text(text) => Primitive::Text(text.clone()),
        Primitive::Path(path) => {
            let mut path = path.clone();
            path.fill = path.fill.map(|color| tint_color(color, tint));
            path.stroke = path.stroke.map(|stroke| tint_stroke(stroke, tint));
            Primitive::Path(path)
        }
        Primitive::Group(group) => {
            let mut group = group.clone();
            group.primitives = group
                .primitives
                .iter()
                .map(|primitive| tint_primitive(primitive, tint))
                .collect();
            Primitive::Group(group)
        }
        Primitive::Shadow(shadow) => {
            let mut shadow = shadow.clone();
            shadow.shadow.color = tint_color(shadow.shadow.color, tint);
            Primitive::Shadow(shadow)
        }
        Primitive::Image(image) => Primitive::Image(image.clone()),
        Primitive::StaticGraphic(graphic) => Primitive::StaticGraphic(graphic.clone()),
        Primitive::BackdropBlur(b) => Primitive::BackdropBlur(b.clone()),
        Primitive::Shader(s) => Primitive::Shader(s.clone()),
    }
}

fn tint_stroke(stroke: Stroke, tint: Color) -> Stroke {
    Stroke {
        color: tint_color(stroke.color, tint),
        ..stroke
    }
}

fn tint_color(color: Color, tint: Color) -> Color {
    if color.is_transparent() {
        return color;
    }

    let alpha = ((u16::from(color.a) * u16::from(tint.a)) / 255) as u8;
    tint.with_alpha(alpha)
}

fn tint_paint(paint: &crate::style::Paint, tint: Color) -> crate::style::Paint {
    use crate::style::{GradientStop, Paint};
    match paint {
        Paint::Solid(color) => Paint::Solid(tint_color(*color, tint)),
        Paint::LinearGradient {
            angle_radians,
            stops,
        } => Paint::LinearGradient {
            angle_radians: *angle_radians,
            stops: stops
                .iter()
                .map(|s| GradientStop::new(s.offset, tint_color(s.color, tint)))
                .collect(),
        },
        Paint::RadialGradient {
            center,
            size,
            stops,
        } => Paint::RadialGradient {
            center: *center,
            size: *size,
            stops: stops
                .iter()
                .map(|s| GradientStop::new(s.offset, tint_color(s.color, tint)))
                .collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::{GroupEffect, Primitive};

    fn view_from_svg(svg: &str) -> SvgView {
        SvgView::new(Arc::new(SvgDocument::from_str(svg).unwrap()))
    }

    #[test]
    fn render_scales_with_contain_fit() {
        let view = view_from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000"/>
            </svg>"##,
        );
        let element = SvgElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: view.document,
            tint: None,
            fixed_size: None,
        };
        let mut ctx = RenderContext::new();

        element.render(&mut ctx, Size::new(48.0, 24.0));

        let [Primitive::Path(path)] = ctx.primitives() else {
            panic!("expected one rendered path");
        };
        // C1 Phase 5(Path): commands stored in LOCAL space; the
        // contain-fit translate(12, 0) lives on the per-primitive
        // transform. Verify world-space position via `world_bounds()`.
        let world = path.world_bounds().expect("path has bounds");
        assert!(
            (world.left() - 12.0).abs() < f32::EPSILON && world.top().abs() < f32::EPSILON,
            "contain-fit translate should land at world (12, 0); got {world:?}",
        );
    }

    #[test]
    fn tinted_svg_view_routes_through_raster_cache() {
        let view = view_from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000" fill-opacity="0.5"/>
            </svg>"##,
        )
        .tint(Color::RED);
        let element = SvgElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: view.document,
            tint: view.tint,
            fixed_size: None,
        };
        let mut ctx = RenderContext::new();

        element.render(&mut ctx, Size::new(24.0, 24.0));

        let [Primitive::StaticGraphic(graphic)] = ctx.primitives() else {
            panic!("expected static graphic primitive from raster cache route");
        };
        assert_eq!(graphic.tint, Some(Color::RED));
    }

    #[test]
    fn small_svg_view_renders_inside_vector_supersampling_group() {
        let view = view_from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000"/>
            </svg>"##,
        );
        let element = SvgElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: view.document,
            tint: None,
            fixed_size: None,
        };
        let mut ctx = RenderContext::new();

        element.render(&mut ctx, Size::new(24.0, 24.0));

        let [Primitive::Group(group)] = ctx.primitives() else {
            panic!("expected vector supersampling group");
        };
        assert_eq!(
            group.effect,
            Some(GroupEffect::VectorSupersample(
                VectorSupersamplingPolicy::SMALL_SYMBOLS,
            ))
        );
    }

    #[test]
    fn large_svg_view_skips_vector_supersampling_group() {
        let view = view_from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000"/>
            </svg>"##,
        );
        let element = SvgElement {
            id: ElementId::new(),
            dirty: DirtyFlags::needs_rebuild(),
            document: view.document,
            tint: None,
            fixed_size: None,
        };
        let mut ctx = RenderContext::new();

        element.render(&mut ctx, Size::new(96.0, 96.0));

        let [Primitive::Path(_)] = ctx.primitives() else {
            panic!("expected unwrapped path for large icon");
        };
    }
}
