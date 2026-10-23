//! Every primitive and group effect onto the oracle's canvas.
//!
//! Each shape takes tiny-skia's coverage (`raster`) and blends it in kui's
//! colour model (`canvas`). Positions are physical pixels: logical ones
//! times the scale. Where kui's code and its intent differ, this draws the
//! intent:
//! - a group's clip intersects the one it is drawn under (kui replaces it);
//! - an effect group applies its own clip (kui ignores it);
//! - a mask group multiplies its content by the mask's alpha (kui draws the
//!   content and skips the mask).

use std::sync::Mutex;

use kui::layout::{CornerRadii, Point, Rect, Size, Transform2D};
use kui::render::{
    BackdropBlurPrimitive, CirclePrimitive, FillRule as PathFillRule, GroupEffect, GroupPrimitive,
    LinePrimitive, PathCommand, PathPrimitive, Primitive, RectPrimitive, StaticGraphicPrimitive,
    TextPrimitive, placed_text_glyphs,
};
use kui::style::{Color, Paint};
use kui::text::TextSystem;
use kui::{GraphicFit, GraphicQuality};
use resvg::tiny_skia::{self, FillRule, Path, PathBuilder};
use resvg::usvg;

use super::OracleError;
use super::blur;
use super::canvas::{Canvas, PixelRect, decode, linear_color};
use super::raster::{
    Coverage, inner_stroke_path, mark_line_fringe, oval_path, rect_path, rounded_rect_path,
    stroke_path,
};

/// Draws a primitive stream onto a canvas, marking LineAA's fringe.
pub(super) struct Painter<'a> {
    text_system: &'a Mutex<TextSystem>,
    scale: f32,
    frame: PixelRect,
    fringe: &'a mut [bool],
    /// How far the blurs a primitive is drawn inside spread it.
    fringe_spread: f32,
    /// Where those blurs can carry a line's fringe into the frame: the
    /// frame, cut by each one's composite clip outset by the spread of
    /// the blurs it is drawn inside.
    fringe_within: PixelRect,
}

impl<'a> Painter<'a> {
    pub(super) fn new(
        text_system: &'a Mutex<TextSystem>,
        scale: f32,
        frame: PixelRect,
        fringe: &'a mut [bool],
    ) -> Self {
        Self {
            text_system,
            scale,
            frame,
            fringe,
            fringe_spread: 0.0,
            fringe_within: frame,
        }
    }

    /// Draw `primitives` in order onto `canvas`, within `clip`.
    pub(super) fn draw_all(
        &mut self,
        canvas: &mut Canvas,
        primitives: &[Primitive],
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        primitives
            .iter()
            .try_for_each(|primitive| self.draw(canvas, primitive, clip))
    }

    fn draw(
        &mut self,
        canvas: &mut Canvas,
        primitive: &Primitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        match primitive {
            Primitive::Rect(rect) => self.rect(canvas, rect, clip),
            Primitive::Circle(circle) => {
                self.circle(canvas, circle, clip);
                Ok(())
            }
            Primitive::Line(line) => self.line(canvas, line, clip),
            Primitive::Path(path) => self.path(canvas, path, clip),
            Primitive::Text(text) => self.text(canvas, text, clip),
            Primitive::Group(group) => self.group(canvas, group, clip),
            Primitive::StaticGraphic(graphic) => self.static_graphic(canvas, graphic, clip),
            Primitive::BackdropBlur(backdrop) => self.backdrop_blur(canvas, backdrop, clip),
            Primitive::Shadow(_) => Err(OracleError::Unsupported("a shadow")),
            Primitive::Image(_) => Err(OracleError::Unsupported("an image")),
            Primitive::Shader(_) => Err(OracleError::Unsupported("a shader primitive")),
        }
    }

    fn rect(
        &mut self,
        canvas: &mut Canvas,
        rect: &RectPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        translation_only(&rect.transform)?;
        let bounds = self.physical(rect.world_bounds());
        let rounded = corners(rect.corner_radii)
            .iter()
            .any(|radius| *radius > 0.0);
        let radii = self.radii(rect.corner_radii, bounds);
        if let Some(paint) = rect.fill.as_ref().filter(|paint| !paint.is_transparent()) {
            let Paint::Solid(color) = paint else {
                return Err(OracleError::Unsupported("a gradient paint"));
            };
            let coverage = if rounded {
                rounded_rect_path(bounds, radii).map_or_else(Coverage::empty, |path| {
                    Coverage::fill(&path, FillRule::Winding, canvas.area())
                })
            } else {
                Coverage::sharp_rect(PixelRect::covered_by(bounds).intersect(canvas.area()))
            };
            paint_coverage(canvas, &coverage, *color, clip);
        }
        if let Some(stroke) = rect.stroke.filter(|stroke| !stroke.is_none()) {
            let width = stroke.width * self.scale;
            let (outline, rule) = if rounded {
                (inner_stroke_path(bounds, radii, width), FillRule::EvenOdd)
            } else {
                let centred = rect_path(bounds).and_then(|path| stroke_path(&path, width, &stroke));
                (centred, FillRule::Winding)
            };
            if let Some(outline) = outline {
                let coverage = Coverage::fill(&outline, rule, canvas.area());
                paint_coverage(canvas, &coverage, stroke.color, clip);
            }
        }
        Ok(())
    }

    fn circle(&self, canvas: &mut Canvas, circle: &CirclePrimitive, clip: PixelRect) {
        let bounds = [
            (circle.center.x - circle.radius_x) * self.scale,
            (circle.center.y - circle.radius_y) * self.scale,
            (circle.center.x + circle.radius_x) * self.scale,
            (circle.center.y + circle.radius_y) * self.scale,
        ];
        let Some(oval) = oval_path(bounds) else {
            return;
        };
        if let Some(fill) = circle.fill.filter(|color| !color.is_transparent()) {
            let coverage = Coverage::fill(&oval, FillRule::Winding, canvas.area());
            paint_coverage(canvas, &coverage, fill, clip);
        }
        if let Some(stroke) = circle.stroke.filter(|stroke| !stroke.is_none())
            && let Some(outline) = stroke_path(&oval, stroke.width * self.scale, &stroke)
        {
            let coverage = Coverage::fill(&outline, FillRule::Winding, canvas.area());
            paint_coverage(canvas, &coverage, stroke.color, clip);
        }
    }

    fn line(
        &mut self,
        canvas: &mut Canvas,
        line: &LinePrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        translation_only(&line.transform)?;
        if line.stroke.is_none() {
            return Ok(());
        }
        if line.dash.is_some_and(|dash| !dash.is_solid()) {
            return Err(OracleError::Unsupported("a dashed line"));
        }
        let from = self.point(line.world_start());
        let to = self.point(line.world_end());
        let width = line.stroke.width * self.scale;
        if (to[0] - from[0]).hypot(to[1] - from[1]) < 1e-3 {
            return Ok(());
        }
        let mut builder = PathBuilder::new();
        builder.move_to(from[0], from[1]);
        builder.line_to(to[0], to[1]);
        if let Some(outline) = builder
            .finish()
            .and_then(|path| stroke_path(&path, width, &line.stroke))
        {
            let coverage = Coverage::fill(&outline, FillRule::Winding, canvas.area());
            paint_coverage(canvas, &coverage, line.stroke.color, clip);
        }
        mark_line_fringe(
            self.fringe,
            self.frame,
            clip.outset(self.fringe_spread.ceil() as i32)
                .intersect(self.fringe_within),
            from,
            to,
            width / 2.0,
            self.fringe_spread,
        );
        Ok(())
    }

    fn path(
        &self,
        canvas: &mut Canvas,
        path: &PathPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        translation_only(&path.transform)?;
        let Some(shape) = self.path_shape(path) else {
            return Ok(());
        };
        if let Some(fill) = path.fill.filter(|color| !color.is_transparent()) {
            let rule = match path.fill_rule {
                PathFillRule::NonZero => FillRule::Winding,
                PathFillRule::EvenOdd => FillRule::EvenOdd,
            };
            paint_coverage(
                canvas,
                &Coverage::fill(&shape, rule, canvas.area()),
                fill,
                clip,
            );
        }
        if let Some(stroke) = path.stroke.filter(|stroke| !stroke.is_none()) {
            if stroke.dash.is_some_and(|dash| !dash.is_solid()) {
                return Err(OracleError::Unsupported("a dashed path stroke"));
            }
            if let Some(outline) = stroke_path(&shape, stroke.width * self.scale, &stroke) {
                let coverage = Coverage::fill(&outline, FillRule::Winding, canvas.area());
                paint_coverage(canvas, &coverage, stroke.color, clip);
            }
        }
        Ok(())
    }

    fn path_shape(&self, path: &PathPrimitive) -> Option<Path> {
        let offset = Point::new(path.transform.tx(), path.transform.ty());
        let at = |point: Point| self.point(Point::new(point.x + offset.x, point.y + offset.y));
        let mut builder = PathBuilder::new();
        for command in &path.commands {
            match *command {
                PathCommand::MoveTo(to) => {
                    let [x, y] = at(to);
                    builder.move_to(x, y);
                }
                PathCommand::LineTo(to) => {
                    let [x, y] = at(to);
                    builder.line_to(x, y);
                }
                PathCommand::QuadTo(control, to) => {
                    let ([cx, cy], [x, y]) = (at(control), at(to));
                    builder.quad_to(cx, cy, x, y);
                }
                PathCommand::CubicTo(first, second, to) => {
                    let ([ax, ay], [bx, by], [x, y]) = (at(first), at(second), at(to));
                    builder.cubic_to(ax, ay, bx, by, x, y);
                }
                PathCommand::Close => builder.close(),
            }
        }
        builder.finish()
    }

    fn text(
        &self,
        canvas: &mut Canvas,
        text: &TextPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        let (color, glyphs) = placed_text_glyphs(self.text_system, text, self.scale);
        let (rgb, alpha) = linear_color(color);
        for glyph in &glyphs {
            let raster = &glyph.raster;
            if raster.is_color {
                return Err(OracleError::Unsupported("a colour glyph"));
            }
            let width = raster.width as i32;
            let placed = PixelRect::new(
                glyph.left,
                glyph.top,
                glyph.left + width,
                glyph.top + raster.height as i32,
            );
            let area = placed.intersect(clip).intersect(canvas.area());
            for y in area.top..area.bottom {
                for x in area.left..area.right {
                    let index = ((y - glyph.top) * width + (x - glyph.left)) as usize;
                    let coverage = f32::from(raster.data[index]) / 255.0;
                    if coverage > 0.0 {
                        canvas.blend_straight(x, y, rgb, alpha * coverage);
                    }
                }
            }
        }
        Ok(())
    }

    /// A group within `clip` and its own clip. A group whose clip holds no
    /// pixel shows nothing, whatever it holds, so it draws no layer, marks
    /// no fringe and reports nothing it holds as unsupported.
    fn group(
        &mut self,
        canvas: &mut Canvas,
        group: &GroupPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        let clip = group
            .clip
            .map_or(clip, |rect| clip.intersect(self.clip_rect(rect)));
        if clip.is_empty() {
            return Ok(());
        }
        match &group.effect {
            None => self.draw_all(canvas, &group.primitives, clip),
            Some(
                GroupEffect::Composite
                | GroupEffect::DrawingGroup { .. }
                | GroupEffect::VectorSupersample(_),
            ) => {
                let layer = self.layer(clip, &group.primitives)?;
                canvas.composite(&layer, clip);
                Ok(())
            }
            Some(GroupEffect::Mask {
                mask_primitive_count,
            }) => {
                let split = (*mask_primitive_count as usize).min(group.primitives.len());
                let (mask, content) = group.primitives.split_at(split);
                let mut layer = self.layer(clip, content)?;
                layer.multiply_by_alpha_of(&self.layer(clip, mask)?);
                canvas.composite(&layer, clip);
                Ok(())
            }
            Some(GroupEffect::Blur(radius)) => {
                self.blur_group(canvas, &group.primitives, *radius, clip)
            }
            Some(GroupEffect::Shader { .. }) => {
                Err(OracleError::Unsupported("a shader effect group"))
            }
        }
    }

    /// `primitives` drawn on a transparent canvas over `area`, clipped to it.
    fn layer(&mut self, area: PixelRect, primitives: &[Primitive]) -> Result<Canvas, OracleError> {
        let mut layer = Canvas::new(area);
        self.draw_all(&mut layer, primitives, area)?;
        Ok(layer)
    }

    /// A blur group: its children on a layer that reaches as far past the
    /// clip as the blur does, blurred, then composited within the clip, so
    /// no fringe it spreads shows past the clip.
    fn blur_group(
        &mut self,
        canvas: &mut Canvas,
        primitives: &[Primitive],
        radius: f32,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        let radius = radius.clamp(0.0, GroupEffect::MAX_BLUR_RADIUS);
        if radius < 0.5 {
            return self.draw_all(canvas, primitives, clip);
        }
        let physical_radius = radius * self.scale;
        let reach = blur::reach(physical_radius);
        let (spread, within) = (self.fringe_spread, self.fringe_within);
        self.fringe_within = within.intersect(clip.outset(spread.ceil() as i32));
        self.fringe_spread += reach as f32;
        let layer = self.layer(clip.outset(reach + 1), primitives);
        self.fringe_spread = spread;
        self.fringe_within = within;
        let blurred = blur::gaussian(&layer?, physical_radius);
        canvas.composite(&blurred, clip);
        Ok(())
    }

    fn static_graphic(
        &self,
        canvas: &mut Canvas,
        graphic: &StaticGraphicPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        translation_only(&graphic.transform)?;
        if graphic.tint.is_some() {
            return Err(OracleError::Unsupported("a static-graphic tint"));
        }
        if !graphic.is_visible() {
            return Ok(());
        }
        let texture = Texture::render(graphic, self.scale)?;
        let bounds = self.physical(graphic.world_bounds());
        let [left, top, right, bottom] = bounds;
        let texels_per_pixel = (
            texture.width as f32 / (right - left),
            texture.height as f32 / (bottom - top),
        );
        let nearest = graphic.quality == GraphicQuality::Pixelated;
        let area = PixelRect::covered_by(bounds)
            .intersect(clip)
            .intersect(canvas.area());
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let at = (
                    (x as f32 + 0.5 - left) * texels_per_pixel.0,
                    (y as f32 + 0.5 - top) * texels_per_pixel.1,
                );
                let texel = texture.sample(at, nearest);
                canvas.blend_premultiplied(x, y, texel.map(|channel| channel * graphic.opacity));
            }
        }
        Ok(())
    }

    /// The canvas behind `backdrop` blurred and composited through the
    /// rounded rect's antialiased coverage.
    fn backdrop_blur(
        &self,
        canvas: &mut Canvas,
        backdrop: &BackdropBlurPrimitive,
        clip: PixelRect,
    ) -> Result<(), OracleError> {
        translation_only(&backdrop.transform)?;
        let radius = backdrop.radius.clamp(0.0, GroupEffect::MAX_BLUR_RADIUS);
        if !backdrop.is_visible() || radius < 0.5 {
            return Ok(());
        }
        let bounds = self.physical(backdrop.world_bounds());
        let Some(shape) = rounded_rect_path(bounds, self.radii(backdrop.corner_radii, bounds))
        else {
            return Ok(());
        };
        let coverage = Coverage::fill(&shape, FillRule::Winding, canvas.area());
        let blurred = blur::gaussian(canvas, radius * self.scale);
        let area = coverage.area().intersect(clip);
        for y in area.top..area.bottom {
            for x in area.left..area.right {
                let covered = coverage.at(x, y);
                if covered > 0.0 {
                    let source = blurred.linear(x, y).map(|channel| channel * covered);
                    canvas.blend_premultiplied(x, y, source);
                }
            }
        }
        Ok(())
    }

    /// A recorded clip in physical pixels: every pixel it touches.
    ///
    /// A bottom above the frame stays where it is. kui's `physical_clip`
    /// raises a negative bottom to its pass's top edge only so that it is
    /// not read as no clip, which leaves the clip empty in that pass; a
    /// blur's layer here reaches above the frame, where the clip still
    /// holds pixels.
    fn clip_rect(&self, clip: Rect) -> PixelRect {
        PixelRect::touched_by([
            clip.left() * self.scale,
            clip.top() * self.scale,
            clip.right() * self.scale,
            clip.bottom() * self.scale,
        ])
    }

    /// Corner radii in physical pixels, clamped to half the shorter side as
    /// `rounded_rect.wgsl` clamps them.
    fn radii(&self, radii: CornerRadii, bounds: [f32; 4]) -> [f32; 4] {
        let limit = ((bounds[2] - bounds[0]).min(bounds[3] - bounds[1]) / 2.0).max(0.0);
        corners(radii).map(|radius| (radius * self.scale).clamp(0.0, limit))
    }

    fn physical(&self, rect: Rect) -> [f32; 4] {
        [
            rect.left() * self.scale,
            rect.top() * self.scale,
            rect.right() * self.scale,
            rect.bottom() * self.scale,
        ]
    }

    fn point(&self, point: Point) -> [f32; 2] {
        [point.x * self.scale, point.y * self.scale]
    }
}

/// Top-left, top-right, bottom-right, bottom-left.
const fn corners(radii: CornerRadii) -> [f32; 4] {
    [
        radii.top_left,
        radii.top_right,
        radii.bottom_right,
        radii.bottom_left,
    ]
}

/// Blend `color` straight over `canvas` by `coverage`, within `clip`.
fn paint_coverage(canvas: &mut Canvas, coverage: &Coverage, color: Color, clip: PixelRect) {
    let (rgb, alpha) = linear_color(color);
    let area = coverage.area().intersect(clip).intersect(canvas.area());
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let covered = coverage.at(x, y);
            if covered > 0.0 {
                canvas.blend_straight(x, y, rgb, alpha * covered);
            }
        }
    }
}

fn translation_only(transform: &Transform2D) -> Result<(), OracleError> {
    if transform.is_translation_only() {
        Ok(())
    } else {
        Err(OracleError::Unsupported(
            "a transform other than a translation",
        ))
    }
}

/// A static graphic's texture as kui uploads it: resvg's pixmap at the
/// render plan's size, its texels sRGB-decoded on sampling.
struct Texture {
    width: u32,
    height: u32,
    texels: Vec<[f32; 4]>,
}

impl Texture {
    fn render(graphic: &StaticGraphicPrimitive, scale: f32) -> Result<Self, OracleError> {
        let document = &graphic.document;
        let tree = usvg::Tree::from_str(document.source_svg(), &usvg::Options::default())
            .map_err(|_| OracleError::Unsupported("an SVG usvg cannot parse"))?;
        let plan = document.render_plan(graphic.world_bounds().size, scale, graphic.quality);
        let (width, height) = (plan.physical_width, plan.physical_height);
        let mut pixmap = tiny_skia::Pixmap::new(width, height)
            .ok_or(OracleError::Unsupported("a static graphic with no pixels"))?;
        let target = Size::new(width as f32, height as f32);
        let transform = resvg_transform(document.size(), target, graphic.fit, scale);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        let texels = pixmap
            .data()
            .chunks_exact(4)
            .map(|texel| {
                [
                    decode(texel[0]),
                    decode(texel[1]),
                    decode(texel[2]),
                    f32::from(texel[3]) / 255.0,
                ]
            })
            .collect();
        Ok(Self {
            width,
            height,
            texels,
        })
    }

    /// The texel at column `x`, row `y`, clamped to the texture's edge.
    fn texel(&self, x: i32, y: i32) -> [f32; 4] {
        let column = x.clamp(0, self.width as i32 - 1) as usize;
        let row = y.clamp(0, self.height as i32 - 1) as usize;
        self.texels[row * self.width as usize + column]
    }

    /// The texture sampled at `at` (texel units, texel centres at .5):
    /// the nearest texel, or bilinear between the four around it.
    fn sample(&self, at: (f32, f32), nearest: bool) -> [f32; 4] {
        if nearest {
            return self.texel(at.0.floor() as i32, at.1.floor() as i32);
        }
        let (left, top) = ((at.0 - 0.5).floor(), (at.1 - 0.5).floor());
        let (across, down) = (at.0 - 0.5 - left, at.1 - 0.5 - top);
        let (column, row) = (left as i32, top as i32);
        let mix = |from: [f32; 4], to: [f32; 4], amount: f32| -> [f32; 4] {
            std::array::from_fn(|channel| from[channel] + (to[channel] - from[channel]) * amount)
        };
        let upper = mix(self.texel(column, row), self.texel(column + 1, row), across);
        let lower = mix(
            self.texel(column, row + 1),
            self.texel(column + 1, row + 1),
            across,
        );
        mix(upper, lower, down)
    }
}

/// kui's `static_graphic_resvg_transform` (`unified.rs`), which is private
/// to the renderer: how resvg draws the document into the texture.
fn resvg_transform(
    document_size: Size,
    target: Size,
    fit: GraphicFit,
    scale: f32,
) -> tiny_skia::Transform {
    match fit {
        GraphicFit::Contain | GraphicFit::Cover => {
            let width_scale = target.width / document_size.width;
            let height_scale = target.height / document_size.height;
            let fitted = if matches!(fit, GraphicFit::Cover) {
                width_scale.max(height_scale)
            } else {
                width_scale.min(height_scale)
            };
            let tx = (target.width - document_size.width * fitted) * 0.5;
            let ty = (target.height - document_size.height * fitted) * 0.5;
            tiny_skia::Transform::from_translate(tx, ty).pre_scale(fitted, fitted)
        }
        GraphicFit::Fill => tiny_skia::Transform::from_scale(
            target.width / document_size.width,
            target.height / document_size.height,
        ),
        GraphicFit::None => tiny_skia::Transform::from_scale(scale, scale),
    }
}
