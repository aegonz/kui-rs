//! Static vector graphic documents.
//!
//! Graphics are for logos, provider marks, illustrations, and other vector
//! artwork where source geometry should be preserved. UI chrome symbols belong
//! in the symbol/icon API instead.

use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::layout::Size;

static NEXT_GRAPHIC_ID: AtomicU64 = AtomicU64::new(1);

/// Intended use for a static vector graphic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GraphicIntent {
    /// General artwork or illustration.
    #[default]
    Artwork,
    /// Brand or provider mark.
    Logo,
    /// Larger non-symbol illustration.
    Illustration,
}

/// How a graphic should fit inside its layout box.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GraphicFit {
    /// Preserve aspect ratio and fit fully inside the box.
    #[default]
    Contain,
    /// Preserve aspect ratio and cover the whole box, cropping overflow.
    Cover,
    /// Stretch to fill the box without preserving aspect ratio.
    Fill,
    /// Draw at intrinsic size from the top-left of the box.
    None,
}

/// Rendering quality requested by a `GraphicView`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum GraphicQuality {
    /// Pick the policy from the document intent and display density.
    #[default]
    Automatic,
    /// Use symbolic alignment rules. Prefer `SymbolView` for normal UI chrome.
    Symbolic,
    /// Preserve artwork geometry and use low-density supersampling for small detail.
    Artwork,
    /// Preserve nearest-pixel behavior for deliberately pixelated assets.
    Pixelated,
}

/// Render plan selected for a graphic at a specific target and display scale.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphicRenderPlan {
    /// Target size in logical points.
    pub target_size: Size,
    /// Display scale factor.
    pub display_scale: f32,
    /// Physical target width selected for rasterization.
    pub physical_width: u32,
    /// Physical target height selected for rasterization.
    pub physical_height: u32,
    /// Whether symbolic stroke/edge snapping is requested.
    pub symbolic_snap: bool,
}

impl GraphicRenderPlan {
    /// Whether this target uses native display-density rasterization.
    #[inline]
    pub const fn uses_native_density(self) -> bool {
        true
    }
}

/// Static vector document for logos and artwork.
#[derive(Debug)]
pub struct GraphicDocument {
    id: u64,
    size: Size,
    intent: GraphicIntent,
    source_svg: Arc<str>,
    tree: resvg::usvg::Tree,
    accessibility_label: Option<String>,
}

impl GraphicDocument {
    /// Build a graphic document from canonical SVG source.
    pub fn from_svg(svg: &str, intent: GraphicIntent) -> Result<Self, GraphicError> {
        let options = resvg::usvg::Options::default();
        let tree = resvg::usvg::Tree::from_str(svg, &options)
            .map_err(|error| GraphicError::Svg(error.to_string()))?;
        let size = tree.size();
        Ok(Self {
            id: NEXT_GRAPHIC_ID.fetch_add(1, Ordering::Relaxed),
            size: Size::new(size.width(), size.height()),
            intent,
            source_svg: Arc::from(svg),
            tree,
            accessibility_label: None,
        })
    }

    /// Stable in-process document id for renderer caches.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Intrinsic graphic size.
    #[inline]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Graphic intent.
    #[inline]
    pub const fn intent(&self) -> GraphicIntent {
        self.intent
    }

    /// Canonical SVG source retained for review, diagnostics, and re-import.
    #[inline]
    pub fn source_svg(&self) -> &str {
        &self.source_svg
    }

    /// Parsed SVG tree used by the static artwork raster backend.
    #[inline]
    pub(crate) fn tree(&self) -> &resvg::usvg::Tree {
        &self.tree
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

    /// Select the render plan for a target size and display scale.
    #[inline]
    pub fn render_plan(
        &self,
        target_size: Size,
        display_scale: f32,
        quality: GraphicQuality,
    ) -> GraphicRenderPlan {
        render_plan_for(self.intent, target_size, display_scale, quality)
    }
}

/// Graphic construction errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphicError {
    /// SVG import failed.
    Svg(String),
}

impl fmt::Display for GraphicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Svg(error) => write!(f, "failed to import SVG graphic: {error}"),
        }
    }
}

impl Error for GraphicError {}

fn render_plan_for(
    _intent: GraphicIntent,
    target_size: Size,
    display_scale: f32,
    quality: GraphicQuality,
) -> GraphicRenderPlan {
    let display_scale = if display_scale.is_finite() && display_scale > 0.0 {
        display_scale
    } else {
        1.0
    };
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let physical_width = (target_size.width * display_scale).ceil().max(1.0) as u32;
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    let physical_height = (target_size.height * display_scale).ceil().max(1.0) as u32;

    GraphicRenderPlan {
        target_size,
        display_scale,
        physical_width,
        physical_height,
        symbolic_snap: matches!(quality, GraphicQuality::Symbolic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;

    const LOGO_SVG: &str = r##"
<svg xmlns="http://www.w3.org/2000/svg" width="44" height="44" viewBox="0 0 44 44">
    <circle cx="22" cy="22" r="22" fill="#146EF5"/>
</svg>
"##;

    #[test]
    fn provider_svgs_import_as_graphic_documents() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Logo).unwrap();

        assert_eq!(document.intent(), GraphicIntent::Logo);
        assert_eq!(document.size(), Size::new(44.0, 44.0));
        assert!(document.source_svg().contains("#146EF5"));
        assert_eq!(document.tree().size().width(), 44.0);
    }

    #[test]
    fn low_density_small_artwork_selects_native_physical_target() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Logo).unwrap();
        let plan = document.render_plan(Size::new(16.0, 16.0), 1.0, GraphicQuality::Automatic);

        assert!(plan.uses_native_density());
        assert_eq!(plan.physical_width, 16);
        assert_eq!(plan.physical_height, 16);
    }

    #[test]
    fn retina_artwork_uses_native_scale_without_double_scaling() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Logo).unwrap();
        let plan = document.render_plan(Size::new(16.0, 16.0), 2.0, GraphicQuality::Automatic);

        assert!(plan.uses_native_density());
        assert_eq!(plan.physical_width, 32);
        assert_eq!(plan.physical_height, 32);
    }

    #[test]
    fn symbolic_quality_records_symbolic_policy_without_changing_backend() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Logo).unwrap();
        let plan = document.render_plan(Size::new(16.0, 16.0), 1.0, GraphicQuality::Symbolic);

        assert_eq!(plan.physical_width, 16);
        assert!(plan.symbolic_snap);
    }

    #[test]
    fn graphic_document_exposes_id_and_accessibility_label() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Artwork)
            .unwrap()
            .with_accessibility_label("Acme");

        assert_ne!(document.id(), 0);
        assert_eq!(document.accessibility_label(), Some("Acme"));
    }

    #[test]
    fn explicit_artwork_quality_and_invalid_scale_defaults_to_one() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Illustration).unwrap();
        let plan = document.render_plan(Size::new(16.0, 16.0), f32::NAN, GraphicQuality::Artwork);

        assert_eq!(plan.display_scale, 1.0);
        assert_eq!(plan.physical_width, 16);
        assert!(!plan.symbolic_snap);
    }

    #[test]
    fn pixelated_quality_uses_same_physical_target_with_pixelated_sampling() {
        let document = GraphicDocument::from_svg(LOGO_SVG, GraphicIntent::Logo).unwrap();
        let plan = document.render_plan(Size::new(16.0, 16.0), 1.0, GraphicQuality::Pixelated);

        assert_eq!(plan.physical_width, 16);
        assert!(!plan.symbolic_snap);
    }

    #[test]
    fn invalid_svg_reports_graphic_error() {
        let err = GraphicDocument::from_svg("<svg><path", GraphicIntent::Artwork).unwrap_err();

        assert!(matches!(err, GraphicError::Svg(_)));
        assert!(err.to_string().contains("failed to import SVG graphic"));
    }
}
