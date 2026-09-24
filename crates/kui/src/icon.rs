//! Native icon and symbol documents.
//!
//! SVG remains useful as an authoring/import format, but application UI should
//! render through this native icon IR: intrinsic size, variants, symbol-layer
//! roles, palette mapping, and optional accessibility metadata.

use std::error::Error;
use std::fmt;

use crate::layout::Size;
use crate::render::{Primitive, RectPrimitive};
use crate::style::{Color, Stroke};
use crate::svg::{SvgDocument, SvgError};

/// Native symbol document alias.
pub type Symbol = IconDocument;
/// Public symbol document name for UI chrome icons.
pub type SymbolDocument = IconDocument;
/// Public symbol layer name.
pub type SymbolLayer = IconLayer;
/// Public symbol palette name.
pub type SymbolPalette = IconPalette;
/// Public symbol variant name.
pub type SymbolVariant = IconVariant;
/// Public symbol variant kind name.
pub type SymbolVariantKind = IconVariantKind;
/// Public symbol weight name.
pub type SymbolWeight = IconWeight;

/// Role assigned to one symbol layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum SymbolRole {
    /// Main layer, tinted by the palette primary color.
    #[default]
    Primary,
    /// Secondary layer, tinted by the palette secondary color.
    Secondary,
    /// Tertiary layer, tinted by the palette tertiary color.
    Tertiary,
    /// Fixed color layer that ignores palette tinting.
    Fixed,
    /// Multicolor layer that keeps source colors.
    Multicolor,
}

/// Symbol variant shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IconVariantKind {
    /// Default imported variant.
    #[default]
    Default,
    /// Outline/stroked variant.
    Outline,
    /// Filled variant.
    Fill,
}

/// Symbol stroke/fill weight metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IconWeight {
    /// Light symbol weight.
    Light,
    /// Regular symbol weight.
    #[default]
    Regular,
    /// Medium symbol weight.
    Medium,
    /// Bold symbol weight.
    Bold,
    /// Custom weight value.
    Custom(u16),
}

/// Palette used to resolve symbol roles at render time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IconPalette {
    /// Primary role color.
    pub primary: Color,
    /// Secondary role color.
    pub secondary: Color,
    /// Tertiary role color.
    pub tertiary: Color,
}

impl IconPalette {
    /// Create a palette from explicit role colors.
    #[inline]
    pub const fn new(primary: Color, secondary: Color, tertiary: Color) -> Self {
        Self {
            primary,
            secondary,
            tertiary,
        }
    }

    /// Create a single-color palette.
    #[inline]
    pub const fn monochrome(color: Color) -> Self {
        Self {
            primary: color,
            secondary: color,
            tertiary: color,
        }
    }

    /// Resolve a source color for a role, preserving source alpha.
    #[inline]
    pub fn resolve(self, role: SymbolRole, source: Color) -> Color {
        if source.is_transparent() {
            return source;
        }

        match role {
            SymbolRole::Primary => apply_role_color(source, self.primary),
            SymbolRole::Secondary => apply_role_color(source, self.secondary),
            SymbolRole::Tertiary => apply_role_color(source, self.tertiary),
            SymbolRole::Fixed | SymbolRole::Multicolor => source,
        }
    }
}

impl Default for IconPalette {
    #[inline]
    fn default() -> Self {
        Self::monochrome(Color::WHITE)
    }
}

/// One layer of symbol content.
#[derive(Debug, Clone)]
pub struct IconLayer {
    role: SymbolRole,
    primitives: Vec<Primitive>,
}

impl IconLayer {
    /// Create a layer with a role and primitives.
    #[inline]
    pub fn new(role: SymbolRole, primitives: Vec<Primitive>) -> Self {
        Self { role, primitives }
    }

    /// Layer role.
    #[inline]
    pub const fn role(&self) -> SymbolRole {
        self.role
    }

    /// Layer primitives.
    #[inline]
    pub fn primitives(&self) -> &[Primitive] {
        &self.primitives
    }
}

/// One symbol variant.
#[derive(Debug, Clone)]
pub struct IconVariant {
    name: String,
    kind: IconVariantKind,
    weight: IconWeight,
    layers: Vec<IconLayer>,
}

impl IconVariant {
    /// Create a variant.
    pub fn new(name: impl Into<String>, layers: Vec<IconLayer>) -> Self {
        Self {
            name: name.into(),
            kind: IconVariantKind::Default,
            weight: IconWeight::Regular,
            layers,
        }
    }

    /// Set the variant kind.
    #[inline]
    pub fn kind(mut self, kind: IconVariantKind) -> Self {
        self.kind = kind;
        self
    }

    /// Set the variant weight.
    #[inline]
    pub fn weight(mut self, weight: IconWeight) -> Self {
        self.weight = weight;
        self
    }

    /// Variant name.
    #[inline]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Variant kind.
    #[inline]
    pub const fn variant_kind(&self) -> IconVariantKind {
        self.kind
    }

    /// Variant weight.
    #[inline]
    pub const fn weight_value(&self) -> IconWeight {
        self.weight
    }

    /// Variant layers.
    #[inline]
    pub fn layers(&self) -> &[IconLayer] {
        &self.layers
    }
}

/// Parsed native icon document.
#[derive(Debug)]
pub struct IconDocument {
    size: Size,
    accessibility_label: Option<String>,
    variants: Vec<IconVariant>,
    /// Lazily produced `GraphicDocument` derived from the originating SVG
    /// source, when the document was parsed from a string. Used by
    /// `SymbolView` to route small tinted output through the resvg
    /// rasterize-to-texture cache instead of live Lyon tessellation.
    graphic_document: std::sync::OnceLock<Option<std::sync::Arc<crate::graphic::GraphicDocument>>>,
    source_svg: Option<std::sync::Arc<str>>,
}

impl Clone for IconDocument {
    fn clone(&self) -> Self {
        Self {
            size: self.size,
            accessibility_label: self.accessibility_label.clone(),
            variants: self.variants.clone(),
            graphic_document: std::sync::OnceLock::new(),
            source_svg: self.source_svg.clone(),
        }
    }
}

impl IconDocument {
    /// Build an icon document from validated SVG source.
    pub fn from_svg(svg: &str) -> Result<Self, IconError> {
        let document = SvgDocument::from_str(svg).map_err(IconError::Svg)?;
        Ok(Self::from_svg_document(document))
    }

    /// Convert an existing static SVG document into a native icon.
    pub fn from_svg_document(document: SvgDocument) -> Self {
        let size = document.size();
        let source_svg = document.source_svg().map(std::sync::Arc::<str>::from);
        let primitives = document.primitives().to_vec();
        let mut doc =
            Self::from_layers(size, vec![IconLayer::new(SymbolRole::Primary, primitives)]);
        doc.source_svg = source_svg;
        doc
    }

    /// Build an icon document from native layers.
    pub fn from_layers(size: Size, layers: Vec<IconLayer>) -> Self {
        Self {
            size,
            accessibility_label: None,
            variants: vec![IconVariant::new("default", layers)],
            graphic_document: std::sync::OnceLock::new(),
            source_svg: None,
        }
    }

    /// Build an icon document from explicit variants.
    pub fn from_variants(size: Size, variants: Vec<IconVariant>) -> Result<Self, IconError> {
        if variants.is_empty() {
            return Err(IconError::EmptyDocument);
        }

        Ok(Self {
            size,
            accessibility_label: None,
            variants,
            graphic_document: std::sync::OnceLock::new(),
            source_svg: None,
        })
    }

    /// Canonical SVG source kept from `from_svg` parsing, if available.
    #[inline]
    pub fn source_svg(&self) -> Option<&str> {
        self.source_svg.as_deref()
    }

    /// Lazily produce an `Arc<GraphicDocument>` derived from the preserved
    /// SVG source. `SymbolView` uses this to route small tinted output
    /// through the rasterize-to-texture cache for crisper rendering.
    pub fn as_graphic(&self) -> Option<std::sync::Arc<crate::graphic::GraphicDocument>> {
        self.graphic_document
            .get_or_init(|| {
                let source = self.source_svg.as_deref()?;
                crate::graphic::GraphicDocument::from_svg(
                    source,
                    crate::graphic::GraphicIntent::Illustration,
                )
                .ok()
                .map(std::sync::Arc::new)
            })
            .clone()
    }

    /// Intrinsic icon size.
    #[inline]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Set an accessibility label.
    #[inline]
    pub fn with_accessibility_label(mut self, label: impl Into<String>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }

    /// Accessibility label, if provided.
    #[inline]
    pub fn accessibility_label(&self) -> Option<&str> {
        self.accessibility_label.as_deref()
    }

    /// All variants.
    #[inline]
    pub fn variants(&self) -> &[IconVariant] {
        &self.variants
    }

    /// Default variant.
    #[inline]
    pub fn default_variant(&self) -> &IconVariant {
        &self.variants[0]
    }

    /// Find a variant by name.
    pub fn variant(&self, name: &str) -> Result<&IconVariant, IconError> {
        self.variants
            .iter()
            .find(|variant| variant.name() == name)
            .ok_or_else(|| IconError::UnknownVariant(name.to_string()))
    }

    /// Emit primitives for a variant with role-based palette mapping.
    pub fn primitives_for_variant(
        &self,
        variant_name: Option<&str>,
        palette: IconPalette,
    ) -> Result<Vec<Primitive>, IconError> {
        let variant = if let Some(name) = variant_name {
            self.variant(name)?
        } else {
            self.default_variant()
        };

        let mut primitives = Vec::new();
        for layer in variant.layers() {
            primitives.extend(
                layer
                    .primitives()
                    .iter()
                    .map(|primitive| map_primitive_palette(primitive, layer.role(), palette)),
            );
        }
        Ok(primitives)
    }
}

/// Icon import and lookup errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconError {
    /// SVG import failed.
    Svg(SvgError),
    /// No variants were supplied.
    EmptyDocument,
    /// Requested variant does not exist.
    UnknownVariant(String),
}

impl fmt::Display for IconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Svg(error) => write!(f, "failed to import SVG icon: {error}"),
            Self::EmptyDocument => f.write_str("icon document has no variants"),
            Self::UnknownVariant(name) => write!(f, "unknown icon variant: {name}"),
        }
    }
}

impl Error for IconError {}

fn apply_role_color(source: Color, role_color: Color) -> Color {
    let alpha = ((u16::from(source.a) * u16::from(role_color.a)) / 255) as u8;
    role_color.with_alpha(alpha)
}

fn map_stroke_palette(stroke: Stroke, role: SymbolRole, palette: IconPalette) -> Stroke {
    Stroke {
        color: palette.resolve(role, stroke.color),
        ..stroke
    }
}

fn map_primitive_palette(
    primitive: &Primitive,
    role: SymbolRole,
    palette: IconPalette,
) -> Primitive {
    match primitive {
        Primitive::Rect(rect) => {
            // `..rect.clone()` carries the cached AABB along; safe here
            // because `map_stroke_palette` only rewrites color (no width
            // change), so the cached envelope stays valid. If that ever
            // changes, switch to `RectPrimitive::new(...).fill(...).stroke(...)`.
            let new = RectPrimitive {
                fill: rect
                    .fill
                    .as_ref()
                    .map(|paint| map_paint_palette(paint, role, palette)),
                stroke: rect
                    .stroke
                    .map(|stroke| map_stroke_palette(stroke, role, palette)),
                ..rect.clone()
            };
            Primitive::Rect(new)
        }
        Primitive::Circle(circle) => {
            // Same invariant as Rect above: palette mapping changes only
            // color, not stroke width / radius, so the cached AABB stays
            // valid through direct field assignment.
            let mut circle = circle.clone();
            circle.fill = circle.fill.map(|color| palette.resolve(role, color));
            circle.stroke = circle
                .stroke
                .map(|stroke| map_stroke_palette(stroke, role, palette));
            Primitive::Circle(circle)
        }
        Primitive::Line(line) => {
            // Color-only mutation: cached AABB stays valid.
            let mut line = line.clone();
            line.stroke = map_stroke_palette(line.stroke, role, palette);
            Primitive::Line(line)
        }
        Primitive::Text(text) => {
            let mut text = text.clone();
            let new_color = palette.resolve(role, text.style.color);
            std::sync::Arc::make_mut(&mut text.style).color = new_color;
            Primitive::Text(text)
        }
        Primitive::Path(path) => {
            let mut path = path.clone();
            path.fill = path.fill.map(|color| palette.resolve(role, color));
            path.stroke = path
                .stroke
                .map(|stroke| map_stroke_palette(stroke, role, palette));
            Primitive::Path(path)
        }
        Primitive::Group(group) => {
            let mut group = group.clone();
            group.primitives = group
                .primitives
                .iter()
                .map(|primitive| map_primitive_palette(primitive, role, palette))
                .collect();
            Primitive::Group(group)
        }
        Primitive::Shadow(shadow) => {
            let mut shadow = shadow.clone();
            shadow.shadow.color = palette.resolve(role, shadow.shadow.color);
            Primitive::Shadow(shadow)
        }
        Primitive::Image(image) => Primitive::Image(image.clone()),
        Primitive::StaticGraphic(graphic) => Primitive::StaticGraphic(graphic.clone()),
        Primitive::BackdropBlur(b) => Primitive::BackdropBlur(b.clone()),
        Primitive::Shader(s) => Primitive::Shader(s.clone()),
    }
}

fn map_paint_palette(
    paint: &crate::style::Paint,
    role: SymbolRole,
    palette: IconPalette,
) -> crate::style::Paint {
    use crate::style::{GradientStop, Paint};
    match paint {
        Paint::Solid(color) => Paint::Solid(palette.resolve(role, *color)),
        Paint::LinearGradient {
            angle_radians,
            stops,
        } => Paint::LinearGradient {
            angle_radians: *angle_radians,
            stops: stops
                .iter()
                .map(|s| GradientStop::new(s.offset, palette.resolve(role, s.color)))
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
                .map(|s| GradientStop::new(s.offset, palette.resolve(role, s.color)))
                .collect(),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Point, Rect};
    use crate::render::PathPrimitive;

    #[test]
    fn imports_static_svg_as_primary_icon_layer() {
        let icon = IconDocument::from_svg(
            r##"<svg width="24" height="24" viewBox="0 0 24 24">
                <path d="M0 0 H24 V24 H0 Z" fill="#000"/>
            </svg>"##,
        )
        .unwrap();

        assert_eq!(icon.size(), Size::new(24.0, 24.0));
        assert_eq!(
            icon.default_variant().layers()[0].role(),
            SymbolRole::Primary
        );
    }

    #[test]
    fn palette_maps_roles_and_preserves_alpha() {
        let primitive = Primitive::Path(
            PathPrimitive::closed(vec![
                Point::ZERO,
                Point::new(10.0, 0.0),
                Point::new(10.0, 10.0),
            ])
            .fill(Color::rgba(0, 0, 0, 128)),
        );
        let icon = IconDocument::from_layers(
            Size::square(10.0),
            vec![IconLayer::new(SymbolRole::Secondary, vec![primitive])],
        );

        let primitives = icon
            .primitives_for_variant(
                None,
                IconPalette::new(Color::RED, Color::rgba(0, 255, 0, 128), Color::BLUE),
            )
            .unwrap();

        let [Primitive::Path(path)] = primitives.as_slice() else {
            panic!("expected path");
        };
        assert_eq!(path.fill, Some(Color::rgba(0, 255, 0, 64)));
    }

    #[test]
    fn fixed_layers_keep_source_colors() {
        let icon = IconDocument::from_layers(
            Size::square(10.0),
            vec![IconLayer::new(
                SymbolRole::Fixed,
                vec![Primitive::filled_rect(
                    Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                    Color::BLUE,
                )],
            )],
        );

        let primitives = icon
            .primitives_for_variant(None, IconPalette::monochrome(Color::RED))
            .unwrap();

        let [Primitive::Rect(rect)] = primitives.as_slice() else {
            panic!("expected rect");
        };
        assert_eq!(rect.fill, Some(crate::style::Paint::Solid(Color::BLUE)));
    }

    #[test]
    fn unknown_variant_is_typed_error() {
        let icon = IconDocument::from_layers(
            Size::square(1.0),
            vec![IconLayer::new(
                SymbolRole::Primary,
                vec![Primitive::filled_rect(
                    Rect::from_xywh(0.0, 0.0, 1.0, 1.0),
                    Color::WHITE,
                )],
            )],
        );

        assert_eq!(
            icon.variant("filled").unwrap_err(),
            IconError::UnknownVariant("filled".to_string())
        );
    }
}
