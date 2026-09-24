//! Shape primitive structs that live below the central [`Primitive`] enum.
//!
//! Rect, circle/ellipse, line, text, path, shadow, backdrop-blur, and
//! shader paint primitives. Each is a plain data struct with a small
//! builder-style impl block. The central [`Primitive`] enum and its
//! dispatch impls live in the parent `primitives` module.
//!
//! [`Primitive`]: super::Primitive

use std::sync::{Arc, OnceLock};

use crate::layout::{Align2, CornerRadii, EdgeInsets, Point, Rect, Size, Transform2D};
use crate::render::shader_registry::{ShaderId, ShaderUniforms};
use crate::style::{Color, DashPattern, Paint, Shadow, Stroke, TextStyle};

use super::GroupEffect;

/// Half-width outset applied by a stroke (or 0 if the stroke is
/// `None`/invisible).
#[inline]
fn stroke_half_width(stroke: Option<&Stroke>) -> f32 {
    stroke
        .filter(|s| !s.is_none())
        .map_or(0.0, |s| s.width.max(0.0) / 2.0)
}

/// A filled and/or stroked rectangle.
///
/// `bounds` is stored in the rect's *local* coordinate space; `transform`
/// carries the cumulative transform from local to world space at emit time.
/// Tessellation and damage compute the world rect on demand via
/// `transform.transform_rect(bounds)`. Default `transform` is identity, so
/// callers that build a `RectPrimitive` directly continue to behave as if
/// `bounds` were world-space (the historical contract).
#[derive(Debug, Clone)]
pub struct RectPrimitive {
    /// The rectangle bounds in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Fill paint (None = no fill).
    pub fill: Option<Paint>,
    /// Stroke style (None = no stroke).
    pub stroke: Option<Stroke>,
    /// Corner radii for rounded corners.
    pub corner_radii: CornerRadii,
    /// Lazily-computed world-space AABB including the half-stroke outset
    /// (Phase B.1, lazy in the perf-regression follow-up). Read via
    /// [`Self::cached_aabb`] / [`Primitive::bounds`]. Computed on first
    /// query (the damage tracker queries every live primitive every
    /// frame, so the first-frame cost matches a recompute-on-query
    /// renderer; subsequent damage queries are O(1) field reads).
    /// Builders that mutate `bounds`/`transform`/`stroke` reset the cell
    /// so the next query recomputes.
    ///
    /// Excluded from [`PartialEq`] (manual impl) because the cell's
    /// fill state is observer state — two otherwise-equal primitives
    /// must compare equal regardless of whether either has been
    /// queried.
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for RectPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.transform == other.transform
            && self.fill == other.fill
            && self.stroke == other.stroke
            && self.corner_radii == other.corner_radii
    }
}

impl RectPrimitive {
    /// Create a new rectangle primitive with an identity transform.
    #[inline]
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            transform: Transform2D::IDENTITY,
            fill: None,
            stroke: None,
            corner_radii: CornerRadii::ZERO,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the world-space stroke-inflated AABB on demand. The
    /// `cached_aabb` cell is populated on first query and read back on
    /// subsequent queries.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        let world = if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        };
        let half = stroke_half_width(self.stroke.as_ref());
        if half > 0.0 {
            world.outset(EdgeInsets::all(half))
        } else {
            world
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

    /// Return the cached world-space stroke-inflated AABB. Computed on
    /// first call, O(1) field read on subsequent calls. Builders that
    /// mutate `transform` / `stroke` reset the cell.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Set the fill paint (accepts `Color`, `Paint`, or anything `Into<Paint>`).
    #[inline]
    pub fn fill(mut self, paint: impl Into<Paint>) -> Self {
        // Fill doesn't affect bounds, no cache reset needed.
        self.fill = Some(paint.into());
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Set uniform corner radius.
    #[inline]
    pub fn corner_radius(mut self, radius: f32) -> Self {
        // Corner radii don't change the AABB envelope.
        self.corner_radii = CornerRadii::all(radius);
        self
    }

    /// Set per-corner radii.
    #[inline]
    pub fn corner_radii(mut self, radii: CornerRadii) -> Self {
        self.corner_radii = radii;
        self
    }

    /// Check if this primitive has any visible rendering.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.fill.as_ref().is_some_and(|p| !p.is_transparent())
            || self.stroke.is_some_and(|s| !s.is_none())
    }

    /// Returns true if every pixel this rect covers is fully opaque —
    /// safe to render with `Src` blend + depth-write enabled for the
    /// depth-buffer opaque-reject path (Phase B.5).
    ///
    /// Conservative: a `true` result must guarantee opacity. False
    /// negatives are fine (just miss an early-Z opportunity); false
    /// positives are correctness bugs.
    ///
    /// Rules:
    /// - The fill must be a solid color (gradients are conservatively
    ///   non-opaque — a single transparent stop would break the
    ///   invariant).
    /// - The fill's alpha must be 255.
    /// - If a stroke is present, its color's alpha must be 255 (the
    ///   stroke participates in coverage at the edge).
    /// - Corner radius must be zero (rounded corners use SDF coverage
    ///   at the edge).
    #[inline]
    pub fn is_opaque(&self) -> bool {
        let fill_opaque = match &self.fill {
            Some(Paint::Solid(c)) => c.a == 255,
            // Gradients may include transparent stops; conservatively
            // not opaque.
            Some(_) => false,
            None => false,
        };
        let stroke_opaque = self.stroke.as_ref().is_none_or(|s| s.color.a == 255);
        fill_opaque && stroke_opaque && self.corner_radii.is_zero()
    }
}

/// A filled and/or stroked circle or ellipse.
#[derive(Debug, Clone)]
pub struct CirclePrimitive {
    /// Center point.
    pub center: Point,
    /// Horizontal radius.
    pub radius_x: f32,
    /// Vertical radius (same as radius_x for a circle).
    pub radius_y: f32,
    /// Fill color (None = no fill).
    pub fill: Option<Color>,
    /// Stroke style (None = no stroke).
    pub stroke: Option<Stroke>,
    /// Lazily-computed AABB including the half-stroke outset (Phase B.1
    /// + perf-regression follow-up). Excluded from [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for CirclePrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.center == other.center
            && self.radius_x == other.radius_x
            && self.radius_y == other.radius_y
            && self.fill == other.fill
            && self.stroke == other.stroke
    }
}

impl CirclePrimitive {
    /// Create a circle.
    #[inline]
    pub fn circle(center: Point, radius: f32) -> Self {
        Self {
            center,
            radius_x: radius,
            radius_y: radius,
            fill: None,
            stroke: None,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Create an ellipse.
    #[inline]
    pub fn ellipse(center: Point, radius_x: f32, radius_y: f32) -> Self {
        Self {
            center,
            radius_x,
            radius_y,
            fill: None,
            stroke: None,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the stroke-inflated AABB on demand.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        let core = Rect::from_center(
            self.center,
            Size::new(self.radius_x * 2.0, self.radius_y * 2.0),
        );
        let half = stroke_half_width(self.stroke.as_ref());
        if half > 0.0 {
            core.outset(EdgeInsets::all(half))
        } else {
            core
        }
    }

    /// Set the fill color.
    #[inline]
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Get the bounding rect of this circle/ellipse (without stroke outset).
    #[inline]
    pub fn bounds(&self) -> Rect {
        Rect::from_center(
            self.center,
            Size::new(self.radius_x * 2.0, self.radius_y * 2.0),
        )
    }

    /// Return the cached stroke-inflated AABB. Computed on first call,
    /// O(1) field read on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Check if this primitive has any visible rendering.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.fill.is_some_and(|c| !c.is_transparent()) || self.stroke.is_some_and(|s| !s.is_none())
    }
}

/// A line segment.
///
/// `start` and `end` are stored in the line's *local* coordinate space;
/// `transform` carries the cumulative transform from local to world space at
/// emit time. Tessellation and damage compute world endpoints on demand via
/// `world_start()` / `world_end()`. Default `transform` is identity, so
/// callers that build a `LinePrimitive` directly continue to behave as if
/// `start` / `end` were world-space (the historical contract).
#[derive(Debug, Clone)]
pub struct LinePrimitive {
    /// Start point in local space.
    pub start: Point,
    /// End point in local space.
    pub end: Point,
    /// Transform from local space into world space.
    pub transform: Transform2D,
    /// Stroke style.
    pub stroke: Stroke,
    /// Optional dash pattern (None = solid line).
    pub dash: Option<DashPattern>,
    /// Lazily-computed world-space AABB including the half-stroke
    /// outset (Phase B.1 + perf-regression follow-up). Excluded from
    /// [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for LinePrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.start == other.start
            && self.end == other.end
            && self.transform == other.transform
            && self.stroke == other.stroke
            && self.dash == other.dash
    }
}

impl LinePrimitive {
    /// Create a solid line with an identity transform.
    #[inline]
    pub fn new(start: Point, end: Point, stroke: Stroke) -> Self {
        Self {
            start,
            end,
            transform: Transform2D::IDENTITY,
            stroke,
            dash: None,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Create a dashed line with an identity transform.
    #[inline]
    pub fn dashed(start: Point, end: Point, stroke: Stroke, dash: DashPattern) -> Self {
        Self {
            start,
            end,
            transform: Transform2D::IDENTITY,
            stroke,
            dash: Some(dash),
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the stroke-inflated world-space AABB on demand.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        let core = Rect::from_points(self.world_start(), self.world_end());
        let half = stroke_half_width(Some(&self.stroke));
        if half > 0.0 {
            core.outset(EdgeInsets::all(half))
        } else {
            core
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Return the world-space start point (`transform * start`).
    #[inline]
    pub fn world_start(&self) -> Point {
        if self.transform.is_identity() {
            self.start
        } else {
            self.transform.transform_point(self.start)
        }
    }

    /// Return the world-space end point (`transform * end`).
    #[inline]
    pub fn world_end(&self) -> Point {
        if self.transform.is_identity() {
            self.end
        } else {
            self.transform.transform_point(self.end)
        }
    }

    /// Return the cached stroke-inflated world-space AABB. Computed on
    /// first call, O(1) field read on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Set the dash pattern.
    #[inline]
    pub fn with_dash(mut self, dash: DashPattern) -> Self {
        self.dash = Some(dash);
        self
    }

    /// Get the length of the line in local space.
    #[inline]
    pub fn length(&self) -> f32 {
        self.start.distance(self.end)
    }

    /// Check if this line is visible.
    #[inline]
    pub fn is_visible(&self) -> bool {
        !self.stroke.is_none() && self.length() > 0.0
    }
}

/// A text string to render.
///
/// `position`, `style.font_size`, `style.letter_spacing`, `max_width`, and
/// `bounds_height` are stored in local coordinates / point sizes; `transform`
/// carries the cumulative local→world mapping at emit time. The tessellator
/// and damage tracker resolve world coordinates and physical metrics on
/// demand by combining the per-primitive transform with the device
/// `scale_factor`. Default `transform` is identity (ADR-003 / C1 Phase 5).
///
/// `content` and `style` are reference-counted so repeat callers
/// (axis ticks, scrub labels, status text) avoid per-frame `String`
/// reallocation and the deep `TextStyle::clone` cost (sub-ms-followup
/// task A.2.4). A minimal fresh-`&str` caller still pays one
/// `Arc::from(&str)` per call; an emitter-side `&str → Arc<str>` LRU
/// dedupe is a documented follow-up.
#[derive(Debug, Clone, PartialEq)]
pub struct TextPrimitive {
    /// The text content. Stored as `Arc<str>` so repeat callers can
    /// share the underlying buffer via `Arc::clone` (heap-free) instead
    /// of allocating a fresh `String` per frame.
    pub content: Arc<str>,
    /// Position in local space (interpretation depends on alignment).
    pub position: Point,
    /// Transform from local space into world space.
    pub transform: Transform2D,
    /// Text style. `font_size` / `letter_spacing` are in local CSS points;
    /// the tessellator multiplies them by `transform.scale_factor() * device_scale`.
    /// Stored as `Arc<TextStyle>` so repeat callers share the style by
    /// refcount rather than deep-cloning the inner `font_family: Option<String>`.
    pub style: Arc<TextStyle>,
    /// Maximum width for wrapping in local CSS points (None = no limit).
    pub max_width: Option<f32>,
    /// Bounds height for vertical alignment in local CSS points (None = use text height).
    pub bounds_height: Option<f32>,
}

impl TextPrimitive {
    /// Create a new text primitive with an identity transform.
    ///
    /// `content` accepts anything convertible into `Arc<str>` —
    /// `&str` (pays one `Arc::from`), `String` (one move into Arc), or
    /// an already-shared `Arc<str>` (zero-alloc refcount bump).
    ///
    /// The default style is a process-shared `Arc<TextStyle>` (refcount
    /// bump, no allocation): the dominant caller pattern
    /// `TextPrimitive::new(..).style(..)` immediately replaces it, so
    /// allocating a fresh default per call was pure waste — one
    /// alloc/dealloc pair per text emit, caught by the live alloc guard
    /// (audit E7). Callers that instead mutate the default through the
    /// builder methods pay the same single allocation as before via
    /// `Arc::make_mut`'s copy-on-write (the default has no
    /// `font_family` String to deep-clone).
    #[inline]
    pub fn new(content: impl Into<Arc<str>>, position: Point) -> Self {
        static DEFAULT_STYLE: std::sync::LazyLock<Arc<TextStyle>> =
            std::sync::LazyLock::new(|| Arc::new(TextStyle::default()));
        Self {
            content: content.into(),
            position,
            transform: Transform2D::IDENTITY,
            style: Arc::clone(&DEFAULT_STYLE),
            max_width: None,
            bounds_height: None,
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self
    }

    /// Return the world-space anchor position (`transform * position`).
    #[inline]
    pub fn world_position(&self) -> Point {
        if self.transform.is_identity() {
            self.position
        } else {
            self.transform.transform_point(self.position)
        }
    }

    /// Return the layout rectangle in world coordinates given a local-space
    /// measured size. The measurer runs on the local-space style, so the
    /// `size` passed here is in local CSS points; this method transforms it
    /// to world space alongside the position.
    #[inline]
    pub fn world_layout_bounds_for_size(&self, local_size: Size) -> Rect {
        let local = self.layout_bounds_for_size(local_size);
        if self.transform.is_identity() {
            local
        } else {
            self.transform.transform_rect(local)
        }
    }

    /// Return the visual rectangle in world coordinates given a local-space
    /// measured size.
    #[inline]
    pub fn world_visual_bounds_for_size(&self, local_size: Size) -> Rect {
        let local = self.visual_bounds_for_size(local_size);
        if self.transform.is_identity() {
            local
        } else {
            self.transform.transform_rect(local)
        }
    }

    /// Set the text style.
    ///
    /// Accepts `TextStyle`, `Arc<TextStyle>`, or anything `impl Into<Arc<TextStyle>>`
    /// — repeat callers (per-theme styles) can pre-Arc the style once and
    /// pass it by `Arc::clone` to share across calls without re-allocating.
    #[inline]
    pub fn style(mut self, style: impl Into<Arc<TextStyle>>) -> Self {
        self.style = style.into();
        self
    }

    /// Set the font size.
    #[inline]
    pub fn font_size(mut self, size: f32) -> Self {
        Arc::make_mut(&mut self.style).font_size = size;
        self
    }

    /// Set the color.
    #[inline]
    pub fn color(mut self, color: Color) -> Self {
        Arc::make_mut(&mut self.style).color = color;
        self
    }

    /// Set the alignment.
    #[inline]
    pub fn align(mut self, align: Align2) -> Self {
        Arc::make_mut(&mut self.style).align = align;
        self
    }

    /// Set maximum width for wrapping.
    #[inline]
    pub fn max_width(mut self, width: f32) -> Self {
        self.max_width = Some(width);
        self
    }

    /// Check if the text is empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
    }

    /// Return the layout rectangle used to position measured text.
    ///
    /// Plain `draw_text` primitives have no explicit layout box, so the
    /// primitive position is treated as the anchor described by
    /// [`TextStyle::align`]. `draw_text_in_rect` primitives carry `max_width`
    /// and `bounds_height`, so the position remains the top-left of that
    /// explicit rectangle.
    #[inline]
    pub fn layout_bounds_for_size(&self, text_size: Size) -> Rect {
        if self.max_width.is_some() || self.bounds_height.is_some() {
            Rect::from_xywh(
                self.position.x,
                self.position.y,
                self.max_width.unwrap_or(text_size.width).max(0.0),
                self.bounds_height.unwrap_or(text_size.height).max(0.0),
            )
        } else {
            self.style.align.anchor_rect(self.position, text_size)
        }
    }

    /// Return the measured text's actual placement within its layout bounds.
    #[inline]
    pub fn visual_bounds_for_size(&self, text_size: Size) -> Rect {
        self.layout_bounds_for_size(text_size)
            .align_size(text_size, self.style.align)
    }
}

/// A path fill rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FillRule {
    /// Non-zero winding fill rule.
    #[default]
    NonZero,
    /// Even-odd fill rule.
    EvenOdd,
}

/// A command in a vector path.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathCommand {
    /// Move the current point without drawing.
    MoveTo(Point),
    /// Draw a straight segment to the point.
    LineTo(Point),
    /// Draw a quadratic Bezier segment to the second point.
    QuadTo(Point, Point),
    /// Draw a cubic Bezier segment to the third point.
    CubicTo(Point, Point, Point),
    /// Close the current subpath.
    Close,
}

impl PathCommand {
    fn transformed(self, transform: &Transform2D) -> Self {
        match self {
            Self::MoveTo(point) => Self::MoveTo(transform.transform_point(point)),
            Self::LineTo(point) => Self::LineTo(transform.transform_point(point)),
            Self::QuadTo(control, to) => Self::QuadTo(
                transform.transform_point(control),
                transform.transform_point(to),
            ),
            Self::CubicTo(control1, control2, to) => Self::CubicTo(
                transform.transform_point(control1),
                transform.transform_point(control2),
                transform.transform_point(to),
            ),
            Self::Close => Self::Close,
        }
    }
}

/// A path made of line and Bezier curve commands.
///
/// `commands` are stored in local space; `transform` carries the cumulative
/// local→world mapping at emit time. The tessellator and damage tracker
/// resolve to world space on demand. Default `transform` is identity, so
/// direct constructors continue to behave as if commands were world-space
/// (the historical contract). See ADR-003 / C1 Phase 5.
#[derive(Debug, Clone, PartialEq)]
pub struct PathPrimitive {
    /// The path commands in local space.
    pub commands: Vec<PathCommand>,
    /// Transform from local space into world space.
    pub transform: Transform2D,
    /// Fill rule used when filling the path.
    pub fill_rule: FillRule,
    /// Fill color.
    pub fill: Option<Color>,
    /// Stroke style.
    pub stroke: Option<Stroke>,
}

impl PathPrimitive {
    /// Create a new path from commands with an identity transform.
    #[inline]
    pub fn new(commands: Vec<PathCommand>) -> Self {
        Self {
            commands,
            transform: Transform2D::IDENTITY,
            fill_rule: FillRule::NonZero,
            fill: None,
            stroke: None,
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self
    }

    /// Return the world-space axis-aligned bounding box, applying the
    /// per-primitive transform to the local bounds.
    pub fn world_bounds(&self) -> Option<Rect> {
        let local = self.bounds()?;
        if self.transform.is_identity() {
            Some(local)
        } else {
            Some(self.transform.transform_rect(local))
        }
    }

    /// Create an open path from points.
    #[inline]
    pub fn open(points: Vec<Point>) -> Self {
        Self::from_points(points, false)
    }

    /// Create a closed polygon path from points.
    #[inline]
    pub fn closed(points: Vec<Point>) -> Self {
        Self::from_points(points, true)
    }

    /// Create a path from a point list.
    pub fn from_points(points: Vec<Point>, closed: bool) -> Self {
        let mut commands = Vec::with_capacity(points.len() + usize::from(closed));
        if let Some((first, rest)) = points.split_first() {
            commands.push(PathCommand::MoveTo(*first));
            commands.extend(rest.iter().copied().map(PathCommand::LineTo));
            if closed {
                commands.push(PathCommand::Close);
            }
        }
        Self::new(commands)
    }

    /// Set the fill rule.
    #[inline]
    pub fn fill_rule(mut self, fill_rule: FillRule) -> Self {
        self.fill_rule = fill_rule;
        self
    }

    /// Set the fill rule.
    #[inline]
    pub fn set_fill_rule(&mut self, fill_rule: FillRule) {
        self.fill_rule = fill_rule;
    }

    /// Return whether the path has at least one drawable segment.
    pub fn has_drawable_segment(&self) -> bool {
        self.commands.iter().any(|command| {
            matches!(
                command,
                PathCommand::LineTo(_) | PathCommand::QuadTo(_, _) | PathCommand::CubicTo(_, _, _)
            )
        })
    }

    /// Return whether the path contains an explicit close command.
    pub fn is_closed(&self) -> bool {
        self.commands
            .iter()
            .any(|command| matches!(command, PathCommand::Close))
    }

    /// Return a copy of this path with the given `transform` baked into
    /// each command and the stroke width scaled. This is the historical
    /// "bake to world" helper; post-C1-Phase-5 most call sites should
    /// instead compose `self.transform.then(transform)` to keep the local
    /// commands intact. Retained for cases that genuinely want a flattened
    /// copy (icon palettes, snapshot fixtures).
    pub fn transformed(&self, transform: &Transform2D) -> Self {
        let scale = transform.scale_factor();
        Self {
            commands: self
                .commands
                .iter()
                .copied()
                .map(|command| command.transformed(transform))
                .collect(),
            transform: self.transform,
            fill_rule: self.fill_rule,
            fill: self.fill,
            stroke: self.stroke.map(|stroke| stroke.scaled_width(scale)),
        }
    }

    /// Set the fill color.
    #[inline]
    pub fn fill(mut self, color: Color) -> Self {
        self.fill = Some(color);
        self
    }

    /// Set the stroke.
    #[inline]
    pub fn stroke(mut self, stroke: Stroke) -> Self {
        self.stroke = Some(stroke);
        self
    }

    /// Close the path.
    #[inline]
    pub fn close(mut self) -> Self {
        if !self.is_closed() {
            self.commands.push(PathCommand::Close);
        }
        self
    }

    /// Check if this path has any visible rendering.
    #[inline]
    pub fn is_visible(&self) -> bool {
        if !self.has_drawable_segment() {
            return false;
        }
        self.fill.is_some_and(|c| !c.is_transparent()) || self.stroke.is_some_and(|s| !s.is_none())
    }

    /// Get approximate path bounds.
    pub fn bounds(&self) -> Option<Rect> {
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        let mut saw_point = false;

        let mut include = |point: Point| {
            min_x = min_x.min(point.x);
            min_y = min_y.min(point.y);
            max_x = max_x.max(point.x);
            max_y = max_y.max(point.y);
            saw_point = true;
        };

        for command in &self.commands {
            match *command {
                PathCommand::MoveTo(point) | PathCommand::LineTo(point) => include(point),
                PathCommand::QuadTo(control, to) => {
                    include(control);
                    include(to);
                }
                PathCommand::CubicTo(control1, control2, to) => {
                    include(control1);
                    include(control2);
                    include(to);
                }
                PathCommand::Close => {}
            }
        }

        saw_point.then(|| Rect::from_points(Point::new(min_x, min_y), Point::new(max_x, max_y)))
    }
}

/// A box shadow / glow / inset highlight applied to a rounded rectangle.
///
/// `bounds` is stored in the shadow's *local* coordinate space; `transform`
/// carries the cumulative transform from local to world space at emit time.
/// Tessellation and damage compute the world rect on demand via
/// `world_bounds()`. Default `transform` is identity, so callers that build
/// a `ShadowPrimitive` directly continue to behave as if `bounds` were
/// world-space (the historical contract).
///
/// Carries no fill or stroke of its own. Render emit-order determines
/// stacking: outset shadows are emitted *before* the rect they shadow
/// (so they paint behind), inset shadows *after* (so they paint over
/// the fill but inside the rect's clip).
#[derive(Debug, Clone)]
pub struct ShadowPrimitive {
    /// Source rectangle being shadowed, in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Corner radii of the source rectangle.
    pub corner_radii: CornerRadii,
    /// Shadow style.
    pub shadow: Shadow,
    /// Lazily-computed world-space visual AABB (source rect outset by
    /// blur + spread for outset shadows; equal to the world rect for
    /// inset). Phase B.1 + perf-regression follow-up. Excluded from
    /// [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for ShadowPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.transform == other.transform
            && self.corner_radii == other.corner_radii
            && self.shadow == other.shadow
    }
}

impl ShadowPrimitive {
    /// Create a new shadow primitive with an identity transform.
    #[inline]
    pub fn new(bounds: Rect, corner_radii: CornerRadii, shadow: Shadow) -> Self {
        Self {
            bounds,
            transform: Transform2D::IDENTITY,
            corner_radii,
            shadow,
            cached_aabb: OnceLock::new(),
        }
    }

    /// Compute the visual AABB on demand.
    #[inline]
    fn compute_aabb(&self) -> Rect {
        let world = if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        };
        if self.shadow.inset {
            world
        } else {
            world.outset(self.shadow.outset_padding())
        }
    }

    /// Set the local-to-world transform for this primitive.
    #[inline]
    pub fn transform(mut self, transform: Transform2D) -> Self {
        self.transform = transform;
        self.cached_aabb = OnceLock::new();
        self
    }

    /// Return the world-space source bounds (`transform * bounds`).
    #[inline]
    pub fn world_bounds(&self) -> Rect {
        if self.transform.is_identity() {
            self.bounds
        } else {
            self.transform.transform_rect(self.bounds)
        }
    }

    /// Visual bounds of the shadow in world space (source rect outset by the
    /// shadow's reach for outset shadows; equal to the world rect for inset).
    pub fn visual_bounds(&self) -> Rect {
        let world = self.world_bounds();
        if self.shadow.inset {
            world
        } else {
            world.outset(self.shadow.outset_padding())
        }
    }

    /// Return the cached visual AABB. Computed on first call, O(1)
    /// field read on subsequent calls.
    #[inline]
    pub fn cached_aabb(&self) -> Rect {
        *self.cached_aabb.get_or_init(|| self.compute_aabb())
    }

    /// Returns true if the shadow is effectively invisible.
    #[inline]
    pub fn is_visible(&self) -> bool {
        !self.shadow.is_none()
    }
}

/// A backdrop blur ("CSS backdrop-filter: blur(<radius>)") on a rounded rect.
///
/// `bounds` is stored in local space; `transform` carries the cumulative
/// local→world mapping at emit time. Tessellation and damage compute the
/// world rect on demand via `world_bounds()`. Default `transform` is
/// identity, so direct constructors continue to behave as if `bounds` were
/// world-space (the historical contract).
///
/// Carries no fill of its own. Stack a `RectView` (typically with a partial
/// alpha or gradient overlay) at the same bounds *after* the backdrop blur
/// so the surface paints over the blurred behind. Emit-order matters: the
/// `BackdropBlur` IR must precede whatever surface paints over it.
// Note: lost `Copy` because `OnceLock<Rect>` is not `Copy`. Callers
// that previously dereffed via `*b` now use `b.clone()`. The clone is
// cheap (everything is a plain value), and primitives are typically
// held by reference anyway.
#[derive(Debug, Clone)]
pub struct BackdropBlurPrimitive {
    /// Source rectangle whose backdrop is blurred, in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Corner radii of the source rectangle (for rounded clipping).
    pub corner_radii: CornerRadii,
    /// Gaussian blur radius in CSS pixels. Clamped to `GroupEffect::MAX_BLUR_RADIUS`.
    pub radius: f32,
    /// Lazily-computed world-space AABB (Phase B.1 + perf-regression
    /// follow-up). Excluded from [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for BackdropBlurPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.transform == other.transform
            && self.corner_radii == other.corner_radii
            && self.radius == other.radius
    }
}

impl BackdropBlurPrimitive {
    /// Create a new backdrop-blur primitive with an identity transform.
    #[inline]
    pub fn new(bounds: Rect, corner_radii: CornerRadii, radius: f32) -> Self {
        Self {
            bounds,
            transform: Transform2D::IDENTITY,
            corner_radii,
            radius: radius.clamp(0.0, GroupEffect::MAX_BLUR_RADIUS),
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

    /// Return the world-space source bounds (`transform * bounds`).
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

    /// Returns true if this backdrop blur produces no visible effect.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.radius > 0.0 && self.bounds.size.width > 0.0 && self.bounds.size.height > 0.0
    }
}

/// A region painted by a registered user shader.
///
/// Emit `Primitive::Shader(ShaderPrimitive { … })` to fill a rect with
/// a custom WGSL fragment shader. Uniforms are typed and validated
/// against the shader's schema at construction; the renderer compiles
/// the pipeline once per [`ShaderId`] and reuses it across frames.
///
/// Paint-flavor shaders only — emit via the registry-validated path.
/// For subtree-as-input effects, use `GroupEffect::Shader` (Phase 86.2).
///
/// `bounds` is stored in local space; `transform` carries the cumulative
/// local→world mapping at emit time. The tessellator and damage tracker
/// resolve to world space via `world_bounds()`. Default `transform` is
/// identity (ADR-003 / C1 Phase 5).
#[derive(Debug, Clone)]
pub struct ShaderPrimitive {
    /// Rectangular region to paint in local space.
    pub bounds: Rect,
    /// Transform from `bounds`'s local space into world space.
    pub transform: Transform2D,
    /// Shader id obtained from `App::register_shader`.
    pub shader_id: ShaderId,
    /// Per-instance uniform values matching the shader's schema.
    pub uniforms: ShaderUniforms,
    /// Lazily-computed world-space AABB. Phase B.1 + perf-regression
    /// follow-up. Excluded from [`PartialEq`].
    pub(crate) cached_aabb: OnceLock<Rect>,
}

impl PartialEq for ShaderPrimitive {
    fn eq(&self, other: &Self) -> bool {
        self.bounds == other.bounds
            && self.transform == other.transform
            && self.shader_id == other.shader_id
            && self.uniforms == other.uniforms
    }
}

impl ShaderPrimitive {
    /// Construct a shader primitive with an identity transform.
    #[inline]
    #[must_use]
    pub fn new(bounds: Rect, shader_id: ShaderId, uniforms: ShaderUniforms) -> Self {
        Self {
            bounds,
            transform: Transform2D::IDENTITY,
            shader_id,
            uniforms,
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
}
