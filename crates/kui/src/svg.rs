//! Static SVG parsing into KUI vector render primitives.

use std::error::Error;
use std::fmt;
use std::sync::{Arc, OnceLock};

use usvg::tiny_skia_path::{PathSegment, Transform};

use crate::graphic::{GraphicDocument, GraphicIntent};
use crate::layout::{Point, Rect, Size, Transform2D};
use crate::render::{FillRule, PathCommand, PathPrimitive, Primitive};
use crate::style::{Color, LineCap, LineJoin, Stroke};

/// A parsed static SVG document.
#[derive(Debug)]
pub struct SvgDocument {
    size: Size,
    primitives: Vec<Primitive>,
    /// Canonical SVG source kept so callers (notably `SvgView` / `SymbolView`)
    /// can lazily route small tinted output through the rasterize-to-texture
    /// cache instead of live Lyon tessellation.
    source_svg: Option<Arc<str>>,
    graphic_document: OnceLock<Option<Arc<GraphicDocument>>>,
}

impl Clone for SvgDocument {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            primitives: self.primitives.clone(),
            source_svg: self.source_svg.clone(),
            graphic_document: OnceLock::new(),
        }
    }
}

impl SvgDocument {
    /// Parse an SVG string into vector primitives.
    // Keep this inherent constructor as the documented KUI API while also
    // implementing `FromStr` for callers that prefer the trait.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(svg: &str) -> Result<Self, SvgError> {
        Self::parse(svg)
    }

    fn parse(svg: &str) -> Result<Self, SvgError> {
        validate_svg_subset(svg)?;

        let options = usvg::Options::default();
        let tree = usvg::Tree::from_str(svg, &options)
            .map_err(|error| SvgError::Parse(error.to_string()))?;
        reject_tree_features(&tree)?;

        let primitives = collect_group(tree.root(), 1.0)?;
        if primitives.is_empty() {
            return Err(SvgError::EmptyDocument);
        }

        let size = tree.size();
        Ok(Self {
            size: Size::new(size.width(), size.height()),
            primitives,
            source_svg: Some(Arc::from(svg)),
            graphic_document: OnceLock::new(),
        })
    }

    /// Intrinsic SVG size after `usvg` normalization.
    #[inline]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Parsed render primitives.
    #[inline]
    pub fn primitives(&self) -> &[Primitive] {
        &self.primitives
    }

    /// Canonical SVG source, if this document was parsed from a string.
    #[inline]
    pub fn source_svg(&self) -> Option<&str> {
        self.source_svg.as_deref()
    }

    /// Lazily produce an `Arc<GraphicDocument>` derived from the preserved
    /// SVG source. Used by `SvgView` / `SymbolView` to route small tinted
    /// content through the rasterize-to-texture cache for crisper output
    /// than live Lyon tessellation.
    pub fn as_graphic(&self) -> Option<Arc<GraphicDocument>> {
        self.graphic_document
            .get_or_init(|| {
                let source = self.source_svg.as_deref()?;
                GraphicDocument::from_svg(source, GraphicIntent::Illustration)
                    .ok()
                    .map(Arc::new)
            })
            .clone()
    }
}

impl std::str::FromStr for SvgDocument {
    type Err = SvgError;

    fn from_str(svg: &str) -> Result<Self, Self::Err> {
        Self::parse(svg)
    }
}

/// SVG parsing or static-subset validation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvgError {
    /// XML or SVG parsing failed.
    Parse(String),
    /// The SVG uses a feature outside KUI's static icon subset.
    UnsupportedFeature(&'static str),
    /// The SVG uses a paint type outside solid colors.
    UnsupportedPaint(&'static str),
    /// The SVG uses a clip path that cannot be represented as a rectangle.
    UnsupportedClipPath,
    /// The SVG parsed successfully but produced no drawable primitives.
    EmptyDocument,
}

impl fmt::Display for SvgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(f, "failed to parse SVG: {error}"),
            Self::UnsupportedFeature(feature) => {
                write!(f, "unsupported SVG feature: {feature}")
            }
            Self::UnsupportedPaint(paint) => write!(f, "unsupported SVG paint: {paint}"),
            Self::UnsupportedClipPath => f.write_str("unsupported SVG clip path"),
            Self::EmptyDocument => f.write_str("SVG produced no drawable primitives"),
        }
    }
}

impl Error for SvgError {}

fn validate_svg_subset(svg: &str) -> Result<(), SvgError> {
    let document = usvg::roxmltree::Document::parse(svg)
        .map_err(|error| SvgError::Parse(error.to_string()))?;

    for node in document
        .descendants()
        .filter(usvg::roxmltree::Node::is_element)
    {
        validate_tag(node.tag_name().name())?;

        for attribute in node.attributes() {
            validate_attribute(attribute.name(), attribute.value())?;
        }
    }

    Ok(())
}

fn validate_tag(tag: &str) -> Result<(), SvgError> {
    match tag {
        "linearGradient" => Err(SvgError::UnsupportedFeature("linear gradients")),
        "radialGradient" => Err(SvgError::UnsupportedFeature("radial gradients")),
        "meshGradient" => Err(SvgError::UnsupportedFeature("mesh gradients")),
        "pattern" => Err(SvgError::UnsupportedFeature("patterns")),
        "text" | "tspan" | "textPath" => Err(SvgError::UnsupportedFeature("text")),
        "image" => Err(SvgError::UnsupportedFeature("raster images")),
        "filter" => Err(SvgError::UnsupportedFeature("filters")),
        "mask" => Err(SvgError::UnsupportedFeature("masks")),
        "animate" | "animateColor" | "animateMotion" | "animateTransform" | "set" => {
            Err(SvgError::UnsupportedFeature("animation"))
        }
        "script" => Err(SvgError::UnsupportedFeature("scripting")),
        "foreignObject" => Err(SvgError::UnsupportedFeature("foreign objects")),
        "marker" => Err(SvgError::UnsupportedFeature("markers")),
        _ => Ok(()),
    }
}

fn validate_attribute(name: &str, value: &str) -> Result<(), SvgError> {
    let trimmed = value.trim();
    match name {
        "href" | "xlink:href" if !trimmed.is_empty() && !trimmed.starts_with('#') => {
            Err(SvgError::UnsupportedFeature("external resources"))
        }
        "filter" if trimmed != "none" => Err(SvgError::UnsupportedFeature("filters")),
        "mask" if trimmed != "none" => Err(SvgError::UnsupportedFeature("masks")),
        "marker-start" | "marker-mid" | "marker-end" if trimmed != "none" => {
            Err(SvgError::UnsupportedFeature("markers"))
        }
        "fill" | "stroke" if trimmed.contains("url(") => {
            Err(SvgError::UnsupportedPaint("paint servers"))
        }
        _ => Ok(()),
    }
}

fn reject_tree_features(tree: &usvg::Tree) -> Result<(), SvgError> {
    if !tree.linear_gradients().is_empty() {
        return Err(SvgError::UnsupportedFeature("linear gradients"));
    }
    if !tree.radial_gradients().is_empty() {
        return Err(SvgError::UnsupportedFeature("radial gradients"));
    }
    if !tree.patterns().is_empty() {
        return Err(SvgError::UnsupportedFeature("patterns"));
    }
    if !tree.masks().is_empty() {
        return Err(SvgError::UnsupportedFeature("masks"));
    }
    if !tree.filters().is_empty() {
        return Err(SvgError::UnsupportedFeature("filters"));
    }
    Ok(())
}

fn collect_group(group: &usvg::Group, inherited_opacity: f32) -> Result<Vec<Primitive>, SvgError> {
    if group.mask().is_some() {
        return Err(SvgError::UnsupportedFeature("masks"));
    }
    if !group.filters().is_empty() {
        return Err(SvgError::UnsupportedFeature("filters"));
    }
    if group.blend_mode() != usvg::BlendMode::Normal {
        return Err(SvgError::UnsupportedFeature("blend modes"));
    }

    let opacity = inherited_opacity * group.opacity().get();
    let mut primitives = Vec::new();
    for node in group.children() {
        match node {
            usvg::Node::Group(child) => primitives.extend(collect_group(child, opacity)?),
            usvg::Node::Path(path) => primitives.extend(convert_path(path, opacity)?),
            usvg::Node::Image(_) => return Err(SvgError::UnsupportedFeature("raster images")),
            usvg::Node::Text(_) => return Err(SvgError::UnsupportedFeature("text")),
        }
    }

    if let Some(clip_path) = group.clip_path() {
        if primitives.is_empty() {
            return Ok(Vec::new());
        }
        let clip = clip_path_rect(clip_path)?;
        return Ok(vec![Primitive::clipped_group(primitives, clip)]);
    }

    Ok(primitives)
}

fn convert_path(path: &usvg::Path, inherited_opacity: f32) -> Result<Vec<Primitive>, SvgError> {
    if !path.is_visible() {
        return Ok(Vec::new());
    }

    let commands = path_commands(path.data(), tiny_transform_to_kui(path.abs_transform()));
    let fill = path
        .fill()
        .map(|fill| convert_fill(fill, inherited_opacity))
        .transpose()?;
    let stroke = path
        .stroke()
        .map(|stroke| convert_stroke(stroke, inherited_opacity))
        .transpose()?;

    let Some((fill_color, fill_rule)) = fill else {
        if let Some(stroke) = stroke {
            let path = PathPrimitive::new(commands)
                .fill_rule(FillRule::NonZero)
                .stroke(stroke);
            return Ok(path
                .is_visible()
                .then_some(Primitive::Path(path))
                .into_iter()
                .collect());
        }
        return Ok(Vec::new());
    };

    let mut fill_path = PathPrimitive::new(commands.clone())
        .fill_rule(fill_rule)
        .fill(fill_color);
    if let Some(stroke) = stroke {
        if path.paint_order() == usvg::PaintOrder::StrokeAndFill {
            let stroke_path = PathPrimitive::new(commands).stroke(stroke);
            return Ok([stroke_path, fill_path]
                .into_iter()
                .filter(PathPrimitive::is_visible)
                .map(Primitive::Path)
                .collect());
        }
        fill_path.stroke = Some(stroke);
    }

    Ok(fill_path
        .is_visible()
        .then_some(Primitive::Path(fill_path))
        .into_iter()
        .collect())
}

fn convert_fill(fill: &usvg::Fill, inherited_opacity: f32) -> Result<(Color, FillRule), SvgError> {
    let color = solid_paint(fill.paint(), fill.opacity().get() * inherited_opacity)?;
    let rule = match fill.rule() {
        usvg::FillRule::NonZero => FillRule::NonZero,
        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
    };
    Ok((color, rule))
}

fn convert_stroke(stroke: &usvg::Stroke, inherited_opacity: f32) -> Result<Stroke, SvgError> {
    if stroke.dasharray().is_some() {
        return Err(SvgError::UnsupportedFeature("dashed strokes"));
    }

    let color = solid_paint(stroke.paint(), stroke.opacity().get() * inherited_opacity)?;
    let line_cap = match stroke.linecap() {
        usvg::LineCap::Butt => LineCap::Butt,
        usvg::LineCap::Round => LineCap::Round,
        usvg::LineCap::Square => LineCap::Square,
    };
    let line_join = match stroke.linejoin() {
        usvg::LineJoin::Miter => LineJoin::Miter,
        usvg::LineJoin::MiterClip => LineJoin::MiterClip,
        usvg::LineJoin::Round => LineJoin::Round,
        usvg::LineJoin::Bevel => LineJoin::Bevel,
    };

    Ok(Stroke::new(color, stroke.width().get())
        .with_line_cap(line_cap)
        .with_line_join(line_join)
        .with_miter_limit(stroke.miterlimit().get()))
}

fn solid_paint(paint: &usvg::Paint, opacity: f32) -> Result<Color, SvgError> {
    match paint {
        usvg::Paint::Color(color) => Ok(Color::rgba(
            color.red,
            color.green,
            color.blue,
            alpha_from_opacity(opacity),
        )),
        usvg::Paint::LinearGradient(_) => Err(SvgError::UnsupportedPaint("linear gradients")),
        usvg::Paint::RadialGradient(_) => Err(SvgError::UnsupportedPaint("radial gradients")),
        usvg::Paint::Pattern(_) => Err(SvgError::UnsupportedPaint("patterns")),
    }
}

fn path_commands(path: &usvg::tiny_skia_path::Path, transform: Transform2D) -> Vec<PathCommand> {
    path.segments()
        .map(|segment| match segment {
            PathSegment::MoveTo(point) => {
                PathCommand::MoveTo(transform_skia_point(point, transform))
            }
            PathSegment::LineTo(point) => {
                PathCommand::LineTo(transform_skia_point(point, transform))
            }
            PathSegment::QuadTo(control, to) => PathCommand::QuadTo(
                transform_skia_point(control, transform),
                transform_skia_point(to, transform),
            ),
            PathSegment::CubicTo(control1, control2, to) => PathCommand::CubicTo(
                transform_skia_point(control1, transform),
                transform_skia_point(control2, transform),
                transform_skia_point(to, transform),
            ),
            PathSegment::Close => PathCommand::Close,
        })
        .collect()
}

fn transform_skia_point(point: usvg::tiny_skia_path::Point, transform: Transform2D) -> Point {
    transform.transform_point(Point::new(point.x, point.y))
}

fn tiny_transform_to_kui(transform: Transform) -> Transform2D {
    Transform2D::new(
        transform.sx,
        transform.kx,
        transform.ky,
        transform.sy,
        transform.tx,
        transform.ty,
    )
}

fn alpha_from_opacity(opacity: f32) -> u8 {
    (opacity.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn clip_path_rect(clip_path: &usvg::ClipPath) -> Result<Rect, SvgError> {
    if clip_path.clip_path().is_some() {
        return Err(SvgError::UnsupportedClipPath);
    }

    let clip_transform = tiny_transform_to_kui(clip_path.transform());
    let mut points = Vec::new();
    collect_clip_points(clip_path.root(), clip_transform, &mut points)?;
    rect_from_clip_points(&points)
}

fn collect_clip_points(
    group: &usvg::Group,
    clip_transform: Transform2D,
    points: &mut Vec<Point>,
) -> Result<(), SvgError> {
    if group.clip_path().is_some()
        || group.mask().is_some()
        || !group.filters().is_empty()
        || group.blend_mode() != usvg::BlendMode::Normal
    {
        return Err(SvgError::UnsupportedClipPath);
    }

    for node in group.children() {
        match node {
            usvg::Node::Group(child) => collect_clip_points(child, clip_transform, points)?,
            usvg::Node::Path(path) => {
                if !points.is_empty() {
                    return Err(SvgError::UnsupportedClipPath);
                }
                let path_transform =
                    clip_transform.then(&tiny_transform_to_kui(path.abs_transform()));
                let commands = path_commands(path.data(), path_transform);
                points.extend(clip_polygon_points(&commands)?);
            }
            usvg::Node::Image(_) | usvg::Node::Text(_) => {
                return Err(SvgError::UnsupportedClipPath);
            }
        }
    }

    Ok(())
}

fn clip_polygon_points(commands: &[PathCommand]) -> Result<Vec<Point>, SvgError> {
    let mut points = Vec::new();
    let mut closed = false;

    for command in commands {
        match *command {
            PathCommand::MoveTo(point) => {
                if !points.is_empty() {
                    return Err(SvgError::UnsupportedClipPath);
                }
                points.push(point);
            }
            PathCommand::LineTo(point) => points.push(point),
            PathCommand::Close => closed = true,
            PathCommand::QuadTo(_, _) | PathCommand::CubicTo(_, _, _) => {
                return Err(SvgError::UnsupportedClipPath);
            }
        }
    }

    if !closed {
        return Err(SvgError::UnsupportedClipPath);
    }
    if points.len() > 1
        && points_approximately_equal(points[0], *points.last().unwrap_or(&points[0]))
    {
        points.pop();
    }
    Ok(points)
}

fn rect_from_clip_points(points: &[Point]) -> Result<Rect, SvgError> {
    if points.len() != 4 {
        return Err(SvgError::UnsupportedClipPath);
    }

    let min_x = points
        .iter()
        .map(|point| point.x)
        .fold(f32::INFINITY, f32::min);
    let max_x = points
        .iter()
        .map(|point| point.x)
        .fold(f32::NEG_INFINITY, f32::max);
    let min_y = points
        .iter()
        .map(|point| point.y)
        .fold(f32::INFINITY, f32::min);
    let max_y = points
        .iter()
        .map(|point| point.y)
        .fold(f32::NEG_INFINITY, f32::max);

    if max_x <= min_x || max_y <= min_y {
        return Err(SvgError::UnsupportedClipPath);
    }

    let all_on_rect = points.iter().all(|point| {
        (approximately_equal(point.x, min_x) || approximately_equal(point.x, max_x))
            && (approximately_equal(point.y, min_y) || approximately_equal(point.y, max_y))
    });
    if !all_on_rect {
        return Err(SvgError::UnsupportedClipPath);
    }

    Ok(Rect::from_xywh(min_x, min_y, max_x - min_x, max_y - min_y))
}

fn points_approximately_equal(left: Point, right: Point) -> bool {
    approximately_equal(left.x, right.x) && approximately_equal(left.y, right.y)
}

fn approximately_equal(left: f32, right: f32) -> bool {
    (left - right).abs() <= 0.001
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::Primitive;

    #[test]
    fn parses_simple_path() {
        let document = SvgDocument::from_str(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M1 2 L10 2 L10 12 Z" fill="#ff0000"/>
            </svg>"##,
        )
        .unwrap();

        assert_eq!(document.size(), Size::new(24.0, 24.0));
        let [Primitive::Path(path)] = document.primitives() else {
            panic!("expected one path primitive");
        };
        assert_eq!(path.fill, Some(Color::RED));
        assert!(matches!(
            path.commands[0],
            PathCommand::MoveTo(Point { x: 1.0, y: 2.0 })
        ));
        assert!(path.is_closed());
    }

    #[test]
    fn normalizes_shapes_into_paths() {
        let document = SvgDocument::from_str(
            r##"<svg width="16" height="16" viewBox="0 0 16 16">
                <rect x="2" y="3" width="10" height="6" fill="#000"/>
            </svg>"##,
        )
        .unwrap();

        assert!(matches!(document.primitives(), [Primitive::Path(_)]));
    }

    #[test]
    fn extracts_stroked_icon_metadata() {
        let document = SvgDocument::from_str(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M4 12 L20 12" fill="none" stroke="#123456"
                    stroke-width="2" stroke-linecap="round" stroke-linejoin="bevel"/>
            </svg>"##,
        )
        .unwrap();

        let [Primitive::Path(path)] = document.primitives() else {
            panic!("expected one path primitive");
        };
        let stroke = path.stroke.expect("stroke");
        assert_eq!(stroke.color, Color::rgb(0x12, 0x34, 0x56));
        assert_eq!(stroke.width, 2.0);
        assert_eq!(stroke.line_cap, LineCap::Round);
        assert_eq!(stroke.line_join, LineJoin::Bevel);
    }

    #[test]
    fn preserves_even_odd_fill_rule() {
        let document = SvgDocument::from_str(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path fill-rule="evenodd" fill="#000"
                    d="M2 2 H22 V22 H2 Z M8 8 H16 V16 H8 Z"/>
            </svg>"##,
        )
        .unwrap();

        let [Primitive::Path(path)] = document.primitives() else {
            panic!("expected one path primitive");
        };
        assert_eq!(path.fill_rule, FillRule::EvenOdd);
    }

    #[test]
    fn rejects_unsupported_gradient() {
        let error = SvgDocument::from_str(
            r#"<svg width="10" height="10">
                <defs><linearGradient id="g"/></defs>
                <path d="M0 0 H10 V10 Z" fill="url(#g)"/>
            </svg>"#,
        )
        .unwrap_err();

        assert!(matches!(
            error,
            SvgError::UnsupportedFeature("linear gradients")
                | SvgError::UnsupportedPaint("paint servers")
        ));
    }

    #[test]
    fn rejects_text() {
        let error = SvgDocument::from_str(
            r#"<svg width="10" height="10"><text x="0" y="10">KUI</text></svg>"#,
        )
        .unwrap_err();

        assert_eq!(error, SvgError::UnsupportedFeature("text"));
    }

    #[test]
    fn rejects_empty_or_invisible_svg() {
        let error = SvgDocument::from_str(
            r#"<svg width="10" height="10">
                <path d="M0 0 H10 V10 H0 Z" fill="none" stroke="none"/>
            </svg>"#,
        )
        .unwrap_err();

        assert_eq!(error, SvgError::EmptyDocument);
    }

    #[test]
    fn supports_rectangular_clipping() {
        let document = SvgDocument::from_str(
            r##"<svg width="20" height="20" viewBox="0 0 20 20">
                <defs>
                    <clipPath id="clip"><rect x="2" y="3" width="10" height="11"/></clipPath>
                </defs>
                <g clip-path="url(#clip)">
                    <path d="M0 0 H20 V20 H0 Z" fill="#000"/>
                </g>
            </svg>"##,
        )
        .unwrap();

        let [Primitive::Group(group)] = document.primitives() else {
            panic!("expected clipped group");
        };
        assert_eq!(group.clip, Some(Rect::from_xywh(2.0, 3.0, 10.0, 11.0)));
    }
}
