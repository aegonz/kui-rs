//! Group primitives — clipping, post-process effects, and supersampling
//! policy for small static vector artwork.
//!
//! [`GroupPrimitive`] composes inner [`Primitive`]s under an optional clip
//! rect and an optional [`GroupEffect`] (blur, mask, compositing-group,
//! drawing-group cache, registered shader, etc.). The central
//! [`Primitive`] enum is defined in the parent `primitives` module.
//!
//! [`Primitive`]: super::Primitive

use std::sync::OnceLock;

use crate::layout::{EdgeInsets, Rect, Size};
use crate::render::shader_registry::{ShaderId, ShaderUniforms};

use super::Primitive;

/// Renderer policy for small static vector artwork that benefits from
/// offscreen supersampling.
///
/// Supersampling is a feature-density tool: small icons are starved of
/// physical pixels regardless of display density, so the gate is purely on
/// physical edge length. Live-tessellation + 1 px edge feathering remains the
/// fast path for larger icons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VectorSupersamplingPolicy {
    /// Largest target physical edge that should be supersampled.
    pub max_physical_edge: f32,
    /// Offscreen resolution multiplier used for eligible targets.
    pub factor: f32,
}

impl VectorSupersamplingPolicy {
    /// Default policy for dense logos and small static vector artwork.
    pub const STATIC_ARTWORK: Self = Self {
        max_physical_edge: 48.0,
        factor: 3.0,
    };

    /// Default policy for small UI chrome symbols.
    pub const SMALL_SYMBOLS: Self = Self {
        max_physical_edge: 28.0,
        factor: 3.0,
    };

    /// Select the offscreen factor for the given display scale and logical size.
    #[inline]
    pub fn factor_for(self, scale_factor: f32, logical_size: Size) -> f32 {
        if !scale_factor.is_finite() || scale_factor <= 0.0 {
            return 1.0;
        }
        let physical_edge = logical_size.width.max(logical_size.height) * scale_factor;
        if physical_edge <= self.max_physical_edge && self.factor.is_finite() && self.factor > 1.0 {
            self.factor
        } else {
            1.0
        }
    }
}

/// Optional post-process effect applied to all primitives in a [`GroupPrimitive`].
///
/// The renderer renders effected groups to offscreen scratch textures and
/// composites them back into the main pass at the group's bounds.
#[derive(Debug, Clone, PartialEq)]
pub enum GroupEffect {
    /// Gaussian blur with the given radius in points (clamped to a sane
    /// renderer-side maximum).
    Blur(f32),
    /// Render small static vector artwork into a higher-resolution scratch
    /// texture on low-density displays, then downsample it back into the
    /// main pass.
    VectorSupersample(VectorSupersamplingPolicy),
    /// Flatten the wrapped subtree into an offscreen scratch texture
    /// before compositing back into the main pass — without any
    /// post-process. Used by `.compositing_group()` so transforms and
    /// opacity apply to the composed image rather than to each child
    /// independently (matches SwiftUI `.compositingGroup()` semantics).
    ///
    /// Reuses the blur scratch path with effective radius 0 so the
    /// Gaussian shader degrades to identity (the precomputed weights
    /// sum to ~1 when all taps land on the same texel).
    Composite,
    /// Cached compositing group keyed by `content_hash`. Carries the
    /// same render semantics as [`GroupEffect::Composite`] but the
    /// hash is plumbed through so the renderer can short-circuit
    /// re-tessellation when the inner primitives are byte-identical
    /// to a previously rendered subtree at the same physical size.
    ///
    /// The v1 renderer treats this as a plain compositing group and
    /// re-renders every frame; the LRU scratch-texture cache lands as
    /// part of a future optimisation pass. The contract — same hash =>
    /// same visual output at the same `(physical_width, physical_height)` —
    /// is preserved so callers can rely on it once the cache lands.
    DrawingGroup {
        /// Stable hash of the subtree's effective render output.
        /// Computed from a deterministic structural hash of the
        /// post-build primitive list — see
        /// `RenderContext::with_drawing_group`.
        content_hash: u64,
    },
    /// Mask the wrapped subtree by the alpha channel of a sibling
    /// "mask" subtree. Mirrors SwiftUI `.mask(_:)` and CSS `mask:`.
    ///
    /// The first `mask_primitive_count` primitives in the wrapped
    /// group are the **mask** subtree (sampled for alpha only). The
    /// remaining primitives are the **content** subtree (the shapes
    /// being masked). The renderer composes them by rendering content
    /// to scratch A, mask to scratch B (alpha channel), then
    /// multiplying alphas at composite time.
    ///
    /// v1 renderer note: the renderer falls through to the same path
    /// as [`GroupEffect::Composite`] (mask primitives are skipped at
    /// composite time). The full multiply-by-alpha shader lands as a
    /// future renderer phase. The contract — alpha of pixel `(x, y)`
    /// in the masked output equals `content.alpha * mask.alpha` — is
    /// preserved at the modifier layer so callers can rely on it once
    /// the shader is wired.
    Mask {
        /// Number of leading primitives in the wrapped group that
        /// belong to the mask subtree. Range `0..=primitives.len()`.
        mask_primitive_count: u32,
    },
    /// Apply a user-registered WGSL shader as a post-process effect on
    /// the wrapped subtree. The renderer paints the subtree into a
    /// scratch texture, runs the shader's `fs_effect` over the scratch,
    /// then composites the result back into the main pass.
    ///
    /// The shader must be registered with [`ShaderFlavor::Effect`].
    Shader {
        /// Registered shader id; must have been created with
        /// [`ShaderFlavor::Effect`].
        shader_id: ShaderId,
        /// Uniform values for this effect instance.
        uniforms: ShaderUniforms,
    },
}

impl GroupEffect {
    /// Maximum blur radius (in points). Larger values clamp here. Beyond
    /// 32 px the separable Gaussian's tap count becomes prohibitive; if a
    /// real use case appears, the renderer should switch to downsample-
    /// then-blur.
    pub const MAX_BLUR_RADIUS: f32 = 32.0;

    /// Pixel margin this effect requires around the group's bounds.
    /// Used by the renderer to size the scratch texture correctly so
    /// blur taps near the edges have valid neighbours.
    #[inline]
    pub fn padding(&self) -> f32 {
        match self {
            Self::Blur(radius) => radius.clamp(0.0, Self::MAX_BLUR_RADIUS).ceil(),
            Self::VectorSupersample(_) => 1.0,
            Self::Composite
            | Self::DrawingGroup { .. }
            | Self::Mask { .. }
            | Self::Shader { .. } => 0.0,
        }
    }
}

/// A group of primitives with optional clipping and post-process effects.
#[derive(Debug, Clone, Default)]
pub struct GroupPrimitive {
    /// The primitives in this group.
    pub primitives: Vec<Primitive>,
    /// Optional clip rectangle.
    pub clip: Option<Rect>,
    /// Optional post-process effect applied to the group as a whole.
    pub effect: Option<GroupEffect>,
    /// Lazily-computed world-space AABB (union of children, intersected
    /// with `clip`, outset by the effect's padding). Inner `Option`:
    /// `None` for empty groups or when the clip excludes every child.
    /// `OnceLock` wrapper: computed on first [`Self::cached_aabb`]
    /// query. Phase B.1 + perf-regression follow-up. Excluded from
    /// [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Option<Rect>>,
}

impl PartialEq for GroupPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.primitives == other.primitives
            && self.clip == other.clip
            && self.effect == other.effect
    }
}

impl GroupPrimitive {
    /// Create a new empty group.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a group with primitives.
    #[inline]
    pub fn with_primitives(primitives: Vec<Primitive>) -> Self {
        Self {
            primitives,
            clip: None,
            effect: None,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the union-of-children bounds (intersected with clip,
    /// outset by effect padding) on demand. Called by
    /// [`Self::cached_aabb`] on first query.
    fn compute_aabb(&self) -> Option<Rect> {
        let mut union: Option<Rect> = None;
        for prim in &self.primitives {
            if let Some(child) = prim.bounds() {
                union = Some(match union {
                    Some(existing) => existing.union(&child),
                    None => child,
                });
            }
        }
        // Intersect with the clip rect: anything outside the clip cannot
        // contribute to the visible group bounds.
        if let (Some(rect), Some(clip)) = (union, self.clip) {
            union = rect.intersection(&clip);
        }
        // Effects (e.g. blur) extend the visual bounds beyond the
        // footprint so downstream damage / hit-test / scratch sizing
        // reserve the right region.
        union.map(|rect| match &self.effect {
            Some(effect) => rect.outset(EdgeInsets::all(effect.padding())),
            None => rect,
        })
    }

    /// Return the cached AABB. Computed on first call, O(1) field read
    /// on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Option<Rect> {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Set the clip rectangle.
    #[inline]
    pub fn clip(mut self, rect: Rect) -> Self {
        self.clip = Some(rect);
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Set the post-process effect.
    #[inline]
    pub fn effect(mut self, effect: GroupEffect) -> Self {
        self.effect = Some(effect);
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Add a primitive to the group.
    #[inline]
    pub fn push(&mut self, primitive: Primitive) {
        self.primitives.push(primitive);
        // `push` is a mutating method (not a builder); reset the cache
        // so subsequent `bounds()` calls reflect the new child.
        self.cached_aabb = OnceLock::new();
    }

    /// Check if the group is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.primitives.is_empty()
    }

    /// Get the number of primitives.
    #[inline]
    pub fn len(&self) -> usize {
        self.primitives.len()
    }

    /// Returns true if every pixel this group covers is fully opaque —
    /// safe to render with `Src` blend + depth-write enabled for the
    /// depth-buffer opaque-reject path (Phase B.5).
    ///
    /// Conservative rules:
    /// - A clipped group is never opaque. The clip means pixels
    ///   outside the clip region are transparent; the depth-buffer
    ///   path would still try to depth-write the would-be-clipped
    ///   pixels without the clip's coverage check.
    /// - A group with any [`GroupEffect`] (blur, mask, composite,
    ///   shader, etc.) is never opaque. Effects route through scratch-
    ///   texture composite paths whose blend semantics aren't `Src`.
    /// - Otherwise opaque iff every child reports opaque.
    #[inline]
    pub fn is_opaque(&self) -> bool {
        if self.clip.is_some() || self.effect.is_some() {
            return false;
        }
        // Empty groups have no covered pixels — conservatively
        // not opaque so we don't take the opaque path for nothing.
        // (A `false` answer just routes the group's no-op render
        // through translucent dispatch.)
        if self.primitives.is_empty() {
            return false;
        }
        self.primitives.iter().all(Primitive::is_opaque)
    }
}
