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
//! border, shadow) and lines (width, caps, dashes). Row clips are not
//! applied.
//!
//! The crate depends on `kui-records`, `kui-types` and tiny-skia only:
//! never on the framework or the renderer it judges.

mod canvas;
mod compare;
mod line;
mod quad;

use image::RgbaImage;
use kui_records::{DashEntry, LineRec, PaletteEntry, QuadRec, Record, RowResolved};

pub use canvas::{Canvas, Coverage, PixelRect, decode, encode, paint_linear, unorm};
pub use compare::{OracleFailure, OracleReport, OracleTolerance, PixelClass, delta};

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
pub fn render(scene: &Scene<'_>, items: &[Item]) -> OracleFrame {
    let frame = PixelRect::frame(scene.width, scene.height);
    let mut canvas = Canvas::new(frame);
    for y in 0..frame.bottom {
        for x in 0..frame.right {
            canvas.store(x, y, scene.clear);
        }
    }
    for item in items {
        match item {
            Item::Quad(quad) => draw_quad(&mut canvas, scene, quad),
            Item::Line(line) => draw_line(&mut canvas, scene, line),
        }
    }
    let image = canvas.to_image();
    let classes = compare::classify(&image);
    OracleFrame { image, classes }
}

fn draw_quad(canvas: &mut Canvas, scene: &Scene<'_>, quad: &QuadRec) {
    let Some(row) = scene.rows.get(quad.row() as usize) else {
        return;
    };
    let Some(shape) = quad::shape(quad, row) else {
        return;
    };
    let opacity = row.opacity;
    let fill = paint_linear(quad.fill_paint(), scene.palette);
    if let Edge::Shadow(sigma) = shape.edge {
        let coverage = shape.shadow(sigma, canvas.area());
        canvas.paint(&coverage, fill.map(|c| c * opacity));
        return;
    }
    let border = if shape.border > 0.0 {
        paint_linear(quad.border_paint(), scene.palette)
    } else {
        [0.0; 4]
    };
    // The border over the fill, composited per pixel, then blended once:
    // as the fragment shader does.
    let (outer, inner) = shape.coverages(canvas.area());
    let area = outer.area();
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let cover = outer.at(x, y);
            if cover <= 0.0 {
                continue;
            }
            let ring = (cover - inner.at(x, y)).max(0.0);
            let over = 1.0 - border[3] * ring;
            let mut out = [0.0; 4];
            for ((value, b), f) in out.iter_mut().zip(border).zip(fill) {
                *value = (b * ring + f * cover * over) * opacity;
            }
            canvas.blend_premultiplied(x, y, out);
        }
    }
}

fn draw_line(canvas: &mut Canvas, scene: &Scene<'_>, line: &LineRec) {
    let Some(row) = scene.rows.get(line.row() as usize) else {
        return;
    };
    let Some(shape) = line::shape(line, row, scene.dashes) else {
        return;
    };
    let color = paint_linear(line.color_paint(), scene.palette).map(|c| c * row.opacity);
    canvas.paint(&shape.coverage(canvas.area()), color);
}

#[cfg(test)]
mod tests {
    use kui_records::{LineCap, Paint, RowIndex};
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
}
