//! Native icon asset compiler helpers.

use std::error::Error;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::icon::{
    IconDocument, IconError, IconLayer, IconVariant, IconVariantKind, IconWeight, SymbolRole,
};
use crate::layout::{Point, Rect};
use crate::render::{FillRule, PathCommand, PathPrimitive, Primitive, RectPrimitive};
use crate::style::{Color, LineCap, LineJoin, Stroke};

/// Deterministic compiled icon asset.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompiledIconAsset {
    /// Asset name.
    pub name: String,
    /// Intrinsic width.
    pub width: f32,
    /// Intrinsic height.
    pub height: f32,
    /// Compiled variants.
    pub variants: Vec<CompiledIconVariant>,
}

impl CompiledIconAsset {
    /// Deserialize a compiled icon asset from JSON.
    pub fn from_json(json: &str) -> Result<Self, IconAssetError> {
        serde_json::from_str(json).map_err(IconAssetError::Json)
    }

    /// Serialize to stable pretty JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Compiled icon variant.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompiledIconVariant {
    /// Variant name.
    pub name: String,
    /// Variant kind.
    pub kind: String,
    /// Variant weight.
    pub weight: String,
    /// Layers.
    pub layers: Vec<CompiledIconLayer>,
}

/// Compiled icon layer.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompiledIconLayer {
    /// Symbol role.
    pub role: String,
    /// Layer primitives.
    pub primitives: Vec<CompiledPrimitive>,
}

/// Serializable primitive subset used by compiled icons.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompiledPrimitive {
    /// Rect primitive.
    Rect {
        /// Bounds.
        bounds: CompiledRect,
        /// Fill color.
        fill: Option<CompiledColor>,
        /// Stroke.
        stroke: Option<CompiledStroke>,
    },
    /// Path primitive.
    Path {
        /// Commands.
        commands: Vec<CompiledPathCommand>,
        /// Fill rule.
        fill_rule: String,
        /// Fill color.
        fill: Option<CompiledColor>,
        /// Stroke.
        stroke: Option<CompiledStroke>,
    },
    /// Group primitive.
    Group {
        /// Optional clip.
        clip: Option<CompiledRect>,
        /// Child primitives.
        primitives: Vec<CompiledPrimitive>,
    },
}

/// Serializable rectangle.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct CompiledRect {
    /// X coordinate.
    pub x: f32,
    /// Y coordinate.
    pub y: f32,
    /// Width.
    pub width: f32,
    /// Height.
    pub height: f32,
}

/// Serializable color.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompiledColor {
    /// Red channel.
    pub r: u8,
    /// Green channel.
    pub g: u8,
    /// Blue channel.
    pub b: u8,
    /// Alpha channel.
    pub a: u8,
}

/// Serializable stroke.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompiledStroke {
    /// Color.
    pub color: CompiledColor,
    /// Width.
    pub width: f32,
    /// Line cap.
    pub line_cap: String,
    /// Line join.
    pub line_join: String,
    /// Miter limit.
    pub miter_limit: f32,
}

/// Serializable path command.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum CompiledPathCommand {
    /// Move command.
    MoveTo { to: CompiledPoint },
    /// Line command.
    LineTo { to: CompiledPoint },
    /// Quadratic curve command.
    QuadTo {
        /// Control point.
        control: CompiledPoint,
        /// End point.
        to: CompiledPoint,
    },
    /// Cubic curve command.
    CubicTo {
        /// First control point.
        control1: CompiledPoint,
        /// Second control point.
        control2: CompiledPoint,
        /// End point.
        to: CompiledPoint,
    },
    /// Close current contour.
    Close,
}

/// Serializable point.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct CompiledPoint {
    /// X coordinate.
    pub x: f32,
    /// Y coordinate.
    pub y: f32,
}

/// Icon compiler error.
#[derive(Debug)]
pub enum IconCompilerError {
    /// Import failed.
    Import(IconError),
    /// Unsupported primitive for the compiler output format.
    UnsupportedPrimitive(&'static str),
}

impl fmt::Display for IconCompilerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Import(error) => write!(f, "{error}"),
            Self::UnsupportedPrimitive(kind) => {
                write!(f, "unsupported icon compiler primitive: {kind}")
            }
        }
    }
}

impl Error for IconCompilerError {}

/// Compiled icon asset loading error.
#[derive(Debug)]
pub enum IconAssetError {
    /// JSON deserialization failed.
    Json(serde_json::Error),
    /// The compiled asset has an invalid intrinsic size.
    InvalidSize {
        /// Width from the asset.
        width: f32,
        /// Height from the asset.
        height: f32,
    },
    /// A variant uses an unknown kind string.
    InvalidVariantKind(String),
    /// A variant uses an unknown weight string.
    InvalidWeight(String),
    /// A layer uses an unknown role string.
    InvalidRole(String),
    /// A primitive uses an unknown fill-rule string.
    InvalidFillRule(String),
    /// A stroke uses an unknown line-cap string.
    InvalidLineCap(String),
    /// A stroke uses an unknown line-join string.
    InvalidLineJoin(String),
    /// A point or rectangle contains a non-finite coordinate.
    InvalidGeometry,
    /// No variants were supplied.
    EmptyDocument,
}

impl fmt::Display for IconAssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(error) => write!(f, "failed to parse compiled icon asset JSON: {error}"),
            Self::InvalidSize { width, height } => {
                write!(f, "compiled icon asset has invalid size {width}x{height}")
            }
            Self::InvalidVariantKind(kind) => {
                write!(f, "compiled icon asset has invalid variant kind: {kind}")
            }
            Self::InvalidWeight(weight) => {
                write!(f, "compiled icon asset has invalid weight: {weight}")
            }
            Self::InvalidRole(role) => write!(f, "compiled icon asset has invalid role: {role}"),
            Self::InvalidFillRule(rule) => {
                write!(f, "compiled icon asset has invalid fill rule: {rule}")
            }
            Self::InvalidLineCap(cap) => {
                write!(f, "compiled icon asset has invalid line cap: {cap}")
            }
            Self::InvalidLineJoin(join) => {
                write!(f, "compiled icon asset has invalid line join: {join}")
            }
            Self::InvalidGeometry => f.write_str("compiled icon asset has invalid geometry"),
            Self::EmptyDocument => f.write_str("compiled icon asset has no variants"),
        }
    }
}

impl Error for IconAssetError {}

impl From<IconAssetError> for std::io::Error {
    fn from(error: IconAssetError) -> Self {
        Self::new(std::io::ErrorKind::InvalidData, error)
    }
}

impl IconDocument {
    /// Build an icon document from a compiled native icon asset.
    pub fn from_compiled_asset(asset: CompiledIconAsset) -> Result<Self, IconAssetError> {
        asset.try_into()
    }

    /// Build an icon document from compiled native icon asset JSON.
    pub fn from_compiled_json(json: &str) -> Result<Self, IconAssetError> {
        CompiledIconAsset::from_json(json)?.try_into()
    }
}

impl TryFrom<CompiledIconAsset> for IconDocument {
    type Error = IconAssetError;

    fn try_from(asset: CompiledIconAsset) -> Result<Self, Self::Error> {
        if asset.width <= 0.0
            || asset.height <= 0.0
            || !asset.width.is_finite()
            || !asset.height.is_finite()
        {
            return Err(IconAssetError::InvalidSize {
                width: asset.width,
                height: asset.height,
            });
        }
        if asset.variants.is_empty() {
            return Err(IconAssetError::EmptyDocument);
        }

        let variants = asset
            .variants
            .into_iter()
            .map(load_variant)
            .collect::<Result<Vec<_>, _>>()?;
        IconDocument::from_variants(
            crate::layout::Size::new(asset.width, asset.height),
            variants,
        )
        .map_err(|_| IconAssetError::EmptyDocument)
    }
}

/// Compile SVG source into deterministic icon asset data.
pub fn compile_svg_icon(name: &str, svg: &str) -> Result<CompiledIconAsset, IconCompilerError> {
    let icon = IconDocument::from_svg(svg).map_err(IconCompilerError::Import)?;
    compile_icon_document(name, &icon)
}

/// Compile a native icon document into deterministic asset data.
pub fn compile_icon_document(
    name: &str,
    icon: &IconDocument,
) -> Result<CompiledIconAsset, IconCompilerError> {
    Ok(CompiledIconAsset {
        name: name.to_string(),
        width: icon.size().width,
        height: icon.size().height,
        variants: icon
            .variants()
            .iter()
            .map(compile_variant)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn compile_variant(variant: &IconVariant) -> Result<CompiledIconVariant, IconCompilerError> {
    Ok(CompiledIconVariant {
        name: variant.name().to_string(),
        kind: format!("{:?}", variant.variant_kind()),
        weight: format!("{:?}", variant.weight_value()),
        layers: variant
            .layers()
            .iter()
            .map(compile_layer)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn compile_layer(layer: &IconLayer) -> Result<CompiledIconLayer, IconCompilerError> {
    Ok(CompiledIconLayer {
        role: role_name(layer.role()).to_string(),
        primitives: layer
            .primitives()
            .iter()
            .map(compile_primitive)
            .collect::<Result<Vec<_>, _>>()?,
    })
}

fn compile_primitive(primitive: &Primitive) -> Result<CompiledPrimitive, IconCompilerError> {
    match primitive {
        Primitive::Rect(rect) => Ok(CompiledPrimitive::Rect {
            bounds: rect.bounds.into(),
            fill: compile_paint(rect.fill.as_ref())?,
            stroke: rect.stroke.map(Into::into),
        }),
        Primitive::Path(path) => Ok(CompiledPrimitive::Path {
            commands: path.commands.iter().copied().map(Into::into).collect(),
            fill_rule: fill_rule_name(path.fill_rule).to_string(),
            fill: path.fill.map(Into::into),
            stroke: path.stroke.map(Into::into),
        }),
        Primitive::Group(group) => Ok(CompiledPrimitive::Group {
            clip: group.clip.map(Into::into),
            primitives: group
                .primitives
                .iter()
                .map(compile_primitive)
                .collect::<Result<Vec<_>, _>>()?,
        }),
        Primitive::Circle(_) => Err(IconCompilerError::UnsupportedPrimitive("circle")),
        Primitive::Line(_) => Err(IconCompilerError::UnsupportedPrimitive("line")),
        Primitive::Text(_) => Err(IconCompilerError::UnsupportedPrimitive("text")),
        Primitive::Shadow(_) => Err(IconCompilerError::UnsupportedPrimitive("shadow")),
        Primitive::Image(_) => Err(IconCompilerError::UnsupportedPrimitive("image")),
        Primitive::StaticGraphic(_) => {
            Err(IconCompilerError::UnsupportedPrimitive("static_graphic"))
        }
        Primitive::BackdropBlur(_) => Err(IconCompilerError::UnsupportedPrimitive("backdrop_blur")),
        Primitive::Shader(_) => Err(IconCompilerError::UnsupportedPrimitive("shader")),
    }
}

fn compile_paint(
    paint: Option<&crate::style::Paint>,
) -> Result<Option<CompiledColor>, IconCompilerError> {
    match paint {
        None => Ok(None),
        Some(crate::style::Paint::Solid(color)) => Ok(Some((*color).into())),
        Some(_) => Err(IconCompilerError::UnsupportedPrimitive("gradient_paint")),
    }
}

fn load_variant(variant: CompiledIconVariant) -> Result<IconVariant, IconAssetError> {
    let kind = parse_variant_kind(&variant.kind)?;
    let weight = parse_weight(&variant.weight)?;
    let layers = variant
        .layers
        .into_iter()
        .map(load_layer)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(IconVariant::new(variant.name, layers)
        .kind(kind)
        .weight(weight))
}

fn load_layer(layer: CompiledIconLayer) -> Result<IconLayer, IconAssetError> {
    let role = parse_role(&layer.role)?;
    let primitives = layer
        .primitives
        .into_iter()
        .map(load_primitive)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(IconLayer::new(role, primitives))
}

fn load_primitive(primitive: CompiledPrimitive) -> Result<Primitive, IconAssetError> {
    match primitive {
        CompiledPrimitive::Rect {
            bounds,
            fill,
            stroke,
        } => {
            let mut rect = RectPrimitive::new(load_rect(bounds)?);
            if let Some(fill) = fill {
                rect = rect.fill(Color::from(fill));
            }
            if let Some(stroke) = stroke {
                rect = rect.stroke(load_stroke(stroke)?);
            }
            Ok(Primitive::Rect(rect))
        }
        CompiledPrimitive::Path {
            commands,
            fill_rule,
            fill,
            stroke,
        } => {
            let commands = commands
                .into_iter()
                .map(load_path_command)
                .collect::<Result<Vec<_>, _>>()?;
            let mut path = PathPrimitive::new(commands).fill_rule(parse_fill_rule(&fill_rule)?);
            if let Some(fill) = fill {
                path = path.fill(Color::from(fill));
            }
            if let Some(stroke) = stroke {
                path = path.stroke(load_stroke(stroke)?);
            }
            Ok(Primitive::Path(path))
        }
        CompiledPrimitive::Group { clip, primitives } => {
            let primitives = primitives
                .into_iter()
                .map(load_primitive)
                .collect::<Result<Vec<_>, _>>()?;
            if let Some(clip) = clip {
                Ok(Primitive::clipped_group(primitives, load_rect(clip)?))
            } else {
                Ok(Primitive::group(primitives))
            }
        }
    }
}

fn load_path_command(command: CompiledPathCommand) -> Result<PathCommand, IconAssetError> {
    match command {
        CompiledPathCommand::MoveTo { to } => Ok(PathCommand::MoveTo(load_point(to)?)),
        CompiledPathCommand::LineTo { to } => Ok(PathCommand::LineTo(load_point(to)?)),
        CompiledPathCommand::QuadTo { control, to } => {
            Ok(PathCommand::QuadTo(load_point(control)?, load_point(to)?))
        }
        CompiledPathCommand::CubicTo {
            control1,
            control2,
            to,
        } => Ok(PathCommand::CubicTo(
            load_point(control1)?,
            load_point(control2)?,
            load_point(to)?,
        )),
        CompiledPathCommand::Close => Ok(PathCommand::Close),
    }
}

fn load_stroke(stroke: CompiledStroke) -> Result<Stroke, IconAssetError> {
    Ok(Stroke::new(Color::from(stroke.color), stroke.width)
        .with_line_cap(parse_line_cap(&stroke.line_cap)?)
        .with_line_join(parse_line_join(&stroke.line_join)?)
        .with_miter_limit(stroke.miter_limit))
}

fn load_point(point: CompiledPoint) -> Result<Point, IconAssetError> {
    if point.x.is_finite() && point.y.is_finite() {
        Ok(Point::new(point.x, point.y))
    } else {
        Err(IconAssetError::InvalidGeometry)
    }
}

fn load_rect(rect: CompiledRect) -> Result<Rect, IconAssetError> {
    if rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width >= 0.0
        && rect.height >= 0.0
    {
        Ok(Rect::from_xywh(rect.x, rect.y, rect.width, rect.height))
    } else {
        Err(IconAssetError::InvalidGeometry)
    }
}

fn parse_role(role: &str) -> Result<SymbolRole, IconAssetError> {
    match role {
        "primary" | "Primary" => Ok(SymbolRole::Primary),
        "secondary" | "Secondary" => Ok(SymbolRole::Secondary),
        "tertiary" | "Tertiary" => Ok(SymbolRole::Tertiary),
        "fixed" | "Fixed" => Ok(SymbolRole::Fixed),
        "multicolor" | "Multicolor" => Ok(SymbolRole::Multicolor),
        other => Err(IconAssetError::InvalidRole(other.to_string())),
    }
}

fn parse_variant_kind(kind: &str) -> Result<IconVariantKind, IconAssetError> {
    match kind {
        "default" | "Default" => Ok(IconVariantKind::Default),
        "outline" | "Outline" => Ok(IconVariantKind::Outline),
        "fill" | "Fill" => Ok(IconVariantKind::Fill),
        other => Err(IconAssetError::InvalidVariantKind(other.to_string())),
    }
}

fn parse_weight(weight: &str) -> Result<IconWeight, IconAssetError> {
    match weight {
        "light" | "Light" => Ok(IconWeight::Light),
        "regular" | "Regular" => Ok(IconWeight::Regular),
        "medium" | "Medium" => Ok(IconWeight::Medium),
        "bold" | "Bold" => Ok(IconWeight::Bold),
        other => parse_custom_weight(other)
            .ok_or_else(|| IconAssetError::InvalidWeight(other.to_string())),
    }
}

fn parse_custom_weight(weight: &str) -> Option<IconWeight> {
    let value = weight
        .strip_prefix("custom:")
        .or_else(|| weight.strip_prefix("Custom(")?.strip_suffix(')'))?;
    value.parse::<u16>().ok().map(IconWeight::Custom)
}

fn parse_fill_rule(rule: &str) -> Result<FillRule, IconAssetError> {
    match rule {
        "non_zero" | "NonZero" => Ok(FillRule::NonZero),
        "even_odd" | "EvenOdd" => Ok(FillRule::EvenOdd),
        other => Err(IconAssetError::InvalidFillRule(other.to_string())),
    }
}

fn parse_line_cap(cap: &str) -> Result<LineCap, IconAssetError> {
    match cap {
        "butt" | "Butt" => Ok(LineCap::Butt),
        "round" | "Round" => Ok(LineCap::Round),
        "square" | "Square" => Ok(LineCap::Square),
        other => Err(IconAssetError::InvalidLineCap(other.to_string())),
    }
}

fn parse_line_join(join: &str) -> Result<LineJoin, IconAssetError> {
    match join {
        "miter" | "Miter" => Ok(LineJoin::Miter),
        "miter_clip" | "MiterClip" => Ok(LineJoin::MiterClip),
        "round" | "Round" => Ok(LineJoin::Round),
        "bevel" | "Bevel" => Ok(LineJoin::Bevel),
        other => Err(IconAssetError::InvalidLineJoin(other.to_string())),
    }
}

fn role_name(role: SymbolRole) -> &'static str {
    match role {
        SymbolRole::Primary => "primary",
        SymbolRole::Secondary => "secondary",
        SymbolRole::Tertiary => "tertiary",
        SymbolRole::Fixed => "fixed",
        SymbolRole::Multicolor => "multicolor",
    }
}

fn fill_rule_name(fill_rule: FillRule) -> &'static str {
    match fill_rule {
        FillRule::NonZero => "non_zero",
        FillRule::EvenOdd => "even_odd",
    }
}

impl From<Point> for CompiledPoint {
    #[inline]
    fn from(point: Point) -> Self {
        Self {
            x: point.x,
            y: point.y,
        }
    }
}

impl From<Rect> for CompiledRect {
    #[inline]
    fn from(rect: Rect) -> Self {
        Self {
            x: rect.origin.x,
            y: rect.origin.y,
            width: rect.size.width,
            height: rect.size.height,
        }
    }
}

impl From<Color> for CompiledColor {
    #[inline]
    fn from(color: Color) -> Self {
        Self {
            r: color.r,
            g: color.g,
            b: color.b,
            a: color.a,
        }
    }
}

impl From<CompiledColor> for Color {
    #[inline]
    fn from(color: CompiledColor) -> Self {
        Self::rgba(color.r, color.g, color.b, color.a)
    }
}

impl From<Stroke> for CompiledStroke {
    #[inline]
    fn from(stroke: Stroke) -> Self {
        Self {
            color: stroke.color.into(),
            width: stroke.width,
            line_cap: line_cap_name(stroke.line_cap).to_string(),
            line_join: line_join_name(stroke.line_join).to_string(),
            miter_limit: stroke.miter_limit,
        }
    }
}

impl From<PathCommand> for CompiledPathCommand {
    fn from(command: PathCommand) -> Self {
        match command {
            PathCommand::MoveTo(to) => Self::MoveTo { to: to.into() },
            PathCommand::LineTo(to) => Self::LineTo { to: to.into() },
            PathCommand::QuadTo(control, to) => Self::QuadTo {
                control: control.into(),
                to: to.into(),
            },
            PathCommand::CubicTo(control1, control2, to) => Self::CubicTo {
                control1: control1.into(),
                control2: control2.into(),
                to: to.into(),
            },
            PathCommand::Close => Self::Close,
        }
    }
}

fn line_cap_name(line_cap: LineCap) -> &'static str {
    match line_cap {
        LineCap::Butt => "butt",
        LineCap::Round => "round",
        LineCap::Square => "square",
    }
}

fn line_join_name(line_join: LineJoin) -> &'static str {
    match line_join {
        LineJoin::Miter => "miter",
        LineJoin::MiterClip => "miter_clip",
        LineJoin::Round => "round",
        LineJoin::Bevel => "bevel",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiler_emits_deterministic_path_asset() {
        let svg = r##"<svg width="24" height="24" viewBox="0 0 24 24">
            <path d="M0 0 H24 V24 H0 Z" fill="#000"/>
        </svg>"##;

        let first = compile_svg_icon("square", svg)
            .unwrap()
            .to_json_pretty()
            .unwrap();
        let second = compile_svg_icon("square", svg)
            .unwrap()
            .to_json_pretty()
            .unwrap();

        assert_eq!(first, second);
        assert!(first.contains("\"name\": \"square\""));
        assert!(first.contains("\"role\": \"primary\""));
    }

    #[test]
    fn compiler_surfaces_unsupported_svg_features() {
        let svg = r##"<svg width="24" height="24" viewBox="0 0 24 24">
            <linearGradient id="g"><stop offset="0" stop-color="#000"/></linearGradient>
            <path d="M0 0 H24 V24 H0 Z" fill="url(#g)"/>
        </svg>"##;

        let error = compile_svg_icon("gradient", svg).unwrap_err().to_string();

        assert!(error.contains("linear gradients"));
    }

    #[test]
    fn compiled_json_round_trips_to_native_icon_document() {
        let svg = r##"<svg width="24" height="24" viewBox="0 0 24 24">
            <path d="M4 12 H20" fill="none" stroke="#000" stroke-width="2"
                  stroke-linecap="round"/>
        </svg>"##;
        let json = compile_svg_icon("line", svg)
            .unwrap()
            .to_json_pretty()
            .unwrap();

        let icon = IconDocument::from_compiled_json(&json).unwrap();

        assert_eq!(icon.size(), crate::layout::Size::new(24.0, 24.0));
        let primitives = icon
            .primitives_for_variant(None, crate::icon::IconPalette::monochrome(Color::RED))
            .unwrap();
        let [Primitive::Path(path)] = primitives.as_slice() else {
            panic!("expected path primitive");
        };
        let stroke = path.stroke.expect("stroke");
        assert_eq!(stroke.color, Color::RED);
        assert_eq!(stroke.width, 2.0);
        assert_eq!(stroke.line_cap, LineCap::Round);
    }

    #[test]
    fn compiled_asset_loader_rejects_unknown_roles() {
        let json = r#"{
            "name": "bad",
            "width": 24.0,
            "height": 24.0,
            "variants": [{
                "name": "default",
                "kind": "Default",
                "weight": "Regular",
                "layers": [{
                    "role": "decorative",
                    "primitives": []
                }]
            }]
        }"#;

        let error = IconDocument::from_compiled_json(json)
            .unwrap_err()
            .to_string();

        assert!(error.contains("invalid role"));
    }
}
