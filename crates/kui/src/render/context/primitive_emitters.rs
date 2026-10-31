//! Render-context drawing helpers: rects, circles, lines, text, paths,
//! shadows, backdrop blur, and static graphics.
//!
//! These methods live on [`super::RenderContext`] but are split here so
//! `context.rs` can focus on the struct definition, constructors, and
//! accessors. Helpers like `next_primitive_id` (in `state_management`)
//! are widened to `pub(super)` so the emitters below can drive primitive-id
//! allocation through the canonical path.

use std::sync::Arc;

use crate::graphic::{GraphicDocument, GraphicFit, GraphicQuality};
use crate::layout::{Align, CornerRadii, Point, Rect, Size, Transform2D};
use crate::style::{Color, DashPattern, Paint, Shadow, Stroke, TextOverflow, TextStyle};
use crate::text::TextMeasurer;

use super::super::primitives::{
    CirclePrimitive, FillRule, GroupEffect, GroupPrimitive, LinePrimitive, PathCommand,
    PathPrimitive, Primitive, RectPrimitive, ShadowPrimitive, StaticGraphicPrimitive,
    TextPrimitive,
};
use super::{BoxStyle, RenderContext};

impl RenderContext {
    /// Convert a borrowed [`TextStyle`] into the shared
    /// `Arc<TextStyle>` carried by [`TextPrimitive`], memoizing the most
    /// recent conversion.
    ///
    /// Text emitters take `&TextStyle`, so an owned `Arc` must come from
    /// somewhere; without the memo every call paid a deep
    /// `TextStyle::clone` (including the `font_family: Option<String>`)
    /// plus an `Arc::new` — two allocations per emitted text primitive,
    /// caught by the live alloc guard (audit E7). Repeat callers
    /// (axis ticks, scrub labels, status text) pass the same style frame
    /// after frame, so a single content-checked entry collapses the
    /// steady state to an equality compare + refcount bump. A miss
    /// (style differs from the previous call) pays the same two
    /// allocations as before plus the failed compare.
    fn text_style_arc(&mut self, style: &TextStyle) -> Arc<TextStyle> {
        if let Some(cached) = &self.last_text_style
            && cached.as_ref() == style
        {
            return Arc::clone(cached);
        }
        let arc = Arc::new(style.clone());
        self.last_text_style = Some(Arc::clone(&arc));
        arc
    }

    /// Add a primitive directly.
    ///
    /// If a clip is active, the primitive is culled if it falls entirely outside
    /// the clip region. Otherwise it is added to the current primitive list and
    /// will be wrapped into a clipped group when [`pop_clip`](Self::pop_clip) is called.
    #[inline]
    pub fn add(&mut self, primitive: Primitive) {
        #[cfg(test)]
        {
            self.display_list_cache = std::cell::OnceCell::new();
        }
        if self.is_outside_clip(|| primitive.bounds()) {
            return; // Culled
        }
        let id = self.next_primitive_id();
        let index = self.primitives.len();
        self.primitives.push(primitive);
        self.primitive_ids.push(id);
        self.record_primitive_property_refs(index);
    }

    /// Whether [`add`](Self::add) culls a primitive with these bounds: a
    /// clip is active and the bounds lie completely outside it. Unknown
    /// bounds (text) are never culled. `bounds` runs only while a clip is
    /// active, so an unclipped `add` computes no bounds.
    #[inline]
    fn is_outside_clip(&self, bounds: impl FnOnce() -> Option<Rect>) -> bool {
        self.current_clip
            .is_some_and(|clip| bounds().is_some_and(|bounds| !clip.intersects(&bounds)))
    }

    /// Draw a static vector graphic through the renderer-owned artwork path.
    #[inline]
    pub fn draw_static_graphic(
        &mut self,
        document: Arc<GraphicDocument>,
        bounds: Rect,
        fit: GraphicFit,
        quality: GraphicQuality,
    ) {
        self.draw_static_graphic_with_tint(document, bounds, fit, quality, None);
    }

    /// Draw a static vector graphic with an optional composite-time tint. The
    /// rasterized texture is cached per document/size/scale; only the
    /// composite uniform varies with tint, so multiple tints share one
    /// texture.
    ///
    /// The emitted `StaticGraphicPrimitive` carries `bounds` in local space
    /// and the current context transform as its per-primitive transform; the
    /// tessellator's `world_bounds()` resolution drives both the destination
    /// rect and the resolve-plan target size (ADR-003 / C1 Phase 5).
    #[inline]
    pub fn draw_static_graphic_with_tint(
        &mut self,
        document: Arc<GraphicDocument>,
        bounds: Rect,
        fit: GraphicFit,
        quality: GraphicQuality,
        tint: Option<Color>,
    ) {
        if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let transform = self.current_transform;
        let mut graphic = StaticGraphicPrimitive::new(document, bounds)
            .transform(transform)
            .fit(fit)
            .quality(quality);
        if let Some(tint) = tint {
            graphic = graphic.tint(tint);
        }
        if graphic.is_visible() {
            self.add(Primitive::StaticGraphic(graphic));
        }
    }

    /// Multiply opacity for primitives appended at or after `start_index`.
    pub fn multiply_opacity_from(&mut self, start_index: usize, opacity: f32) {
        for primitive in self.primitives.iter_mut().skip(start_index) {
            primitive.multiply_opacity(opacity);
        }
    }

    /// Override the foreground color of primitives appended at or after
    /// `start_index`, preserving each color's alpha.
    ///
    /// Recolors text fills, path/shape fills, line strokes, and monochrome
    /// graphic tints — the "ink" of already-emitted content — to `color`.
    /// Used to re-tint a control's content for a hovered/active state when
    /// the child's resting color was baked in at build time (the sibling of
    /// [`Self::multiply_opacity_from`] for the disabled dim).
    pub fn override_content_color_from(&mut self, start_index: usize, color: Color) {
        for primitive in self.primitives.iter_mut().skip(start_index) {
            primitive.override_content_color(color);
        }
    }

    /// Draw a filled rectangle (solid color or gradient via `Paint`).
    ///
    /// The emitted `RectPrimitive` carries `bounds` in local space and the
    /// current context transform as its per-primitive transform. Tessellation
    /// and damage resolve to world space on demand via `world_bounds()` —
    /// see ADR-003.
    #[inline]
    pub fn fill_rect(&mut self, rect: Rect, paint: impl Into<Paint>) {
        let paint = paint.into();
        if paint.is_transparent() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Rect(
            RectPrimitive::new(rect).transform(transform).fill(paint),
        ));
    }

    /// Draw a stroked rectangle.
    #[inline]
    pub fn stroke_rect(&mut self, rect: Rect, stroke: Stroke) {
        if stroke.is_none() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Rect(
            RectPrimitive::new(rect).transform(transform).stroke(stroke),
        ));
    }

    /// Draw a rectangle with full styling.
    ///
    /// Shadows are emitted in CSS order: outset shadows are added *before*
    /// the rect (so they paint behind it), inset shadows *after*.
    ///
    /// Rect and inset-Shadow primitives carry local-space bounds + the current
    /// transform (ADR-003 / C1 Phase 5). The blur-group inner Rect for outset
    /// shadows is emitted in world space (identity transform) because the
    /// shadow offset/spread are applied in world units to match CSS semantics.
    #[inline]
    pub fn draw_rect(&mut self, rect: Rect, style: &BoxStyle) {
        let transform = self.current_transform;

        for shadow in &style.shadows {
            if shadow.inset || shadow.is_none() {
                continue;
            }
            self.add_outset_shadow(rect, transform, style.corner_radii, *shadow);
        }

        let mut prim = RectPrimitive::new(rect).transform(transform);
        if let Some(fill) = style.fill.clone() {
            prim.fill = Some(fill);
        }
        if let Some(stroke) = style.stroke {
            prim.stroke = Some(stroke);
        }
        prim.corner_radii = style.corner_radii;

        if prim.is_visible() {
            // Only emit a trace for rects that land in the bottom-edge
            // strip — narrows the noise window to the scrub widget area
            // (y ≈ 836..941 on the 1512×949 client-app viewport). Cheap
            // bounds check; the format! cost only fires when filtered in.
            let _transformed = prim.world_bounds();

            self.add(Primitive::Rect(prim));
        }

        for shadow in &style.shadows {
            if !shadow.inset || shadow.is_none() {
                continue;
            }
            self.add(Primitive::Shadow(
                ShadowPrimitive::new(rect, style.corner_radii, *shadow).transform(transform),
            ));
        }
    }

    /// Internal helper: emit an outset shadow at the given local bounds with
    /// `transform` carrying the local→world mapping. Routes blurred shadows
    /// through a [`GroupEffect::Blur`] group, the shape `Primitive::blur_group`
    /// builds (separable Gaussian), and sharp shadows through
    /// `Primitive::Shadow`.
    ///
    /// Sharp shadows store their bounds in local space + `transform` so the
    /// `Arc<RecordedPrimitives>` cache can reuse them across transform-only
    /// frame changes (ADR-003 / C1 Phase 5). Blurred shadows synthesize an
    /// inner blur Rect whose bounds are computed in world space — the spread
    /// inflation and offset are applied in world units, so the inner Rect
    /// carries world bounds + identity transform. Cache reuse for blurred
    /// shadow inner rects is deferred to a later phase.
    ///
    /// The blur group's one-child buffer comes from
    /// [`clip_scratch_pool`](Self::clip_scratch_pool), as `pop_clip`'s does,
    /// and [`clear`](Self::clear) reclaims it with every other group's
    /// buffer, so a steady frame that draws a blurred shadow allocates
    /// nothing here.
    fn add_outset_shadow(
        &mut self,
        local_bounds: Rect,
        transform: Transform2D,
        corner_radii: CornerRadii,
        shadow: Shadow,
    ) {
        if shadow.is_none() || shadow.inset {
            return;
        }
        if shadow.blur_radius >= 1.0 {
            // World-space outset rect for the synthesized blur source.
            let transformed = if transform.is_identity() {
                local_bounds
            } else {
                transform.transform_rect(local_bounds)
            };
            let off_x = shadow.offset_x;
            let off_y = shadow.offset_y;
            let spread = shadow.spread_radius;
            let outset_bounds = Rect::from_xywh(
                transformed.left() + off_x - spread,
                transformed.top() + off_y - spread,
                transformed.width() + 2.0 * spread,
                transformed.height() + 2.0 * spread,
            );
            let inflate = spread.max(0.0);
            let inflated = CornerRadii {
                top_left: (corner_radii.top_left + inflate).max(0.0),
                top_right: (corner_radii.top_right + inflate).max(0.0),
                bottom_right: (corner_radii.bottom_right + inflate).max(0.0),
                bottom_left: (corner_radii.bottom_left + inflate).max(0.0),
            };
            // Inner blur source: world bounds + identity transform. The blur
            // is applied as a separable-Gaussian post-process — the geometry
            // lives in world space because the offset/spread were applied in
            // world units above.
            let inner = Primitive::Rect(
                RectPrimitive::new(outset_bounds)
                    .fill(shadow.color)
                    .corner_radii(inflated),
            );
            let mut children = self.clip_scratch_pool.pop().unwrap_or_default();
            children.push(inner);
            let group = GroupPrimitive::with_primitives(children)
                .effect(GroupEffect::Blur(shadow.blur_radius));
            if self.is_outside_clip(|| group.cached_aabb()) {
                // `add` would drop the culled group with its buffer, and
                // `clear` reclaims only the groups that were kept, so a
                // shadow culled on every frame (a panel scrolled out of
                // its clip) would drain the pool by one buffer per frame.
                // Empty the buffer and return it instead.
                let mut children = group.primitives;
                children.clear();
                if self.clip_scratch_pool.len() < Self::CLIP_SCRATCH_POOL_CAP {
                    self.clip_scratch_pool.push(children);
                }
                return;
            }
            self.add(Primitive::Group(group));
        } else {
            self.add(Primitive::Shadow(
                ShadowPrimitive::new(local_bounds, corner_radii, shadow).transform(transform),
            ));
        }
    }

    /// Emit a standalone shadow primitive at the given (already-local) bounds.
    ///
    /// Useful when a view wants shadows independent of a `BoxStyle` rect —
    /// e.g. for a halo around a `Circle` or a glow around a `Path`.
    ///
    /// **Outset blurred shadows** (`blur_radius >= 1`) are routed through the
    /// existing `GroupEffect::Blur` pipeline: we synthesize a one-rect group
    /// at the shadow's outset bounds filled with the shadow color, and the
    /// renderer's separable-Gaussian pass handles the actual blur. This
    /// gives a true blurred shadow without a new shader. Sharp / ring
    /// shadows and inset shadows still emit a `Primitive::Shadow` and are
    /// drawn directly by the unified pass.
    #[inline]
    pub fn draw_shadow(&mut self, rect: Rect, corner_radii: CornerRadii, shadow: Shadow) {
        if shadow.is_none() {
            return;
        }
        let transform = self.current_transform;
        if shadow.inset {
            self.add(Primitive::Shadow(
                ShadowPrimitive::new(rect, corner_radii, shadow).transform(transform),
            ));
        } else {
            self.add_outset_shadow(rect, transform, corner_radii, shadow);
        }
    }

    /// Emit a CSS-style backdrop blur primitive. Samples the framebuffer
    /// behind `rect`, blurs it with Gaussian radius `radius`, and composites
    /// the result in place — clipped to the rounded rect described by
    /// `corner_radii`. Stack a translucent surface immediately *after* the
    /// backdrop blur to paint *over* the blurred backdrop.
    ///
    /// The emitted `BackdropBlurPrimitive` carries `bounds` in local space and
    /// the current context transform as its per-primitive transform; the
    /// tessellator resolves to world space on demand (ADR-003 / C1 Phase 5).
    #[inline]
    pub fn draw_backdrop_blur(&mut self, rect: Rect, corner_radii: CornerRadii, radius: f32) {
        if radius <= 0.0 {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::BackdropBlur(
            super::super::BackdropBlurPrimitive::new(rect, corner_radii, radius)
                .transform(transform),
        ));
    }

    /// Draw a filled rounded rectangle (solid color or gradient via `Paint`).
    #[inline]
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: f32, paint: impl Into<Paint>) {
        let paint = paint.into();
        if paint.is_transparent() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Rect(
            RectPrimitive::new(rect)
                .transform(transform)
                .fill(paint)
                .corner_radius(radius),
        ));
    }

    /// Draw a filled rounded rectangle with per-corner radii. Variant of
    /// `fill_rounded_rect` that lets callers round only some corners
    /// (e.g. top-only or bottom-only) so adjacent surfaces can sit
    /// flush against one another.
    #[inline]
    pub fn fill_rounded_rect_with_radii(
        &mut self,
        rect: Rect,
        radii: CornerRadii,
        paint: impl Into<Paint>,
    ) {
        let paint = paint.into();
        if paint.is_transparent() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Rect(
            RectPrimitive::new(rect)
                .transform(transform)
                .fill(paint)
                .corner_radii(radii),
        ));
    }

    /// Draw a filled circle.
    #[inline]
    pub fn fill_circle(&mut self, center: Point, radius: f32, color: Color) {
        if color.is_transparent() {
            return;
        }
        let transformed_center = self.transform_point(center);
        // Scale radius by transform scale factor for uniform scaling
        let scale = self.current_transform.scale_factor();
        let transformed_radius = radius * scale;
        self.add(Primitive::Circle(
            CirclePrimitive::circle(transformed_center, transformed_radius).fill(color),
        ));
    }

    /// Draw a stroked circle.
    #[inline]
    pub fn stroke_circle(&mut self, center: Point, radius: f32, stroke: Stroke) {
        if stroke.is_none() {
            return;
        }
        let transformed_center = self.transform_point(center);
        let scale = self.current_transform.scale_factor();
        let transformed_radius = radius * scale;
        self.add(Primitive::Circle(
            CirclePrimitive::circle(transformed_center, transformed_radius).stroke(stroke),
        ));
    }

    /// Draw a filled ellipse.
    #[inline]
    pub fn fill_ellipse(&mut self, center: Point, radius_x: f32, radius_y: f32, color: Color) {
        if color.is_transparent() {
            return;
        }
        let transformed_center = self.transform_point(center);
        let scale = self.current_transform.scale_factor();
        self.add(Primitive::Circle(
            CirclePrimitive::ellipse(transformed_center, radius_x * scale, radius_y * scale)
                .fill(color),
        ));
    }

    /// Draw a solid line.
    ///
    /// The emitted `LinePrimitive` carries `start` / `end` in local space and
    /// the current context transform as its per-primitive transform. The
    /// tessellator and damage tracker resolve to world space on demand — see
    /// ADR-003.
    #[inline]
    pub fn draw_line(&mut self, start: Point, end: Point, stroke: Stroke) {
        if stroke.is_none() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Line(
            LinePrimitive::new(start, end, stroke).transform(transform),
        ));
    }

    /// Draw a dashed line.
    #[inline]
    pub fn draw_dashed_line(
        &mut self,
        start: Point,
        end: Point,
        stroke: Stroke,
        dash: DashPattern,
    ) {
        if stroke.is_none() {
            return;
        }
        let transform = self.current_transform;
        self.add(Primitive::Line(
            LinePrimitive::dashed(start, end, stroke, dash).transform(transform),
        ));
    }

    /// Draw a horizontal line.
    #[inline]
    pub fn draw_hline(&mut self, y: f32, x1: f32, x2: f32, stroke: Stroke) {
        self.draw_line(Point::new(x1, y), Point::new(x2, y), stroke);
    }

    /// Draw a vertical line.
    #[inline]
    pub fn draw_vline(&mut self, x: f32, y1: f32, y2: f32, stroke: Stroke) {
        self.draw_line(Point::new(x, y1), Point::new(x, y2), stroke);
    }

    /// Measure laid-out text using the environment's [`TextMeasurer`].
    ///
    /// `max_width: None` measures an unbounded single line; `Some(w)` wraps
    /// at `w` and reports the wrapped block size. The measurer is the same
    /// one injected into the render environment for layout (ADR-019), so its
    /// results — and its shape cache — match what `draw_text` will lay out.
    ///
    /// Returns [`Size::ZERO`] when no `TextMeasurer` is installed in the
    /// environment (e.g. a bare `RenderContext::new()` with no measurer set);
    /// callers that need a hard guarantee should install one via
    /// [`set_environment`](Self::set_environment).
    #[inline]
    pub fn measure_text(&self, text: &str, style: &TextStyle, max_width: Option<f32>) -> Size {
        self.environment
            .get::<TextMeasurer>()
            .map_or(Size::ZERO, |measurer| {
                measurer.measure(text, style, max_width)
            })
    }

    /// Draw text at a position.
    ///
    /// The position is interpreted based on the alignment in the style.
    /// For example, with `Align2::CENTER_CENTER`, the position is the center of the text.
    ///
    /// The emitted `TextPrimitive` stores `position` and style metrics in local
    /// space; the tessellator multiplies font metrics by
    /// `transform.scale_factor() * device_scale` (ADR-003 / C1 Phase 5).
    #[inline]
    pub fn draw_text(&mut self, text: &str, position: Point, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let transform = self.current_transform;
        let style = self.text_style_arc(style);
        self.add(Primitive::Text(
            TextPrimitive::new(text, position)
                .transform(transform)
                .style(style),
        ));
    }

    /// Draw differently-styled runs on one baseline starting at `origin`,
    /// advancing x by each run's measured width.
    ///
    /// Each run is left-anchored horizontally (`Align::Min`) so successive
    /// x-origins chain by the prior run's measured width; the run's own
    /// vertical alignment is preserved, and every run shares the `origin.y`
    /// baseline. This renders a single line composed of multiple styles —
    /// e.g. a dim timestamp, a colored price, and a muted size — without the
    /// caller hand-computing offsets.
    ///
    /// Width advance uses [`measure_text`](Self::measure_text), so a
    /// `TextMeasurer` must be installed in the environment for runs after the
    /// first to be positioned; with no measurer every run collapses onto
    /// `origin` (zero advance).
    pub fn draw_text_runs(&mut self, runs: &[(String, TextStyle)], origin: Point) {
        let mut x = origin.x;
        for (text, style) in runs {
            // Force left-horizontal anchoring so x-origins chain by width;
            // keep the caller's vertical alignment for the shared baseline.
            let mut run_style = style.clone();
            run_style.align.horizontal = Align::Min;
            self.draw_text(text, Point::new(x, origin.y), &run_style);
            x += self.measure_text(text, &run_style, None).width;
        }
    }

    /// Draw text within a bounding rectangle.
    ///
    /// The text is positioned within the bounds according to the alignment in the style.
    #[inline]
    pub fn draw_text_in_rect(&mut self, text: &str, bounds: Rect, style: &TextStyle) {
        if text.is_empty() {
            return;
        }
        let transform = self.current_transform;
        let style_arc = self.text_style_arc(style);
        let mut prim = TextPrimitive::new(text, bounds.origin)
            .transform(transform)
            .style(style_arc);
        prim.max_width = Some(bounds.width());
        prim.bounds_height = Some(bounds.height());
        if style.overflow == TextOverflow::Visible {
            self.add(Primitive::Text(prim));
        } else {
            self.with_clip(bounds, |ctx| {
                ctx.add(Primitive::Text(prim));
            });
        }
    }

    /// Draw a path.
    ///
    /// Takes `&[Point]` rather than `Vec<Point>` so the caller's input
    /// buffer can be reused across frames. The emitted `PathPrimitive`
    /// carries `commands` in local space and the current context transform
    /// as its per-primitive transform (ADR-003 / C1 Phase 5).
    #[inline]
    pub fn draw_path(&mut self, points: &[Point], closed: bool, stroke: Option<Stroke>) {
        if points.len() < 2 {
            return;
        }
        let mut commands = Vec::with_capacity(points.len() + usize::from(closed));
        let mut iter = points.iter().copied();
        if let Some(first) = iter.next() {
            commands.push(PathCommand::MoveTo(first));
            for p in iter {
                commands.push(PathCommand::LineTo(p));
            }
            if closed {
                commands.push(PathCommand::Close);
            }
        }
        let transform = self.current_transform;
        let mut path = PathPrimitive::new(commands).transform(transform);
        if let Some(s) = stroke {
            path.stroke = Some(s);
        }
        if path.is_visible() {
            self.add(Primitive::Path(path));
        }
    }

    /// Draw a dashed polyline by emitting one dashed `LinePrimitive` per
    /// segment between consecutive points.
    ///
    /// The dash phase restarts at every join (no continuity across joins).
    /// For polylines short enough that this is visible the caller should
    /// instead build a dashed `PathPrimitive` with `set_dash_pattern`, but
    /// for typical use (chart axes, gridlines, focus rings) per-segment
    /// dashes are visually equivalent and avoid the cost of a full path
    /// tessellator pass per stroke.
    pub fn draw_dashed_path(
        &mut self,
        points: &[Point],
        closed: bool,
        stroke: Stroke,
        dash: DashPattern,
    ) {
        if points.len() < 2 || stroke.is_none() {
            return;
        }
        for window in points.windows(2) {
            self.draw_dashed_line(window[0], window[1], stroke, dash);
        }
        if closed && points.len() >= 3 {
            let last = points[points.len() - 1];
            let first = points[0];
            self.draw_dashed_line(last, first, stroke, dash);
        }
    }

    /// Draw a filled polygon.
    ///
    /// Takes `&[Point]` rather than `Vec<Point>` (same rationale as
    /// [`Self::draw_path`]). The emitted `PathPrimitive` carries `commands`
    /// in local space and the current context transform as its
    /// per-primitive transform (ADR-003 / C1 Phase 5).
    #[inline]
    pub fn fill_polygon(&mut self, points: &[Point], color: Color) {
        if points.len() < 3 || color.is_transparent() {
            return;
        }
        let mut commands = Vec::with_capacity(points.len() + 1);
        let mut iter = points.iter().copied();
        if let Some(first) = iter.next() {
            commands.push(PathCommand::MoveTo(first));
            for p in iter {
                commands.push(PathCommand::LineTo(p));
            }
            commands.push(PathCommand::Close);
        }
        let transform = self.current_transform;
        self.add(Primitive::Path(
            PathPrimitive::new(commands)
                .transform(transform)
                .fill(color),
        ));
    }

    /// Draw a path primitive with the current transform composed.
    ///
    /// The path's existing `transform` field maps its local commands into
    /// element space; the current context transform then maps element →
    /// world. Composed local-FIRST (`current.then(&path.transform)`, the
    /// `push_transform` convention — `a.then(b)` applies `b` first);
    /// commands stay in their original local space (ADR-003 / C1
    /// Phase 5). The reversed order ran the world offset through the
    /// path's local scale, so a scaled glyph emitted inside a translated
    /// element landed far outside it.
    #[inline]
    pub fn draw_path_primitive(&mut self, path: &PathPrimitive) {
        let mut prim = path.clone();
        prim.transform = self.current_transform.then(&path.transform);
        if prim.is_visible() {
            self.add(Primitive::Path(prim));
        }
    }

    /// Draw a closed silhouette from raw path commands with optional fill and
    /// stroke. Unlike `draw_path`/`fill_polygon` (which take `&[Point]`), this
    /// accepts a `PathCommand` list so curved corners (`QuadTo`/`CubicTo`) are
    /// expressible — e.g. the overlay callout's rounded-rect-with-notch
    /// silhouette. Commands are local-space; the current transform is carried
    /// on the primitive. Non-zero fill rule. Culled if neither fill nor stroke
    /// is visible.
    #[inline]
    pub fn fill_path(
        &mut self,
        commands: &[PathCommand],
        fill: Option<Color>,
        stroke: Option<Stroke>,
    ) {
        let transform = self.current_transform;
        let mut path = PathPrimitive::new(commands.to_vec())
            .transform(transform)
            .fill_rule(FillRule::NonZero);
        path.fill = fill;
        path.stroke = stroke;
        if path.is_visible() {
            self.add(Primitive::Path(path));
        }
    }

    /// Emit the callout silhouette's drop shadow as a rounded-rect shadow of
    /// the panel **body** (`body_bounds` + `radii`), without the beak. The
    /// renderer shadows rounded rects, not arbitrary paths, so a callout's lift
    /// is cast from its body rect (the ~8px beak's own shadow is omitted —
    /// negligible in the gap). Emit BEFORE the outline path. Delegates to
    /// `draw_shadow`, inheriting sharp/blurred routing and the current
    /// transform; culled if invisible.
    #[inline]
    pub fn draw_silhouette_shadow(
        &mut self,
        body_bounds: Rect,
        radii: CornerRadii,
        shadow: Shadow,
    ) {
        self.draw_shadow(body_bounds, radii, shadow);
    }

    /// Draw a primitive with the current transform applied.
    #[inline]
    pub fn draw_primitive(&mut self, primitive: &Primitive) {
        let transformed = if self.current_transform.is_identity() {
            primitive.clone()
        } else {
            primitive.transformed(&self.current_transform)
        };
        self.add(transformed);
    }
}
