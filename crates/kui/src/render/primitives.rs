//! Render primitives for GPU drawing operations.
//!
//! This module defines the primitive shapes that can be rendered by the GPU.
//! All UI components ultimately produce these primitives for rendering.

use std::sync::Arc;

use crate::layout::{Point, Rect, Transform2D};
use crate::render::shader_registry::{ShaderId, ShaderUniforms};
use crate::style::{Color, Paint, Stroke, TextStyle};

mod groups;
mod hashing;
mod image_and_static;
mod shape_structs;

#[cfg(test)]
mod tests;

pub use groups::{GroupEffect, GroupPrimitive, VectorSupersamplingPolicy};
pub use hashing::structural_hash_primitives;
pub use image_and_static::{ImagePrimitive, StaticGraphicPrimitive};
pub use shape_structs::{
    BackdropBlurPrimitive, CirclePrimitive, FillRule, LinePrimitive, PathCommand, PathPrimitive,
    RectPrimitive, ShaderPrimitive, ShadowPrimitive, TextPrimitive,
};

// Re-imports for the `tests` submodule's `use super::*;` glob, preserving
// the symbol set the original single-file `primitives.rs` had at module
// scope. Production code reaches these symbols through their own
// canonical paths.
#[cfg(test)]
use crate::graphic::{GraphicDocument, GraphicFit, GraphicQuality};
#[cfg(test)]
use crate::image::ImageDocument;
#[cfg(test)]
use crate::layout::{Align2, CornerRadii, Size};
#[cfg(test)]
use crate::style::{DashPattern, Shadow};

/// A render primitive - the basic unit of GPU drawing.
#[derive(Debug, Clone, PartialEq)]
pub enum Primitive {
    /// A rectangle with optional fill, stroke, and rounded corners.
    Rect(RectPrimitive),
    /// A circle or ellipse.
    Circle(CirclePrimitive),
    /// A line segment.
    Line(LinePrimitive),
    /// Text string.
    Text(TextPrimitive),
    /// A path made of line and Bezier curve commands.
    Path(PathPrimitive),
    /// A group of primitives with optional clipping.
    Group(GroupPrimitive),
    /// A box shadow / glow / inset highlight on a rounded rect.
    Shadow(ShadowPrimitive),
    /// A texture-backed static image.
    Image(ImagePrimitive),
    /// A renderer-owned static vector graphic.
    StaticGraphic(StaticGraphicPrimitive),
    /// A backdrop blur over a rounded rect — samples the framebuffer
    /// behind, blurs it, composites in place. The surface that paints
    /// *over* this blur must follow it in emit-order.
    BackdropBlur(BackdropBlurPrimitive),
    /// A region painted by a registered user shader. See
    /// [`ShaderPrimitive`].
    Shader(ShaderPrimitive),
}

pub(crate) trait PrimitiveSource {
    fn as_slice(&self) -> Option<&[Primitive]> {
        None
    }

    fn visit_primitives(&self, visitor: &mut dyn FnMut(&Primitive));
}

impl PrimitiveSource for [Primitive] {
    #[inline]
    fn as_slice(&self) -> Option<&[Primitive]> {
        Some(self)
    }

    #[inline]
    fn visit_primitives(&self, visitor: &mut dyn FnMut(&Primitive)) {
        for primitive in self {
            visitor(primitive);
        }
    }
}

pub(crate) struct PrependedPrimitiveSource<'a, S: PrimitiveSource + ?Sized> {
    prefix: &'a [Primitive],
    rest: &'a S,
}

impl<'a, S: PrimitiveSource + ?Sized> PrependedPrimitiveSource<'a, S> {
    pub(crate) const fn new(prefix: &'a [Primitive], rest: &'a S) -> Self {
        Self { prefix, rest }
    }
}

impl<S: PrimitiveSource + ?Sized> PrimitiveSource for PrependedPrimitiveSource<'_, S> {
    #[inline]
    fn visit_primitives(&self, visitor: &mut dyn FnMut(&Primitive)) {
        self.prefix.visit_primitives(visitor);
        self.rest.visit_primitives(visitor);
    }
}

/// Which side of a primitive's stored transform a new transform composes
/// on. [`Transform2D::then`] applies its ARGUMENT first, so the two
/// directions are `stored.then(new)` (new applies first, in local space)
/// vs `new.then(&stored)` (stored applies first, new wraps it on the
/// parent/world side). The directions only diverge when the stored
/// transform is non-identity and the pair does not commute.
#[derive(Clone, Copy)]
enum ComposeSide {
    /// `stored.then(new)` — the new transform applies first, in the
    /// primitive's local space (historical [`Primitive::transformed`]
    /// behavior).
    Local,
    /// `new.then(&stored)` — the stored transform applies first; the new
    /// transform wraps it as a parent/world-side mapping
    /// ([`Primitive::pre_transformed`]).
    Parent,
}

impl Primitive {
    /// Create a filled rectangle.
    #[inline]
    pub fn filled_rect(bounds: Rect, paint: impl Into<Paint>) -> Self {
        Self::Rect(RectPrimitive::new(bounds).fill(paint))
    }

    /// Create a stroked rectangle.
    #[inline]
    pub fn stroked_rect(bounds: Rect, stroke: Stroke) -> Self {
        Self::Rect(RectPrimitive::new(bounds).stroke(stroke))
    }

    /// Create a filled circle.
    #[inline]
    pub fn filled_circle(center: Point, radius: f32, color: Color) -> Self {
        Self::Circle(CirclePrimitive::circle(center, radius).fill(color))
    }

    /// Create a line.
    #[inline]
    pub fn line(start: Point, end: Point, stroke: Stroke) -> Self {
        Self::Line(LinePrimitive::new(start, end, stroke))
    }

    /// Create a text primitive.
    ///
    /// `content` and `style` are accepted as `impl Into<Arc<…>>` so callers
    /// passing `&str`/`String`/`Arc<str>` and `TextStyle`/`Arc<TextStyle>`
    /// all work; the underlying `TextPrimitive` shares both by Arc.
    #[inline]
    pub fn text(
        content: impl Into<Arc<str>>,
        position: Point,
        style: impl Into<Arc<TextStyle>>,
    ) -> Self {
        Self::Text(TextPrimitive::new(content, position).style(style))
    }

    /// Create a paint-flavor shader primitive.
    #[inline]
    pub fn shader(bounds: Rect, shader_id: ShaderId, uniforms: ShaderUniforms) -> Self {
        Self::Shader(ShaderPrimitive::new(bounds, shader_id, uniforms))
    }

    /// Wrap `primitives` in a group whose post-process effect runs the
    /// registered shader over the captured subtree. The shader must be
    /// registered with [`ShaderFlavor::Effect`].
    #[inline]
    pub fn shader_effect_group(
        primitives: Vec<Primitive>,
        shader_id: ShaderId,
        uniforms: ShaderUniforms,
    ) -> Self {
        Self::Group(
            GroupPrimitive::with_primitives(primitives).effect(GroupEffect::Shader {
                shader_id,
                uniforms,
            }),
        )
    }

    /// Create a group of primitives.
    #[inline]
    pub fn group(primitives: Vec<Primitive>) -> Self {
        Self::Group(GroupPrimitive::with_primitives(primitives))
    }

    /// Create a clipped group.
    #[inline]
    pub fn clipped_group(primitives: Vec<Primitive>, clip: Rect) -> Self {
        Self::Group(GroupPrimitive::with_primitives(primitives).clip(clip))
    }

    /// Create a blurred group.
    #[inline]
    pub fn blur_group(primitives: Vec<Primitive>, radius: f32) -> Self {
        Self::Group(GroupPrimitive::with_primitives(primitives).effect(GroupEffect::Blur(radius)))
    }

    /// Create a static-vector supersampling group.
    #[inline]
    pub fn vector_supersample_group(
        primitives: Vec<Primitive>,
        policy: VectorSupersamplingPolicy,
    ) -> Self {
        Self::Group(
            GroupPrimitive::with_primitives(primitives)
                .effect(GroupEffect::VectorSupersample(policy)),
        )
    }

    /// Create a compositing group: render the wrapped subtree to an
    /// offscreen scratch texture and composite it back into the main
    /// pass. Mirrors SwiftUI `.compositingGroup()` — used when transforms
    /// or opacity should apply to the flattened image rather than
    /// independently to each child.
    #[inline]
    pub fn compositing_group(primitives: Vec<Primitive>) -> Self {
        Self::Group(GroupPrimitive::with_primitives(primitives).effect(GroupEffect::Composite))
    }

    /// Create a cached compositing group. Carries `content_hash` to the
    /// renderer so re-renders of byte-identical subtrees can be served
    /// from a persistent scratch-texture cache (v2). v1 falls through
    /// to the same path as [`Self::compositing_group`].
    #[inline]
    pub fn drawing_group(primitives: Vec<Primitive>, content_hash: u64) -> Self {
        Self::Group(
            GroupPrimitive::with_primitives(primitives)
                .effect(GroupEffect::DrawingGroup { content_hash }),
        )
    }

    /// Create a masked group. The first `mask_primitives.len()`
    /// primitives in the resulting group are the mask subtree; the
    /// remaining primitives are the masked content. Mirrors
    /// SwiftUI `.mask(_:)`.
    #[inline]
    pub fn mask_group(mask_primitives: Vec<Primitive>, content_primitives: Vec<Primitive>) -> Self {
        let mask_primitive_count = u32::try_from(mask_primitives.len()).unwrap_or(u32::MAX);
        let mut all = mask_primitives;
        all.extend(content_primitives);
        Self::Group(
            GroupPrimitive::with_primitives(all).effect(GroupEffect::Mask {
                mask_primitive_count,
            }),
        )
    }

    /// Returns true if every pixel this primitive paints is fully
    /// opaque — the precondition for the depth-buffer opaque-reject
    /// path (Phase B.5).
    ///
    /// Conservative classifier. A `true` result must guarantee that no
    /// pixel inside the primitive's footprint will be even partly
    /// transparent at composite time (no alpha < 255, no SDF coverage
    /// at the edge, no atlas-sampled alpha). False negatives are
    /// fine — they cost a missed early-Z reject. False positives are
    /// correctness bugs.
    ///
    /// Per-variant rules:
    /// - [`Self::Rect`]: solid color fill with α=255, no stroke or
    ///   stroke α=255, corner_radius == 0. See
    ///   [`RectPrimitive::is_opaque`].
    /// - [`Self::Circle`], [`Self::Line`]: never opaque — produce SDF
    ///   / LineAA coverage gradients at the edge.
    /// - [`Self::Text`]: never opaque — glyph-atlas alpha.
    /// - [`Self::Path`]: never opaque — PathAA coverage gradient.
    /// - [`Self::Shadow`]: never opaque — Gaussian falloff.
    /// - [`Self::Image`]: opaque iff the texture has no alpha channel
    ///   and tint α=255, no rounded corners. Today
    ///   [`ImagePrimitive::is_opaque`] is conservative-false because
    ///   `ImageDocument` doesn't track an `has_alpha_channel` flag.
    /// - [`Self::StaticGraphic`]: never opaque — vector AA.
    /// - [`Self::BackdropBlur`]: never opaque — samples the backdrop.
    /// - [`Self::Shader`]: never opaque — user fragment shader output
    ///   is opaque to this classifier.
    /// - [`Self::Group`]: opaque iff no clip, no effect, every child
    ///   opaque. See [`GroupPrimitive::is_opaque`].
    #[inline]
    pub fn is_opaque(&self) -> bool {
        match self {
            Self::Rect(r) => r.is_opaque(),
            Self::Image(i) => i.is_opaque(),
            Self::Group(g) => g.is_opaque(),
            Self::Circle(_)
            | Self::Line(_)
            | Self::Text(_)
            | Self::Path(_)
            | Self::Shadow(_)
            | Self::StaticGraphic(_)
            | Self::BackdropBlur(_)
            | Self::Shader(_) => false,
        }
    }

    /// Get the approximate bounds of this primitive (world-space AABB
    /// including stroke insets and any blur/spread padding).
    ///
    /// Phase B.1 cached the AABB in a `cached_aabb` field populated
    /// eagerly in each variant's constructor. The perf-regression
    /// follow-up made that cache lazy (computed on first
    /// [`Self::bounds`] / `cached_aabb` query, then reused). Text
    /// remains `None` because its measured size depends on a runtime
    /// text measurer; Path falls through to `world_bounds()` (a
    /// cache-migration follow-up).
    pub fn bounds(&self) -> Option<Rect> {
        match self {
            Self::Rect(r) => Some(r.cached_aabb()),
            Self::Circle(c) => Some(c.cached_aabb()),
            Self::Line(l) => Some(l.cached_aabb()),
            Self::Text(_) => None, // Would need text measurement
            Self::Path(p) => p.world_bounds(),
            Self::Group(g) => g.cached_aabb(),
            Self::Shadow(s) => Some(s.cached_aabb()),
            Self::Image(image) => Some(image.cached_aabb()),
            Self::StaticGraphic(graphic) => Some(graphic.cached_aabb()),
            Self::BackdropBlur(b) => Some(b.cached_aabb()),
            Self::Shader(s) => Some(s.cached_aabb()),
        }
    }

    /// Return a transformed copy of this primitive, composing `transform`
    /// on the LOCAL side of any stored transform: the result maps a point
    /// through `transform` first, then through the primitive's existing
    /// transform (`stored.then(transform)` under [`Transform2D::then`]'s
    /// argument-first convention). For primitives whose stored transform
    /// is identity — the common case at emit time — this is
    /// indistinguishable from [`Self::pre_transformed`].
    pub fn transformed(&self, transform: &Transform2D) -> Self {
        self.transformed_on(transform, ComposeSide::Local)
    }

    /// Return a transformed copy of this primitive, composing `transform`
    /// on the PARENT (world) side: the primitive's existing transform
    /// applies first, then `transform` (`transform.then(&stored)`). This
    /// is the fold direction a parent needs when flattening
    /// already-transformed children (audit J10, [`super::Scene`]): the
    /// outer transform must wrap the inner one, not slot underneath it.
    pub fn pre_transformed(&self, transform: &Transform2D) -> Self {
        self.transformed_on(transform, ComposeSide::Parent)
    }

    /// Shared body of [`Self::transformed`] / [`Self::pre_transformed`].
    ///
    /// `side` only affects variants that carry a stored transform.
    /// Directly-mapped geometry (circle centers/radii, group clips,
    /// stroke widths via `transform.scale_factor()`) has no stored frame
    /// to compose against, so it is side-agnostic.
    #[allow(clippy::too_many_lines)] // one variant per arm.
    fn transformed_on(&self, transform: &Transform2D, side: ComposeSide) -> Self {
        let compose = |stored: &Transform2D| match side {
            ComposeSide::Local => stored.then(transform),
            ComposeSide::Parent => transform.then(stored),
        };
        match self {
            Self::Rect(rect) => {
                let mut new = RectPrimitive::new(rect.bounds)
                    .transform(compose(&rect.transform))
                    .corner_radii(rect.corner_radii);
                if let Some(fill) = &rect.fill {
                    new = new.fill(fill.clone());
                }
                if let Some(stroke) = rect.stroke {
                    new = new.stroke(stroke.scaled_width(transform.scale_factor()));
                }
                Self::Rect(new)
            }
            Self::Circle(circle) => {
                let scale = transform.scale_factor();
                let mut new = CirclePrimitive::ellipse(
                    transform.transform_point(circle.center),
                    circle.radius_x * scale,
                    circle.radius_y * scale,
                );
                if let Some(fill) = circle.fill {
                    new = new.fill(fill);
                }
                if let Some(stroke) = circle.stroke {
                    new = new.stroke(stroke.scaled_width(scale));
                }
                Self::Circle(new)
            }
            Self::Line(line) => {
                let mut new = LinePrimitive::new(
                    line.start,
                    line.end,
                    line.stroke.scaled_width(transform.scale_factor()),
                )
                .transform(compose(&line.transform));
                if let Some(dash) = line.dash {
                    new = new.with_dash(dash);
                }
                Self::Line(new)
            }
            Self::Text(text) => Self::Text(TextPrimitive {
                content: Arc::clone(&text.content),
                position: text.position,
                transform: compose(&text.transform),
                style: Arc::clone(&text.style),
                max_width: text.max_width,
                bounds_height: text.bounds_height,
            }),
            Self::Path(path) => Self::Path(PathPrimitive {
                commands: path.commands.clone(),
                transform: compose(&path.transform),
                fill_rule: path.fill_rule,
                fill: path.fill,
                stroke: path
                    .stroke
                    .map(|stroke| stroke.scaled_width(transform.scale_factor())),
            }),
            Self::Group(group) => {
                let primitives = group
                    .primitives
                    .iter()
                    .map(|primitive| primitive.transformed_on(transform, side))
                    .collect();
                let mut new = GroupPrimitive::with_primitives(primitives);
                if let Some(clip) = group.clip {
                    new = new.clip(transform.transform_rect(clip));
                }
                if let Some(effect) = &group.effect {
                    // Scale the blur radius by the transform's scale so a
                    // blur defined in points stays perceptually consistent
                    // under a parent scale-up/scale-down.
                    let mapped = match effect {
                        GroupEffect::Blur(radius) => {
                            GroupEffect::Blur(radius * transform.scale_factor())
                        }
                        GroupEffect::VectorSupersample(policy) => {
                            GroupEffect::VectorSupersample(*policy)
                        }
                        GroupEffect::Composite => GroupEffect::Composite,
                        GroupEffect::DrawingGroup { content_hash } => GroupEffect::DrawingGroup {
                            content_hash: *content_hash,
                        },
                        GroupEffect::Mask {
                            mask_primitive_count,
                        } => GroupEffect::Mask {
                            mask_primitive_count: *mask_primitive_count,
                        },
                        GroupEffect::Shader {
                            shader_id,
                            uniforms,
                        } => GroupEffect::Shader {
                            shader_id: *shader_id,
                            uniforms: uniforms.clone(),
                        },
                    };
                    new = new.effect(mapped);
                }
                Self::Group(new)
            }
            Self::Shadow(s) => {
                let scale = transform.scale_factor();
                Self::Shadow(
                    ShadowPrimitive::new(s.bounds, s.corner_radii, s.shadow.scaled(scale))
                        .transform(compose(&s.transform)),
                )
            }
            Self::Image(image) => {
                let mut new = ImagePrimitive::new(Arc::clone(&image.document), image.bounds)
                    .transform(compose(&image.transform))
                    .opacity(image.opacity)
                    .sampling(image.sampling);
                if let Some(src) = image.source_rect {
                    new = new.source_rect(src);
                }
                Self::Image(new)
            }
            Self::StaticGraphic(graphic) => {
                let mut new =
                    StaticGraphicPrimitive::new(Arc::clone(&graphic.document), graphic.bounds)
                        .transform(compose(&graphic.transform))
                        .fit(graphic.fit)
                        .quality(graphic.quality)
                        .opacity(graphic.opacity);
                if let Some(tint) = graphic.tint {
                    new = new.tint(tint);
                }
                Self::StaticGraphic(new)
            }
            Self::BackdropBlur(b) => Self::BackdropBlur(
                BackdropBlurPrimitive::new(
                    b.bounds,
                    b.corner_radii,
                    (b.radius * transform.scale_factor()).clamp(0.0, GroupEffect::MAX_BLUR_RADIUS),
                )
                .transform(compose(&b.transform)),
            ),
            Self::Shader(s) => Self::Shader(
                // Uniforms are opaque to the renderer's transform —
                // schema designers must bake scale-awareness into their
                // own uniforms if needed.
                ShaderPrimitive::new(s.bounds, s.shader_id, s.uniforms.clone())
                    .transform(compose(&s.transform)),
            ),
        }
    }

    /// Multiply all visible color alpha channels by `opacity`.
    pub fn multiply_opacity(&mut self, opacity: f32) {
        let opacity = opacity.clamp(0.0, 1.0);
        match self {
            Self::Rect(rect) => {
                rect.fill = rect.fill.as_ref().map(|p| p.with_alpha_factor(opacity));
                rect.stroke = rect.stroke.map(|stroke| Stroke {
                    color: stroke.color.with_alpha_factor(opacity),
                    ..stroke
                });
            }
            Self::Circle(circle) => {
                circle.fill = circle.fill.map(|color| color.with_alpha_factor(opacity));
                circle.stroke = circle.stroke.map(|stroke| Stroke {
                    color: stroke.color.with_alpha_factor(opacity),
                    ..stroke
                });
            }
            Self::Line(line) => {
                line.stroke = Stroke {
                    color: line.stroke.color.with_alpha_factor(opacity),
                    ..line.stroke
                };
            }
            Self::Text(text) => {
                let new_color = text.style.color.with_alpha_factor(opacity);
                Arc::make_mut(&mut text.style).color = new_color;
            }
            Self::Path(path) => {
                path.fill = path.fill.map(|color| color.with_alpha_factor(opacity));
                path.stroke = path.stroke.map(|stroke| Stroke {
                    color: stroke.color.with_alpha_factor(opacity),
                    ..stroke
                });
            }
            Self::Group(group) => {
                for primitive in &mut group.primitives {
                    primitive.multiply_opacity(opacity);
                }
            }
            Self::Shadow(s) => {
                s.shadow = s.shadow.multiply_alpha(opacity);
            }
            Self::Image(image) => {
                image.opacity *= opacity;
            }
            Self::StaticGraphic(graphic) => {
                graphic.opacity *= opacity;
            }
            Self::BackdropBlur(_) => {
                // Backdrop blur has no fill of its own; opacity has no
                // effect on the sampled framebuffer behind it.
            }
            Self::Shader(_) => {
                // Paint-flavor shader output is opaque to opacity here.
                // Consumers that want to fade a shader paint should wrap
                // it in a `.compositing_group().opacity(α)` so the
                // shader output is flattened first and then alpha-
                // blended at composite time.
            }
        }
    }

    /// Recolor the foreground "ink" of this primitive to `color`, preserving
    /// each affected channel's existing alpha.
    ///
    /// Mirrors the traversal of [`Self::multiply_opacity`], but sets an
    /// absolute RGB instead of scaling alpha. Solid fills, text, line/shape
    /// strokes, and monochrome graphic tints are recolored; gradient fills,
    /// shadows, images, backdrop blurs, and shader paints are left untouched
    /// (their color is not a single foreground ink). Used by
    /// [`crate::render::RenderContext::override_content_color_from`].
    pub fn override_content_color(&mut self, color: Color) {
        // Replace a solid paint's RGB while keeping its alpha; leave
        // gradients alone (no single ink color to swap).
        let recolor_paint = |paint: &Paint| -> Paint {
            match paint {
                Paint::Solid(prev) => Paint::Solid(color.with_alpha(prev.a)),
                other => other.clone(),
            }
        };
        let recolor_stroke = |stroke: Stroke| -> Stroke {
            Stroke {
                color: color.with_alpha(stroke.color.a),
                ..stroke
            }
        };
        match self {
            Self::Rect(rect) => {
                rect.fill = rect.fill.as_ref().map(&recolor_paint);
                rect.stroke = rect.stroke.map(recolor_stroke);
            }
            Self::Circle(circle) => {
                circle.fill = circle.fill.map(|c| color.with_alpha(c.a));
                circle.stroke = circle.stroke.map(recolor_stroke);
            }
            Self::Line(line) => {
                line.stroke = recolor_stroke(line.stroke);
            }
            Self::Text(text) => {
                let new_color = color.with_alpha(text.style.color.a);
                Arc::make_mut(&mut text.style).color = new_color;
            }
            Self::Path(path) => {
                path.fill = path.fill.map(|c| color.with_alpha(c.a));
                path.stroke = path.stroke.map(recolor_stroke);
            }
            Self::Group(group) => {
                for primitive in &mut group.primitives {
                    primitive.override_content_color(color);
                }
            }
            Self::StaticGraphic(graphic) => {
                // Only monochrome (already-tinted) graphics carry a single
                // ink color; recolor it, preserving the tint's alpha.
                if let Some(tint) = graphic.tint {
                    graphic.tint = Some(color.with_alpha(tint.a));
                }
            }
            Self::Shadow(_) | Self::Image(_) | Self::BackdropBlur(_) | Self::Shader(_) => {
                // No single foreground ink to override.
            }
        }
    }
}

impl From<ShadowPrimitive> for Primitive {
    #[inline]
    fn from(s: ShadowPrimitive) -> Self {
        Self::Shadow(s)
    }
}

impl From<BackdropBlurPrimitive> for Primitive {
    #[inline]
    fn from(b: BackdropBlurPrimitive) -> Self {
        Self::BackdropBlur(b)
    }
}

impl From<ImagePrimitive> for Primitive {
    #[inline]
    fn from(i: ImagePrimitive) -> Self {
        Self::Image(i)
    }
}

impl From<StaticGraphicPrimitive> for Primitive {
    #[inline]
    fn from(g: StaticGraphicPrimitive) -> Self {
        Self::StaticGraphic(g)
    }
}

impl From<RectPrimitive> for Primitive {
    #[inline]
    fn from(r: RectPrimitive) -> Self {
        Self::Rect(r)
    }
}

impl From<CirclePrimitive> for Primitive {
    #[inline]
    fn from(c: CirclePrimitive) -> Self {
        Self::Circle(c)
    }
}

impl From<LinePrimitive> for Primitive {
    #[inline]
    fn from(l: LinePrimitive) -> Self {
        Self::Line(l)
    }
}

impl From<TextPrimitive> for Primitive {
    #[inline]
    fn from(t: TextPrimitive) -> Self {
        Self::Text(t)
    }
}

impl From<PathPrimitive> for Primitive {
    #[inline]
    fn from(p: PathPrimitive) -> Self {
        Self::Path(p)
    }
}

impl From<GroupPrimitive> for Primitive {
    #[inline]
    fn from(g: GroupPrimitive) -> Self {
        Self::Group(g)
    }
}

impl From<ShaderPrimitive> for Primitive {
    #[inline]
    fn from(s: ShaderPrimitive) -> Self {
        Self::Shader(s)
    }
}

#[cfg(test)]
mod bounds_cache_tests {
    //! Phase B.1: every variant that has a deterministic AABB caches it
    //! at construction; `Primitive::bounds()` reads the cached field
    //! instead of recomputing per call.
    //!
    //! These tests don't observe "field reads vs recomputes" directly —
    //! that's the whole point of a cache, the public API stays
    //! unchanged. Instead we pin the exact returned bounds (stroke-
    //! inflated where applicable) so future refactors that accidentally
    //! drop the inflation surface immediately.
    use super::*;
    use crate::image::ImageDocument;
    use crate::layout::{CornerRadii, EdgeInsets, Transform2D};
    use crate::style::{Color, Shadow, Stroke};

    #[test]
    fn rect_bounds_includes_half_stroke_outset() {
        let rect = Rect::from_xywh(10.0, 20.0, 100.0, 200.0);
        let prim = Primitive::Rect(
            RectPrimitive::new(rect)
                .fill(Color::WHITE)
                .stroke(Stroke::new(Color::BLACK, 2.0)),
        );
        // Stroke width = 2 → half-stroke = 1 on each side.
        let expected = Rect::from_xywh(9.0, 19.0, 102.0, 202.0);
        assert_eq!(prim.bounds(), Some(expected));
        // Stable across repeated calls (the contract of a cache).
        assert_eq!(prim.bounds(), Some(expected));
    }

    #[test]
    fn rect_bounds_no_stroke_matches_rect() {
        let rect = Rect::from_xywh(5.0, 7.0, 50.0, 60.0);
        let prim = Primitive::Rect(RectPrimitive::new(rect).fill(Color::RED));
        assert_eq!(prim.bounds(), Some(rect));
    }

    #[test]
    fn circle_bounds_includes_half_stroke_outset() {
        let circle = CirclePrimitive::circle(Point::new(50.0, 50.0), 20.0)
            .stroke(Stroke::new(Color::BLACK, 4.0));
        let prim = Primitive::Circle(circle);
        // Center (50, 50), radius 20 → AABB (30, 30, 40, 40), inflated by 2.
        let expected = Rect::from_xywh(28.0, 28.0, 44.0, 44.0);
        assert_eq!(prim.bounds(), Some(expected));
    }

    #[test]
    fn line_bounds_includes_half_stroke_outset() {
        let stroke = Stroke::new(Color::BLACK, 6.0);
        let line = LinePrimitive::new(Point::new(0.0, 0.0), Point::new(10.0, 20.0), stroke);
        let prim = Primitive::Line(line);
        // Segment AABB (0,0)-(10,20) inflated by 3.
        let expected = Rect::from_xywh(-3.0, -3.0, 16.0, 26.0);
        assert_eq!(prim.bounds(), Some(expected));
    }

    #[test]
    fn shadow_bounds_includes_blur_and_spread() {
        let rect = Rect::from_xywh(10.0, 10.0, 50.0, 50.0);
        let shadow = Shadow {
            offset_x: 0.0,
            offset_y: 0.0,
            blur_radius: 8.0,
            spread_radius: 2.0,
            color: Color::BLACK,
            inset: false,
        };
        let prim = Primitive::Shadow(ShadowPrimitive::new(rect, CornerRadii::ZERO, shadow));
        // outset by blur + spread = 10 on every side.
        let expected = rect.outset(EdgeInsets::all(10.0));
        assert_eq!(prim.bounds(), Some(expected));
    }

    #[test]
    fn image_bounds_equals_rect_at_identity() {
        let doc = Arc::new(ImageDocument::from_bytes(8, 8, 1.0, vec![255; 8 * 8 * 4]).unwrap());
        let bounds = Rect::from_xywh(1.0, 2.0, 30.0, 40.0);
        let prim = Primitive::Image(ImagePrimitive::new(doc, bounds));
        assert_eq!(prim.bounds(), Some(bounds));
    }

    #[test]
    fn static_graphic_bounds_equals_rect_at_identity() {
        let doc = Arc::new(
            crate::graphic::GraphicDocument::from_svg(
                r##"<svg width="16" height="16" viewBox="0 0 16 16"><path d="M0 0H16V16H0Z" fill="#fff"/></svg>"##,
                crate::graphic::GraphicIntent::Logo,
            )
            .unwrap(),
        );
        let bounds = Rect::from_xywh(3.0, 4.0, 32.0, 32.0);
        let prim = Primitive::StaticGraphic(StaticGraphicPrimitive::new(doc, bounds));
        assert_eq!(prim.bounds(), Some(bounds));
    }

    #[test]
    fn backdrop_blur_bounds_equals_rect_at_identity() {
        let rect = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let prim =
            Primitive::BackdropBlur(BackdropBlurPrimitive::new(rect, CornerRadii::ZERO, 8.0));
        assert_eq!(prim.bounds(), Some(rect));
    }

    #[test]
    fn group_bounds_is_union_of_children() {
        let a = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let b = Rect::from_xywh(50.0, 50.0, 10.0, 10.0);
        let prim = Primitive::Group(GroupPrimitive::with_primitives(vec![
            Primitive::Rect(RectPrimitive::new(a).fill(Color::RED)),
            Primitive::Rect(RectPrimitive::new(b).fill(Color::BLUE)),
        ]));
        let expected = a.union(&b);
        assert_eq!(prim.bounds(), Some(expected));
    }

    #[test]
    fn group_bounds_with_clip_intersects_with_clip_rect() {
        let big = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
        let clip = Rect::from_xywh(10.0, 10.0, 20.0, 20.0);
        let prim = Primitive::Group(
            GroupPrimitive::with_primitives(vec![Primitive::Rect(
                RectPrimitive::new(big).fill(Color::RED),
            )])
            .clip(clip),
        );
        // Children union is `big`; intersected with clip yields the clip rect.
        assert_eq!(prim.bounds(), Some(clip));
    }

    #[test]
    fn empty_group_has_no_bounds() {
        let prim = Primitive::Group(GroupPrimitive::with_primitives(vec![]));
        assert_eq!(prim.bounds(), None);
    }

    #[test]
    fn rect_bounds_under_transform_uses_transformed_aabb() {
        let local = Rect::from_xywh(0.0, 0.0, 10.0, 10.0);
        let translate = Transform2D::from_translation(Point::new(100.0, 200.0));
        let prim = Primitive::Rect(RectPrimitive::new(local).transform(translate));
        let expected = Rect::from_xywh(100.0, 200.0, 10.0, 10.0);
        assert_eq!(prim.bounds(), Some(expected));
    }
}
