//! KUI's pixel oracle: draw records rasterized on the CPU by tiny-skia, to
//! judge the renderer's frames against.
//!
//! [`render`] draws a [`Scene`]'s [`Item`]s in painter's order onto a
//! canvas stored as the renderer's sRGB target stores texels, and
//! [`OracleFrame::compare`] measures a renderer frame against it by
//! [`PixelClass`], under an [`OracleTolerance`].
//!
//! Each record's device-space shape is derived as the renderer's vertex
//! shaders derive it (the row's affine, pixel-fixed widths, snapping); its
//! coverage then comes from tiny-skia's scan converter, a renderer the
//! shaders share no code with. Only what this crate's tests and
//! `kui-render`'s pixel tests draw is covered: quads (fill, radii, inset
//! border, shadow), lines (width, caps, dashes) and glyphs (a coverage
//! raster placed, filtered under a transformed row, and tinted:
//! [`render_with_glyphs`]) and series draws (lines, areas and areas with a
//! line, from their ranges' points: [`render_with_ranges`], worked out by
//! the series rule on thin columns, not by tiny-skia). Each record is
//! clipped to its row's device box ([`RowResolved::clip_box`]) as the
//! shaders clip it: what it adds to a pixel is multiplied by the pixel's
//! share inside the box ([`clip_share`]), the exact area of the pixel
//! inside it.
//!
//! An outline's coverage is tiny-skia's own anti-aliasing, four rows and
//! four columns a pixel, unless [`render_sampled`] asks for
//! [`Sampling::Fine`]: the outline drawn [`FINE`] times larger and each
//! pixel the mean of its parts there, for shapes whose every pixel is an
//! edge, such as shallow lines a pixel wide. A tolerance can bound the mean
//! difference of the edge pixels beside the worst one
//! ([`OracleTolerance::edge_mean`]): an error that spreads without growing
//! fails it.
//!
//! The crate depends on `kui-records`, `kui-types` and tiny-skia only:
//! never on the framework or the renderer it judges.

mod canvas;
mod compare;
mod glyph;
mod line;
mod quad;
mod series;

use image::RgbaImage;
use kui_records::{
    DashEntry, GlyphRec, LineRec, PaletteEntry, QuadRec, Record, RowResolved, SeriesDrawRec, flags,
};

pub use canvas::{
    Canvas, Coverage, FINE, PixelRect, Sampling, clip_share, decode, encode, paint_linear, unorm,
};
pub use compare::{OracleFailure, OracleReport, OracleTolerance, PixelClass, delta};
pub use glyph::{GlyphSlot, Glyphs};
pub use series::{SERIES_COLUMNS, SeriesRange};

use crate::quad::Edge;

/// What a frame is drawn with: its size, its clear colour and the tables
/// records index.
#[derive(Clone, Copy, Debug)]
pub struct Scene<'a> {
    /// Device pixels across.
    pub width: u32,
    /// Device pixels down.
    pub height: u32,
    /// The colour the frame starts as: linear, premultiplied RGBA.
    pub clear: [f32; 4],
    /// The palette colour words name.
    pub palette: &'a [PaletteEntry],
    /// The resolved rows, by row index; a record whose row is missing
    /// draws nothing.
    pub rows: &'a [RowResolved],
    /// The dash table, by dash id; a missing id is solid.
    pub dashes: &'a [DashEntry],
}

/// One record to draw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Item {
    /// A quad: a rounded rect with an inset border, or a shadow.
    Quad(QuadRec),
    /// A line segment.
    Line(LineRec),
    /// A glyph, drawn from its slot ([`render_with_glyphs`]).
    Glyph(GlyphRec),
    /// A series draw, from its range ([`render_with_ranges`]).
    Series(SeriesDrawRec),
}

impl From<QuadRec> for Item {
    fn from(quad: QuadRec) -> Self {
        Self::Quad(quad)
    }
}

impl From<LineRec> for Item {
    fn from(line: LineRec) -> Self {
        Self::Line(line)
    }
}

impl From<SeriesDrawRec> for Item {
    fn from(draw: SeriesDrawRec) -> Self {
        Self::Series(draw)
    }
}

impl From<GlyphRec> for Item {
    fn from(glyph: GlyphRec) -> Self {
        Self::Glyph(glyph)
    }
}

/// The oracle's frame and each of its pixels' class.
#[derive(Clone, Debug)]
pub struct OracleFrame {
    image: RgbaImage,
    classes: Vec<PixelClass>,
}

impl OracleFrame {
    /// The frame, in RGBA order.
    pub const fn image(&self) -> &RgbaImage {
        &self.image
    }

    /// Pixel `(x, y)`'s class.
    ///
    /// # Panics
    ///
    /// When `(x, y)` is outside the frame.
    pub fn class(&self, x: u32, y: u32) -> PixelClass {
        assert!(x < self.image.width() && y < self.image.height());
        self.classes[(y * self.image.width() + x) as usize]
    }

    /// How far `actual` (in R, G, B, A order: a BGRA target's texels are
    /// swizzled first) is from this frame.
    ///
    /// # Panics
    ///
    /// When the two differ in size.
    pub fn compare(&self, actual: &RgbaImage, tolerance: OracleTolerance) -> OracleReport {
        compare::compare(&self.image, &self.classes, actual, tolerance)
    }
}

/// Draw `items` in order over `scene`'s clear colour.
///
/// Glyphs draw nothing (they have no slots: [`render_with_glyphs`]), and
/// with no window scale no row is on scale, so a line snapping only on
/// scale does not snap.
pub fn render(scene: &Scene<'_>, items: &[Item]) -> OracleFrame {
    render_with_glyphs(scene, &Glyphs::default(), items)
}

/// As [`render`], glyph records drawn from `glyphs`' slots at its scale,
/// the window's scale for the lines that snap only on scale.
pub fn render_with_glyphs(scene: &Scene<'_>, glyphs: &Glyphs<'_>, items: &[Item]) -> OracleFrame {
    render_sampled(scene, glyphs, items, Sampling::Native)
}

/// As [`render_with_glyphs`], with each quad's and line's anti-aliased
/// outline sampled as `sampling` says.
///
/// Hard edges are sampled at pixel centres either way, and shadows and
/// glyphs are drawn as [`render_with_glyphs`] draws them.
pub fn render_sampled(
    scene: &Scene<'_>,
    glyphs: &Glyphs<'_>,
    items: &[Item],
    sampling: Sampling,
) -> OracleFrame {
    render_with_ranges(scene, glyphs, &[], items, sampling)
}

/// As [`render_sampled`], each series draw read from `ranges` by its range
/// index (a range past them draws nothing).
pub fn render_with_ranges(
    scene: &Scene<'_>,
    glyphs: &Glyphs<'_>,
    ranges: &[SeriesRange<'_>],
    items: &[Item],
    sampling: Sampling,
) -> OracleFrame {
    let frame = PixelRect::frame(scene.width, scene.height);
    let mut canvas = Canvas::new(frame);
    for y in 0..frame.bottom {
        for x in 0..frame.right {
            canvas.store(x, y, scene.clear);
        }
    }
    for item in items {
        match item {
            Item::Quad(quad) => draw_quad(&mut canvas, scene, quad, sampling),
            Item::Line(line) => draw_line(&mut canvas, scene, glyphs.scale, line, sampling),
            Item::Glyph(glyph) => draw_glyph(&mut canvas, scene, glyphs, glyph),
            Item::Series(draw) => series::draw_series(&mut canvas, scene, ranges, draw),
        }
    }
    let image = canvas.to_image();
    let classes = compare::classify(&image);
    OracleFrame { image, classes }
}

fn draw_quad(canvas: &mut Canvas, scene: &Scene<'_>, quad: &QuadRec, sampling: Sampling) {
    let Some(row) = scene.rows.get(quad.row() as usize) else {
        return;
    };
    let Some(shape) = quad::shape(quad, row) else {
        return;
    };
    let opacity = row.opacity;
    let fill = paint_linear(quad.fill_paint(), scene.palette);
    match shape.edge {
        Edge::Shadow(sigma) => {
            let mut coverage = shape.shadow(sigma, canvas.area());
            coverage.clip(row.clip_box);
            canvas.paint(&coverage, fill.map(|c| c * opacity));
            return;
        }
        Edge::InsetShadow {
            sigma,
            offset,
            spread,
        } => {
            let mut coverage = shape.inset_shadow(sigma, offset, spread, canvas.area());
            coverage.clip(row.clip_box);
            canvas.paint(&coverage, fill.map(|c| c * opacity));
            // A mirrored pair: the second shadow at the negated offset, in
            // colour word 1, painted over the first as a second record would.
            if quad.is_inset_pair() {
                let mirror = paint_linear(quad.mirror_paint(), scene.palette);
                let mut coverage =
                    shape.inset_shadow(sigma, [-offset[0], -offset[1]], spread, canvas.area());
                coverage.clip(row.clip_box);
                canvas.paint(&coverage, mirror.map(|c| c * opacity));
            }
            return;
        }
        Edge::Soft | Edge::Hard => {}
    }
    let fill_end = shape
        .gradient
        .map(|g| (g, paint_linear(quad.gradient_end_paint(), scene.palette)));
    let border = if shape.border > 0.0 {
        paint_linear(quad.border_paint(), scene.palette)
    } else {
        [0.0; 4]
    };
    // The border over the fill, composited per pixel, then blended once:
    // as the fragment shader does.
    let (outer, inner) = shape.coverages(canvas.area(), sampling);
    let area = outer.area();
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let cover = outer.at(x, y);
            if cover <= 0.0 {
                continue;
            }
            let inside = clip_share(x, y, row.clip_box);
            if inside <= 0.0 {
                continue;
            }
            let pixel_fill = if let Some((g, end)) = fill_end {
                let t = shape.gradient_t(x, y, g);
                [
                    fill[0] + (end[0] - fill[0]) * t,
                    fill[1] + (end[1] - fill[1]) * t,
                    fill[2] + (end[2] - fill[2]) * t,
                    fill[3] + (end[3] - fill[3]) * t,
                ]
            } else {
                fill
            };
            let ring = (cover - inner.at(x, y)).max(0.0);
            let over = 1.0 - border[3] * ring;
            let mut out = [0.0; 4];
            for ((value, b), f) in out.iter_mut().zip(border).zip(pixel_fill) {
                *value = (b * ring + f * cover * over) * opacity * inside;
            }
            canvas.blend_premultiplied(x, y, out);
        }
    }
}

fn draw_glyph(canvas: &mut Canvas, scene: &Scene<'_>, glyphs: &Glyphs<'_>, glyph: &GlyphRec) {
    let Some(row) = scene.rows.get(glyph::row(glyph) as usize) else {
        return;
    };
    let Some(drawn) = glyph::drawn(glyph, row, glyphs, canvas.area()) else {
        return;
    };
    let literal = glyph.flags() & flags::LIT0 != 0;
    let color = paint_linear(glyph.color().decode(literal), scene.palette).map(|c| c * row.opacity);
    match drawn {
        glyph::Drawn::Coverage(mut coverage) => {
            coverage.clip(row.clip_box);
            canvas.paint(&coverage, color);
        }
        // Its own colour, faded by the paint's alpha and the row's opacity
        // (the paint's colour is not used), and by its share in the clip.
        glyph::Drawn::Rgba(placed) => {
            let area = placed.area().intersect(canvas.area());
            for y in area.top..area.bottom {
                for x in area.left..area.right {
                    let share = clip_share(x, y, row.clip_box);
                    let texel = placed.at(x, y);
                    if share > 0.0 && texel[3] > 0.0 {
                        canvas.blend_premultiplied(x, y, texel.map(|c| color[3] * c * share));
                    }
                }
            }
        }
    }
}

fn draw_line(
    canvas: &mut Canvas,
    scene: &Scene<'_>,
    scale: f32,
    line: &LineRec,
    sampling: Sampling,
) {
    let Some(row) = scene.rows.get(line.row() as usize) else {
        return;
    };
    let Some(shape) = line::shape(line, row, scene.dashes, scale) else {
        return;
    };
    let color = paint_linear(line.color_paint(), scene.palette).map(|c| c * row.opacity);
    let mut coverage = shape.coverage(canvas.area(), sampling);
    coverage.clip(row.clip_box);
    canvas.paint(&coverage, color);
}

#[cfg(test)]
mod tests {
    use kui_records::{LineCap, Paint, RowIndex, SlotFormat};
    use kui_types::Color;

    use super::*;

    fn palette() -> [PaletteEntry; 3] {
        [
            PaletteEntry::default(),
            PaletteEntry::from_color(Color::rgb(255, 0, 0)),
            PaletteEntry::from_color(Color::rgb(0, 0, 255)),
        ]
    }

    fn scene<'a>(palette: &'a [PaletteEntry], rows: &'a [RowResolved]) -> Scene<'a> {
        Scene {
            width: 16,
            height: 16,
            clear: [0.0; 4],
            palette,
            rows,
            dashes: &DashEntry::BUILT_IN,
        }
    }

    #[test]
    fn a_bordered_quad_draws_its_border_over_its_fill() {
        let palette = palette();
        let rows = [RowResolved::IDENTITY];
        let quad = QuadRec::new([2.0, 2.0, 12.0, 12.0], Paint::slot(1), RowIndex::ZERO)
            .with_border(Paint::slot(2), 2.0);
        let frame = render(&scene(&palette, &rows), &[quad.into()]);
        assert_eq!(frame.image().get_pixel(7, 7).0, [255, 0, 0, 255], "fill");
        assert_eq!(frame.image().get_pixel(2, 7).0, [0, 0, 255, 255], "border");
        assert_eq!(frame.image().get_pixel(0, 0).0, [0; 4], "clear");
        assert_eq!(frame.class(7, 7), PixelClass::Interior);
        assert_eq!(frame.class(4, 7), PixelClass::Edge, "next to the border");
    }

    #[test]
    fn rows_place_and_fade_records_and_a_missing_row_draws_nothing() {
        let palette = palette();
        let moved = RowResolved::new(
            [[1.0, 0.0], [0.0, 1.0], [4.0, 0.0]],
            0.5,
            RowResolved::IDENTITY.clip,
            RowResolved::UNCLIPPED_BOX,
        );
        let rows = [RowResolved::IDENTITY, moved];
        let quad = QuadRec::new(
            [0.0, 0.0, 4.0, 4.0],
            Paint::slot(2),
            RowIndex::new(1).expect("a small index"),
        );
        let lost = QuadRec::new(
            [0.0, 0.0, 4.0, 4.0],
            Paint::slot(1),
            RowIndex::new(9).expect("a small index"),
        );
        let frame = render(&scene(&palette, &rows), &[quad.into(), lost.into()]);
        assert_eq!(frame.image().get_pixel(5, 1).0, [0, 0, 188, 128]);
        assert_eq!(frame.image().get_pixel(1, 1).0, [0; 4]);
    }

    #[test]
    fn a_line_is_painted_in_its_colour_and_a_report_compares_a_frame() {
        let palette = palette();
        let rows = [RowResolved::IDENTITY];
        let line = LineRec::new([2.0, 8.0], [14.0, 8.0], 2.0, Paint::slot(1), RowIndex::ZERO)
            .with_cap(LineCap::Butt);
        let frame = render(&scene(&palette, &rows), &[line.into()]);
        assert_eq!(frame.image().get_pixel(8, 7).0, [255, 0, 0, 255]);
        assert_eq!(frame.image().get_pixel(8, 9).0, [0; 4]);
        let same = frame.compare(frame.image(), OracleTolerance::EXACT);
        assert!(same.passed && same.worst_edge == 0, "{same}");
        let mut shifted = frame.image().clone();
        shifted.put_pixel(8, 9, image::Rgba([255, 0, 0, 255]));
        assert!(!frame.compare(&shifted, OracleTolerance::LINE_EDGES).passed);
    }
    #[test]
    fn a_glyph_places_its_texels_from_its_snapped_origin_and_bearing() {
        let palette = palette();
        let rows = [RowResolved::IDENTITY];
        // 3 × 2 texels: 255, 0, 128 / 0, 255, 0.
        let coverage = [255, 0, 128, 0, 255, 0];
        let slots = [GlyphSlot {
            generation: 4,
            size: [3, 2],
            bearing: [1, -2],
            format: SlotFormat::Coverage,
            pixels: &coverage,
        }];
        let glyphs = Glyphs {
            scale: 1.0,
            slots: &slots,
        };
        let slot = kui_records::SlotRef::new(0, 4).unwrap();
        let glyph = GlyphRec::new([5.4, 6.6], slot, Paint::slot(1), RowIndex::ZERO)
            .with_common_flags(flags::SNAP);
        let frame = render_with_glyphs(&scene(&palette, &rows), &glyphs, &[glyph.into()]);
        // The origin snaps to (5, 7); the raster's top-left is (6, 5).
        assert_eq!(frame.image().get_pixel(6, 5).0, [255, 0, 0, 255]);
        assert_eq!(frame.image().get_pixel(7, 5).0, [0; 4]);
        assert_eq!(frame.image().get_pixel(8, 5).0[3], 128);
        assert_eq!(frame.image().get_pixel(7, 6).0, [255, 0, 0, 255]);
        assert_eq!(
            frame.image().get_pixel(5, 5).0,
            [0; 4],
            "left of the raster"
        );
        let stale = GlyphRec::new([5.4, 6.6], slot.reused(), Paint::slot(1), RowIndex::ZERO);
        let none = render_with_glyphs(&scene(&palette, &rows), &glyphs, &[stale.into()]);
        assert!(
            none.image().pixels().all(|p| p.0 == [0; 4]),
            "a stale record"
        );
        let plain = render(&scene(&palette, &rows), &[glyph.into()]);
        assert!(plain.image().pixels().all(|p| p.0 == [0; 4]), "no slots");
    }

    #[test]
    fn a_row_clip_scales_what_each_kind_adds_by_each_pixels_share() {
        // Each kind alone over a clear frame, on an open row and on a row
        // of the same affine clipped to a box that ends a quarter, a half
        // and three quarters into pixels: each clipped texel is the open
        // one times the pixel's share of the box (to the byte), and the
        // box crosses every kind's pixels.
        let palette = palette();
        let clip = [3.25, 2.0, 9.5, 12.75];
        let rows = [
            RowResolved::IDENTITY,
            RowResolved::new(RowResolved::IDENTITY.affine, 1.0, 0, clip),
        ];
        let coverage = [255, 200, 120, 60, 255, 0, 30, 255, 90];
        let slots = [GlyphSlot {
            generation: 1,
            size: [3, 3],
            bearing: [0, 0],
            format: SlotFormat::Coverage,
            pixels: &coverage,
        }];
        let glyphs = Glyphs {
            scale: 1.0,
            slots: &slots,
        };
        let slot = kui_records::SlotRef::new(0, 1).unwrap();
        let items = |row: RowIndex| -> [Item; 5] {
            [
                QuadRec::new([1.0, 1.0, 15.0, 15.0], Paint::slot(1), row)
                    .with_radii([3.0; 4])
                    .into(),
                QuadRec::new([1.6, 0.4, 14.2, 15.3], Paint::slot(1), row)
                    .with_border(Paint::slot(2), 3.0)
                    .into(),
                QuadRec::shadow([4.0, 4.0, 12.0, 12.0], Paint::slot(2), 2.0, 1.0, row).into(),
                LineRec::new([0.5, 3.0], [15.0, 13.5], 2.5, Paint::slot(2), row).into(),
                GlyphRec::new([8.0, 11.0], slot, Paint::slot(1), row).into(),
            ]
        };
        let cut_row = RowIndex::new(1).unwrap();
        for (open, cut) in items(RowIndex::ZERO).into_iter().zip(items(cut_row)) {
            let draw = |item: Item| render_with_glyphs(&scene(&palette, &rows), &glyphs, &[item]);
            let (open_frame, cut_frame) = (draw(open), draw(cut));
            let mut crossed = 0;
            for (x, y, texel) in cut_frame.image().enumerate_pixels() {
                let share = clip_share(x as i32, y as i32, clip);
                let [r, g, b, a] = open_frame.image().get_pixel(x, y).0;
                let want = [
                    encode(decode(r) * share),
                    encode(decode(g) * share),
                    encode(decode(b) * share),
                    unorm(f32::from(a) / 255.0 * share),
                ];
                for (got, want) in texel.0.into_iter().zip(want) {
                    assert!(
                        got.abs_diff(want) <= 1,
                        "{open:?} at ({x}, {y}): {:?} for {want:?}",
                        texel.0
                    );
                }
                crossed += u32::from(share > 0.0 && share < 1.0 && a > 0);
            }
            assert!(
                crossed > 0,
                "{open:?}: the box's edge crosses no drawn pixel"
            );
        }
        assert_eq!(clip_share(3, 5, clip), 0.75);
        assert_eq!(clip_share(9, 12, clip), 0.5 * 0.75);
        assert_eq!(clip_share(2, 5, clip), 0.0);
        assert_eq!(clip_share(5, 5, RowResolved::UNCLIPPED_BOX), 1.0);
    }

    #[test]
    fn a_zoomed_glyph_filters_its_texels_and_covers_its_mapped_box() {
        let palette = palette();
        // Twice the window's scale: each texel covers 2 × 2 pixels.
        let rows = [RowResolved::new(
            [[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]],
            1.0,
            RowResolved::IDENTITY.clip,
            RowResolved::UNCLIPPED_BOX,
        )];
        let coverage = [255; 16];
        let slots = [GlyphSlot {
            generation: 1,
            size: [4, 4],
            bearing: [0, 0],
            format: SlotFormat::Coverage,
            pixels: &coverage,
        }];
        let glyphs = Glyphs {
            scale: 1.0,
            slots: &slots,
        };
        let slot = kui_records::SlotRef::new(0, 1).unwrap();
        let glyph = GlyphRec::new([2.0, 2.0], slot, Paint::slot(1), RowIndex::ZERO);
        let frame = render_with_glyphs(&scene(&palette, &rows), &glyphs, &[glyph.into()]);
        // The raster maps to (4, 4)..(12, 12); inside, every tap is 1.
        assert_eq!(frame.image().get_pixel(5, 5).0, [255, 0, 0, 255]);
        assert_eq!(frame.image().get_pixel(10, 10).0, [255, 0, 0, 255]);
        // At the edge the filter blends with the zero past the raster; a
        // pixel whose centre maps outside the raster's box is not covered.
        let edge = frame.image().get_pixel(4, 8).0[3];
        assert!(edge > 0 && edge < 255, "{edge}");
        assert_eq!(frame.image().get_pixel(3, 8).0, [0; 4]);
        assert_eq!(frame.image().get_pixel(2, 8).0, [0; 4]);
    }

    #[test]
    fn a_near_singular_glyph_draws_nothing() {
        // x squashed to 1e-19 of a pixel: an inverse past the bound. Taken
        // as it is, the column at x = 2.5 maps to q.x = 0, inside the box.
        let palette = palette();
        let rows = [RowResolved::new(
            [[1.0e-19, 0.0], [0.0, 1.0], [2.5, 2.0]],
            1.0,
            RowResolved::IDENTITY.clip,
            RowResolved::UNCLIPPED_BOX,
        )];
        let coverage = [255; 16];
        let slots = [GlyphSlot {
            generation: 1,
            size: [4, 4],
            bearing: [0, 0],
            format: SlotFormat::Coverage,
            pixels: &coverage,
        }];
        let glyphs = Glyphs {
            scale: 1.0,
            slots: &slots,
        };
        let slot = kui_records::SlotRef::new(0, 1).unwrap();
        let glyph = GlyphRec::new([0.0, 0.0], slot, Paint::slot(1), RowIndex::ZERO);
        let frame = render_with_glyphs(&scene(&palette, &rows), &glyphs, &[glyph.into()]);
        assert!(frame.image().pixels().all(|p| p.0 == [0; 4]));
    }

    #[test]
    fn a_quarter_turned_glyph_lands_where_the_turn_puts_its_texels() {
        // A quarter turn clockwise on the device (y down): the raster's x
        // axis runs down, its y axis to the left. A 3 x 1 raster lit only at
        // its first texel, at device (10, 10): its box is x 9..10, y
        // 10..13, and only the pixel at (9, 10) reads the lit texel, at its
        // centre (the taps (0, 0) with weight 1). A transposed or mirrored
        // inverse lights another pixel or none.
        let palette = palette();
        let rows = [RowResolved::new(
            [[0.0, 1.0], [-1.0, 0.0], [10.0, 10.0]],
            1.0,
            RowResolved::IDENTITY.clip,
            RowResolved::UNCLIPPED_BOX,
        )];
        let coverage = [255, 0, 0];
        let slots = [GlyphSlot {
            generation: 1,
            size: [3, 1],
            bearing: [0, 0],
            format: SlotFormat::Coverage,
            pixels: &coverage,
        }];
        let glyphs = Glyphs {
            scale: 1.0,
            slots: &slots,
        };
        let slot = kui_records::SlotRef::new(0, 1).unwrap();
        let glyph = GlyphRec::new([0.0, 0.0], slot, Paint::slot(1), RowIndex::ZERO);
        let frame = render_with_glyphs(&scene(&palette, &rows), &glyphs, &[glyph.into()]);
        let image = frame.image();
        assert_eq!(image.get_pixel(9, 10).0, [255, 0, 0, 255]);
        for (x, y) in (0..image.width()).flat_map(|x| (0..image.height()).map(move |y| (x, y))) {
            if (x, y) != (9, 10) && (x, y) != (9, 11) {
                assert_eq!(image.get_pixel(x, y).0, [0; 4], "({x}, {y})");
            }
        }
        // (9, 11) reads texel 1 at its centre: 0.
        assert_eq!(image.get_pixel(9, 11).0[3], 0);
    }

    #[test]
    fn fine_sampling_draws_a_shallow_line_at_its_exact_area() {
        let palette = palette();
        let rows = [RowResolved::IDENTITY];
        let scene = Scene {
            width: 64,
            height: 24,
            ..scene(&palette, &rows)
        };
        let (a, b) = ([4.0f32, 10.3], [58.0f32, 12.2]);
        let line = LineRec::new(a, b, 1.0, Paint::slot(1), RowIndex::ZERO).with_cap(LineCap::Butt);
        let (dx, dy) = (f64::from(b[0] - a[0]), f64::from(b[1] - a[1]));
        let centre = [f64::from(a[0] + b[0]) * 0.5, f64::from(a[1] + b[1]) * 0.5];
        let corners = canvas::tests::slab(centre, dy.atan2(dx).to_degrees(), dx.hypot(dy), 1.0);
        // Each pixel's alpha byte against its exact share: the worst, in
        // bytes, under either sampling.
        let worst = |sampling| {
            let frame = render_sampled(&scene, &Glyphs::default(), &[line.into()], sampling);
            let mut worst = 0.0f64;
            for (x, y, pixel) in frame.image().enumerate_pixels() {
                let exact = canvas::tests::exact_share(&corners, x as i32, y as i32);
                worst = worst.max((f64::from(pixel.0[3]) - exact * 255.0).abs());
            }
            worst
        };
        let (fine, native) = (worst(Sampling::Fine), worst(Sampling::Native));
        // The canvas's own bound plus the byte's rounding.
        assert!(
            fine <= canvas::tests::FINE_WORST + 1.0,
            "fine {fine:.2}, native {native:.2}"
        );
        assert!(native > fine, "fine {fine:.2}, native {native:.2}");
        assert_eq!(
            render(&scene, &[line.into()]).image(),
            render_sampled(&scene, &Glyphs::default(), &[line.into()], Sampling::Native).image(),
            "render is native sampling"
        );
    }

    #[test]
    fn fine_sampling_leaves_hard_edges_and_whole_pixels_as_they_were() {
        let palette = palette();
        let rows = [RowResolved::IDENTITY];
        let scene = scene(&palette, &rows);
        let both = |items: &[Item]| {
            let glyphs = Glyphs::default();
            (
                render_sampled(&scene, &glyphs, items, Sampling::Native),
                render_sampled(&scene, &glyphs, items, Sampling::Fine),
            )
        };
        // A snapped quad with no radii is hard: sampled at pixel centres.
        let hard = QuadRec::new([2.3, 2.6, 12.4, 11.5], Paint::slot(1), RowIndex::ZERO)
            .with_common_flags(flags::SNAP);
        let (native, fine) = both(&[hard.into()]);
        assert_eq!(native.image(), fine.image());
        // A rounded quad: only its edge pixels move (an interior pixel by a
        // stored byte at most, where a sliver tiny-skia's own samples miss
        // touches it).
        let round = QuadRec::new([2.3, 2.6, 13.4, 12.5], Paint::slot(2), RowIndex::ZERO)
            .with_radii([3.0; 4]);
        let (native, fine) = both(&[round.into()]);
        let mut edges_moved = 0;
        for (x, y, pixel) in native.image().enumerate_pixels() {
            let moved = delta(pixel.0, fine.image().get_pixel(x, y).0);
            if native.class(x, y) == PixelClass::Interior {
                assert!(moved <= 1, "({x}, {y}) is inside or outside: {moved}");
            }
            edges_moved += u32::from(moved > 0);
        }
        assert!(edges_moved > 0, "the two samplings agree on every edge");
    }
}
