//! Image and static-vector graphic primitives.
//!
//! [`ImagePrimitive`] wraps a texture-backed [`ImageDocument`] with a
//! destination rect and sampling policy; [`StaticGraphicPrimitive`]
//! wraps a [`GraphicDocument`] of source vector geometry with fit,
//! quality, opacity, and an optional composite-time tint. Both types
//! hand-roll `PartialEq` so identity is keyed on the document id
//! rather than the `Arc` pointer.

use std::sync::{Arc, OnceLock};

use crate::graphic::{GraphicDocument, GraphicFit, GraphicQuality};
use crate::image::{ImageDocument, ImageSampling};
use crate::layout::{EdgeInsets, Rect, Transform2D};
use crate::style::Color;

/// A texture-backed static image primitive.
///
/// `bounds` is stored in local space; `transform` carries the cumulative
/// local→world mapping at emit time. The tessellator and damage tracker
/// resolve to world space via `world_bounds()`. Default `transform` is
/// identity (ADR-003 / C1 Phase 5).
#[derive(Debug, Clone)]
pub struct ImagePrimitive {
    /// Image document containing decoded density variants.
    pub document: Arc<ImageDocument>,
    /// Destination rectangle in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Source rectangle in logical image coordinates. `None` samples the whole image.
    pub source_rect: Option<Rect>,
    /// Per-instance opacity multiplier.
    pub opacity: f32,
    /// Sampling policy requested by the view.
    pub sampling: ImageSampling,
    /// Lazily-computed world-space AABB. Phase B.1 + perf-regression
    /// follow-up.
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl ImagePrimitive {
    /// Create an image primitive that draws the whole image into `bounds` with
    /// an identity transform.
    #[inline]
    pub fn new(document: Arc<ImageDocument>, bounds: Rect) -> Self {
        Self {
            document,
            bounds,
            transform: Transform2D::IDENTITY,
            source_rect: None,
            opacity: 1.0,
            sampling: ImageSampling::Linear,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the world-space AABB on demand.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Return the world-space destination bounds (`transform * bounds`).
    #[inline]
    pub fn world_bounds(&self) -> Rect {
        if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        }
    }

    /// Return the cached world-space AABB. Computed on first call,
    /// O(1) field read on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Set the source rectangle in logical image coordinates.
    #[inline]
    pub fn source_rect(mut self, source_rect: Rect) -> Self {
        self.source_rect = Some(source_rect);
        self
    }

    /// Set opacity.
    #[inline]
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Set the sampling policy.
    #[inline]
    pub fn sampling(mut self, sampling: ImageSampling) -> Self {
        self.sampling = sampling;
        self
    }

    /// Returns true when the image can produce visible output.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.0 && self.bounds.width() > 0.0 && self.bounds.height() > 0.0
    }

    /// Damage bounds in world space, including interpolation padding where
    /// bilinear sampling can touch neighboring pixels.
    #[inline]
    pub fn damage_bounds(&self) -> Rect {
        let world = self.world_bounds();
        match self.sampling {
            ImageSampling::Linear => world.outset(EdgeInsets::all(1.0)),
            ImageSampling::Nearest => world,
        }
    }

    /// Returns true if every pixel this image primitive covers is fully
    /// opaque — safe to render with `Src` blend + depth-write enabled
    /// for the depth-buffer opaque-reject path (Phase B.5).
    ///
    /// Conservative: today `ImageDocument` does not track whether the
    /// decoded image has a fully-opaque alpha channel, so this always
    /// returns `false` to preserve correctness. A future enhancement
    /// can probe the source bytes during decode and surface a
    /// `has_alpha_channel` flag for `ImagePrimitive` to consult.
    #[inline]
    pub fn is_opaque(&self) -> bool {
        // Without a `texture_has_alpha_channel` signal on `ImageDocument`,
        // the conservative answer is "not opaque". `opacity < 1.0`
        // would already preclude opacity, but we don't bother to fast-
        // path the inverse — every image flows through the translucent
        // path.
        false
    }
}

impl PartialEq for ImagePrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.document.id() == other.document.id()
            && self.bounds == other.bounds
            && self.transform == other.transform
            && self.source_rect == other.source_rect
            && self.opacity == other.opacity
            && self.sampling == other.sampling
    }
}

/// A renderer-owned static vector graphic primitive.
///
/// Unlike symbolic icons, this preserves the source artwork and carries the
/// layout box to the renderer so low-density resolve decisions use the view's
/// requested size instead of the bounds of already-expanded paths.
///
/// `bounds` is stored in local space; `transform` carries the cumulative
/// local→world mapping at emit time. The tessellator and damage tracker
/// resolve to world space via `world_bounds()`. Default `transform` is
/// identity (ADR-003 / C1 Phase 5).
#[derive(Debug, Clone)]
pub struct StaticGraphicPrimitive {
    /// Vector document containing source geometry and stable cache id.
    pub document: Arc<GraphicDocument>,
    /// Destination rectangle in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Fit behavior within `bounds`.
    pub fit: GraphicFit,
    /// Quality policy requested by the view.
    pub quality: GraphicQuality,
    /// Per-instance opacity multiplier.
    pub opacity: f32,
    /// Optional tint applied at composite time. The rasterized texture is
    /// cached independently of tint; the shader silhouettes the document with
    /// `tint.rgb` and blends by `tint.a`. `None` means "use texture as-is".
    pub tint: Option<Color>,
    /// Lazily-computed world-space AABB. Phase B.1 + perf-regression
    /// follow-up.
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl StaticGraphicPrimitive {
    /// Create a static graphic primitive with an identity transform.
    #[inline]
    pub fn new(document: Arc<GraphicDocument>, bounds: Rect) -> Self {
        Self {
            document,
            bounds,
            transform: Transform2D::IDENTITY,
            fit: GraphicFit::Contain,
            quality: GraphicQuality::Automatic,
            opacity: 1.0,
            tint: None,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the world-space AABB on demand.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Return the world-space bounds (`transform * bounds`).
    #[inline]
    pub fn world_bounds(&self) -> Rect {
        if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        }
    }

    /// Return the cached world-space AABB. Computed on first call,
    /// O(1) field read on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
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

    /// Set opacity.
    #[inline]
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Apply a composite-time tint. The rasterized texture is unchanged, so
    /// the cache hits across tint changes; only the composite uniform varies.
    #[inline]
    pub const fn tint(mut self, tint: Color) -> Self {
        self.tint = Some(tint);
        self
    }

    /// Returns true when the graphic can produce visible output.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.0
            && self.bounds.width() > 0.0
            && self.bounds.height() > 0.0
            && self.document.size().width > 0.0
            && self.document.size().height > 0.0
    }
}

impl PartialEq for StaticGraphicPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.document.id() == other.document.id()
            && self.bounds == other.bounds
            && self.transform == other.transform
            && self.fit == other.fit
            && self.quality == other.quality
            && self.opacity == other.opacity
            && self.tint == other.tint
    }
}
