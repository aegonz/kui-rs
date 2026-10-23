//! A CPU reference renderer for kui's primitive stream: the arbiter of the
//! pixel goldens.
//!
//! tiny-skia 0.12 computes each shape's antialiased coverage. The oracle
//! blends that coverage in kui's colour model: its canvas holds texels as
//! kui's `Rgba8UnormSrgb` targets hold them, geometry blends straight alpha
//! in linear light, and composites blend premultiplied. It so models what a
//! correct kui frame holds, not what another renderer would draw.
//!
//! - **Text** is kui's own glyph bitmaps, placed where kui places them
//!   (`kui::render::placed_text_glyphs`). The oracle checks how text is
//!   composited, not glyph shapes; the 2x text goldens guard those.
//! - **Blur** is `blur.wgsl`'s kernel on the CPU (tiny-skia has none).
//! - **Lines** are stroked by tiny-skia. kui's line pipeline feathers
//!   [`LINE_FRINGE_PX`] past a line's half width, which tiny-skia does not:
//!   those pixels are [`PixelClass::Fringe`] and are not compared (K4b-q).
//! - **Unsupported** ([`OracleError`]): shadows, images, shader primitives
//!   and shader effects, gradient paints, dashed lines and path strokes,
//!   colour glyphs, static-graphic tints, and transforms other than a
//!   translation on anything but text. A rect's or circle's stroke dash is
//!   ignored, as kui ignores it.
//!
//! [`OracleFrame::compare`] measures a kui frame against the oracle's by
//! pixel class and an [`OracleTolerance`].

mod blur;
mod canvas;
mod compare;
mod paint;
mod raster;

use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex};

use image::RgbaImage;
use kui::layout::Size;
use kui::render::Primitive;
use kui::text::TextSystem;

use canvas::{Canvas, PixelRect};
use paint::Painter;

pub use compare::{OracleFailure, OracleReport, OracleTolerance, PixelClass};
pub use raster::LINE_FRINGE_PX;

/// Draws primitive streams on the CPU.
pub struct OracleRenderer {
    text_system: Arc<Mutex<TextSystem>>,
}

impl OracleRenderer {
    /// An oracle that shapes text with `text_system`. Share the fonts of
    /// the renderer whose frames it judges.
    #[must_use]
    pub fn new(text_system: Arc<Mutex<TextSystem>>) -> Self {
        Self { text_system }
    }

    /// Draw `primitives` on a transparent frame of `logical_size` at
    /// `scale_factor`: `round(logical × scale)` physical pixels a side, at
    /// least one, the size `PixelRenderer` reads back.
    ///
    /// # Errors
    ///
    /// [`OracleError::Unsupported`] for a primitive the oracle cannot draw,
    /// unless it is in a group whose clip leaves it no pixel to draw on.
    pub fn render(
        &self,
        primitives: &[Primitive],
        logical_size: Size,
        scale_factor: f32,
    ) -> Result<OracleFrame, OracleError> {
        let width = (logical_size.width * scale_factor).round().max(1.0) as u32;
        let height = (logical_size.height * scale_factor).round().max(1.0) as u32;
        let frame = PixelRect::frame(width, height);
        let mut canvas = Canvas::new(frame);
        let mut fringe = vec![false; (width * height) as usize];
        Painter::new(&self.text_system, scale_factor, frame, &mut fringe).draw_all(
            &mut canvas,
            primitives,
            frame,
        )?;
        let image = canvas.to_image();
        let classes = compare::classify(&image, &fringe);
        Ok(OracleFrame { image, classes })
    }
}

/// The oracle's frame and the class of each of its pixels.
pub struct OracleFrame {
    image: RgbaImage,
    classes: Vec<PixelClass>,
}

impl OracleFrame {
    /// The frame.
    #[must_use]
    pub const fn image(&self) -> &RgbaImage {
        &self.image
    }

    /// The class of pixel `(x, y)`.
    #[must_use]
    pub fn class_at(&self, x: u32, y: u32) -> PixelClass {
        self.classes[(y * self.image.width() + x) as usize]
    }

    /// How far `actual`, a kui frame of the same primitives, is from this
    /// one under `tolerance`.
    ///
    /// # Panics
    ///
    /// When the two frames differ in size.
    #[must_use]
    pub fn compare(&self, actual: &RgbaImage, tolerance: OracleTolerance) -> OracleReport {
        compare::compare(&self.image, &self.classes, actual, tolerance)
    }
}

/// Why the oracle cannot draw a stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OracleError {
    /// A primitive or effect the oracle does not model.
    Unsupported(&'static str),
}

impl fmt::Display for OracleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(what) => write!(f, "the oracle cannot draw {what}"),
        }
    }
}

impl Error for OracleError {}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kui::layout::{CornerRadii, Point, Rect, Size, Transform2D};
    use kui::render::{
        BackdropBlurPrimitive, CirclePrimitive, FillRule, GroupEffect, GroupPrimitive,
        LinePrimitive, PathCommand, PathPrimitive, Primitive, RectPrimitive, ShadowPrimitive,
        StaticGraphicPrimitive,
    };
    use kui::style::{Color, DashPattern, GradientStop, Paint, Shadow, Stroke, TextStyle};
    use kui::{GraphicDocument, GraphicFit, GraphicIntent, GraphicQuality};

    use super::*;

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLACK: [u8; 4] = [0, 0, 0, 255];
    const CLEAR: [u8; 4] = [0; 4];

    fn renderer() -> OracleRenderer {
        OracleRenderer::new(Arc::new(Mutex::new(crate::fonts::text_system())))
    }

    fn render(primitives: &[Primitive], width: u32, height: u32) -> OracleFrame {
        render_at(primitives, width, height, 1.0)
    }

    /// `primitives` on a `width` x `height` logical frame at `scale`.
    fn render_at(primitives: &[Primitive], width: u32, height: u32, scale: f32) -> OracleFrame {
        renderer()
            .render(primitives, Size::new(width as f32, height as f32), scale)
            .expect("the oracle draws these primitives")
    }

    fn pixel(frame: &OracleFrame, x: u32, y: u32) -> [u8; 4] {
        frame.image().get_pixel(x, y).0
    }

    /// Why the oracle cannot draw `primitive` on an 8 x 8 frame, if it cannot.
    fn unsupported(primitive: &Primitive) -> Option<OracleError> {
        renderer()
            .render(std::slice::from_ref(primitive), Size::new(8.0, 8.0), 1.0)
            .err()
    }

    #[test]
    fn a_sharp_rect_fills_the_pixels_whose_centres_it_covers() {
        let frame = render(
            &[Primitive::filled_rect(
                Rect::from_xywh(1.5, 1.0, 3.0, 2.0),
                Color::RED,
            )],
            6,
            4,
        );
        for y in 0..4 {
            for x in 0..6 {
                let inside = (1..4).contains(&x) && (1..3).contains(&y);
                assert_eq!(
                    pixel(&frame, x, y),
                    if inside { RED } else { CLEAR },
                    "({x}, {y})"
                );
            }
        }
    }

    /// A sharp rect far larger than the frame, as a scrolled page's
    /// background is, fills the frame: the oracle covers only the pixels
    /// it can draw on.
    #[test]
    fn a_sharp_rect_far_larger_than_the_frame_fills_it() {
        let frame = render(
            &[Primitive::filled_rect(
                Rect::from_xywh(-50_000.0, -50_000.0, 100_000.0, 100_000.0),
                Color::RED,
            )],
            4,
            4,
        );
        assert!(frame.image().pixels().all(|pixel| pixel.0 == RED));
    }

    #[test]
    fn a_rect_s_logical_bounds_are_scaled_to_physical_pixels() {
        let frame = render_at(
            &[Primitive::filled_rect(
                Rect::from_xywh(1.0, 1.0, 2.0, 1.0),
                Color::RED,
            )],
            4,
            3,
            2.0,
        );
        for y in 0..6 {
            for x in 0..8 {
                let inside = (2..6).contains(&x) && (2..4).contains(&y);
                assert_eq!(
                    pixel(&frame, x, y),
                    if inside { RED } else { CLEAR },
                    "({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn a_rounded_rect_is_filled_through_its_corner_arcs() {
        let rounded = RectPrimitive::new(Rect::from_xywh(0.0, 0.0, 10.0, 10.0))
            .corner_radius(4.0)
            .fill(Color::RED);
        let frame = render(&[Primitive::Rect(rounded)], 10, 10);
        assert_eq!(pixel(&frame, 0, 0), CLEAR, "outside the corner's arc");
        assert_eq!(pixel(&frame, 5, 0), RED, "on the straight top edge");
        assert_eq!(pixel(&frame, 5, 5), RED);
    }

    /// At 2x both rects span physical 4..12 and their strokes are 2 px
    /// wide. A sharp rect's stroke is centred on its edges; a rounded
    /// rect's lies inside them, and its corner arcs are 2 px.
    #[test]
    fn a_rounded_rect_strokes_inside_its_edges_and_a_sharp_one_on_them() {
        let stroke = Stroke::new(Color::BLACK, 1.0);
        let bounds = Rect::from_xywh(2.0, 2.0, 4.0, 4.0);
        let frame = |rect: RectPrimitive| render_at(&[Primitive::Rect(rect)], 8, 8, 2.0);
        let middle_row =
            |frame: &OracleFrame| -> Vec<u8> { (0..16).map(|x| pixel(frame, x, 8)[3]).collect() };
        let sharp = frame(RectPrimitive::new(bounds).stroke(stroke));
        let rounded = frame(RectPrimitive::new(bounds).corner_radius(1.0).stroke(stroke));
        let row = |covered: [u32; 4]| -> Vec<u8> {
            (0..16)
                .map(|x| if covered.contains(&x) { 255 } else { 0 })
                .collect()
        };
        assert_eq!(middle_row(&sharp), row([3, 4, 11, 12]));
        assert_eq!(middle_row(&rounded), row([4, 5, 10, 11]));
        let corner = pixel(&rounded, 4, 4)[3];
        assert!(
            (1..128).contains(&corner),
            "the corner pixel lies mostly outside a 2 px arc: {corner}"
        );
    }

    /// At 2x the ellipse spans physical x 4..28 and y 4..12, and the ring
    /// is a 2 px stroke centred on a circle of radius 6 about (16, 22).
    #[test]
    fn an_ellipse_fills_its_own_axes_and_a_circle_s_stroke_is_centred_on_it() {
        let ellipse = CirclePrimitive::ellipse(Point::new(8.0, 4.0), 6.0, 2.0).fill(Color::RED);
        let ring = CirclePrimitive::circle(Point::new(8.0, 11.0), 3.0)
            .stroke(Stroke::new(Color::BLACK, 1.0));
        let frame = render_at(
            &[Primitive::Circle(ellipse), Primitive::Circle(ring)],
            16,
            16,
            2.0,
        );
        assert_eq!(pixel(&frame, 8, 7), RED, "along the long axis");
        assert_eq!(pixel(&frame, 16, 1), CLEAR, "past the short axis");
        assert_eq!(pixel(&frame, 16, 16), BLACK, "on the ring");
        assert_eq!(pixel(&frame, 16, 22), CLEAR, "inside the ring");
    }

    #[test]
    fn a_path_is_filled_where_its_translation_puts_it_by_its_fill_rule() {
        let square = |near: f32, far: f32| {
            [
                PathCommand::MoveTo(Point::new(near, near)),
                PathCommand::LineTo(Point::new(far, near)),
                PathCommand::LineTo(Point::new(far, far)),
                PathCommand::LineTo(Point::new(near, far)),
                PathCommand::Close,
            ]
        };
        let filled = |rule: FillRule| {
            let commands = square(0.0, 6.0)
                .into_iter()
                .chain(square(2.0, 4.0))
                .collect();
            let path = PathPrimitive::new(commands)
                .fill(Color::RED)
                .fill_rule(rule)
                .transform(Transform2D::translate(1.0, 1.0));
            render(&[Primitive::Path(path)], 8, 8)
        };
        let non_zero = filled(FillRule::NonZero);
        assert_eq!(
            pixel(&non_zero, 0, 0),
            CLEAR,
            "moved off by the translation"
        );
        assert_eq!(pixel(&non_zero, 1, 1), RED);
        assert_eq!(pixel(&non_zero, 3, 3), RED, "both squares wind one way");
        let even_odd = filled(FillRule::EvenOdd);
        assert_eq!(pixel(&even_odd, 1, 1), RED);
        assert_eq!(pixel(&even_odd, 3, 3), CLEAR, "the inner square is a hole");
    }

    /// A 2 px stroke of the open path from (1, 4) to (7, 4): centred on
    /// it, so rows 3 and 4, and cut square at its ends.
    #[test]
    fn a_path_s_stroke_is_centred_on_it() {
        let path = PathPrimitive::open(vec![Point::new(1.0, 4.0), Point::new(7.0, 4.0)])
            .stroke(Stroke::new(Color::BLACK, 2.0));
        let frame = render(&[Primitive::Path(path)], 8, 8);
        for y in 0..8 {
            for x in 0..8 {
                let inside = (1..7).contains(&x) && (3..5).contains(&y);
                assert_eq!(
                    pixel(&frame, x, y),
                    if inside { BLACK } else { CLEAR },
                    "({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn a_translucent_rect_blends_in_linear_light() {
        let frame = render(
            &[
                Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 4.0, 4.0), Color::WHITE),
                Primitive::filled_rect(
                    Rect::from_xywh(0.0, 0.0, 4.0, 4.0),
                    Color::rgba(255, 0, 0, 128),
                ),
            ],
            4,
            4,
        );
        assert_eq!(pixel(&frame, 1, 1), [255, 187, 187, 255]);
    }

    #[test]
    fn a_compositing_group_draws_what_its_children_draw() {
        let marks = || {
            vec![
                Primitive::filled_rect(Rect::from_xywh(1.0, 1.0, 2.0, 2.0), Color::BLUE),
                Primitive::filled_rect(
                    Rect::from_xywh(5.0, 5.0, 2.0, 2.0),
                    Color::rgba(255, 0, 0, 128),
                ),
            ]
        };
        let inline = render(&marks(), 8, 8);
        let grouped = render(&[Primitive::compositing_group(marks())], 8, 8);
        assert_eq!(inline.image(), grouped.image());
    }

    #[test]
    fn a_mask_group_keeps_its_content_where_the_mask_is_opaque() {
        let mask = vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 4.0, 4.0),
            Color::WHITE,
        )];
        let content = vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 8.0, 4.0),
            Color::RED,
        )];
        let frame = render(&[Primitive::mask_group(mask, content)], 8, 4);
        assert_eq!(pixel(&frame, 1, 1), RED);
        assert_eq!(pixel(&frame, 6, 1), CLEAR);
    }

    #[test]
    fn a_blur_group_spreads_a_pixel_by_its_reach() {
        let dot = vec![Primitive::filled_rect(
            Rect::from_xywh(4.0, 4.0, 1.0, 1.0),
            Color::WHITE,
        )];
        let frame = render(&[Primitive::blur_group(dot, 1.0)], 9, 9);
        let alpha = |x, y| pixel(&frame, x, y)[3];
        assert_eq!(
            [alpha(4, 4), alpha(5, 4), alpha(5, 5), alpha(6, 4)],
            [158, 21, 3, 0]
        );
    }

    /// At 2x the dot is physical (8..10, 8..10) and the radius 2 px: the
    /// kernel reaches two pixels past the dot and no further.
    #[test]
    fn a_blur_s_radius_is_scaled_to_physical_pixels() {
        let dot = vec![Primitive::filled_rect(
            Rect::from_xywh(4.0, 4.0, 1.0, 1.0),
            Color::WHITE,
        )];
        let frame = render_at(&[Primitive::blur_group(dot, 1.0)], 9, 9, 2.0);
        let alpha = |x, y| pixel(&frame, x, y)[3];
        assert!(alpha(11, 8) > 0, "two pixels past the dot");
        assert_eq!(alpha(12, 8), 0, "three pixels past the dot");
    }

    /// The column one pixel left of the frame gives the first column its
    /// outer tap's weight, 0.1065: what lies past the frame within the
    /// blur's reach is drawn and blurred in.
    #[test]
    fn a_blur_spreads_what_lies_past_the_frame_into_it() {
        let column = vec![Primitive::filled_rect(
            Rect::from_xywh(-1.0, 0.0, 1.0, 9.0),
            Color::WHITE,
        )];
        let frame = render(&[Primitive::blur_group(column, 1.0)], 9, 9);
        assert_eq!(pixel(&frame, 0, 4), [92, 92, 92, 27]);
        assert_eq!(pixel(&frame, 1, 4), CLEAR);
    }

    #[test]
    fn a_backdrop_blur_changes_only_the_pixels_inside_its_bounds() {
        let frame = render(
            &[
                Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 4.0), Color::BLUE),
                Primitive::filled_rect(Rect::from_xywh(0.0, 4.0, 8.0, 4.0), Color::RED),
                Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                    Rect::from_xywh(2.0, 2.0, 4.0, 4.0),
                    CornerRadii::ZERO,
                    1.0,
                )),
            ],
            8,
            8,
        );
        assert_eq!(pixel(&frame, 0, 3), [0, 0, 255, 255]);
        assert_eq!(pixel(&frame, 7, 4), RED);
        // Where blue meets red inside the bounds: both, mixed.
        assert_eq!(pixel(&frame, 3, 3), [92, 0, 243, 255]);
    }

    /// At 2x blue meets red at physical row 8 and the radius is 2 px: the
    /// kernel brings red two rows up into the backdrop and no further.
    #[test]
    fn a_backdrop_blur_s_radius_is_scaled_to_physical_pixels() {
        let frame = render_at(
            &[
                Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 4.0), Color::BLUE),
                Primitive::filled_rect(Rect::from_xywh(0.0, 4.0, 8.0, 4.0), Color::RED),
                Primitive::BackdropBlur(BackdropBlurPrimitive::new(
                    Rect::from_xywh(2.0, 2.0, 4.0, 4.0),
                    CornerRadii::ZERO,
                    1.0,
                )),
            ],
            8,
            8,
            2.0,
        );
        assert!(pixel(&frame, 6, 6)[0] > 0, "two rows above the red");
        assert_eq!(
            pixel(&frame, 6, 5),
            [0, 0, 255, 255],
            "three rows above the red"
        );
    }

    fn graphic(svg: &str) -> Arc<GraphicDocument> {
        Arc::new(GraphicDocument::from_svg(svg, GraphicIntent::Artwork).expect("the SVG parses"))
    }

    /// The document's left half is red and its right half blue, texels 0
    /// to 3 and 4 to 7 of the 8 x 8 texture. Bounds at x = 0.5 put pixel
    /// 4's centre on the edge between texels 3 and 4, where bilinear
    /// sampling would mix the halves.
    #[test]
    fn a_pixelated_graphic_takes_the_nearest_texel_at_its_opacity() {
        let halves = graphic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="2" height="4" fill="red"/><rect x="2" width="2" height="4" fill="blue"/></svg>"#,
        );
        let drawn = StaticGraphicPrimitive::new(halves, Rect::from_xywh(0.5, 0.0, 8.0, 8.0))
            .quality(GraphicQuality::Pixelated)
            .opacity(0.5);
        let frame = render(&[Primitive::StaticGraphic(drawn)], 9, 8);
        assert_eq!(pixel(&frame, 3, 4), [188, 0, 0, 128], "red at half opacity");
        assert_eq!(
            pixel(&frame, 4, 4),
            [0, 0, 188, 128],
            "blue at half opacity, unmixed"
        );
    }

    /// A 4 x 2 document in 8 x 8 bounds at 2x, so a 16 x 16 texture:
    /// `Contain` scales it by 4 and centres it, `Cover` scales it by 8,
    /// `Fill` stretches it, and `None` scales it by the device scale from
    /// the top-left corner.
    #[test]
    fn each_fit_places_the_document_as_kui_does() {
        let wide = graphic(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="2"><rect width="4" height="2" fill="red"/></svg>"#,
        );
        let fits = [
            (GraphicFit::Contain, (0..16, 4..12)),
            (GraphicFit::Cover, (0..16, 0..16)),
            (GraphicFit::Fill, (0..16, 0..16)),
            (GraphicFit::None, (0..8, 0..4)),
        ];
        for (fit, (columns, rows)) in fits {
            let drawn =
                StaticGraphicPrimitive::new(Arc::clone(&wide), Rect::from_xywh(0.0, 0.0, 8.0, 8.0))
                    .fit(fit);
            let frame = render_at(&[Primitive::StaticGraphic(drawn)], 8, 8, 2.0);
            for y in 0..16 {
                for x in 0..16 {
                    let inside = columns.contains(&x) && rows.contains(&y);
                    assert_eq!(
                        pixel(&frame, x, y),
                        if inside { RED } else { CLEAR },
                        "{fit:?} at ({x}, {y})"
                    );
                }
            }
        }
    }

    #[test]
    fn a_line_s_fringe_is_not_compared() {
        let frame = render(
            &[Primitive::line(
                Point::new(0.0, 4.0),
                Point::new(8.0, 4.0),
                Stroke::new(Color::BLACK, 1.0),
            )],
            8,
            8,
        );
        assert_eq!(frame.class_at(3, 2), PixelClass::Fringe);
        assert_eq!(frame.class_at(3, 5), PixelClass::Fringe);
        assert_eq!(frame.class_at(3, 3), PixelClass::Edge);
        assert_eq!(frame.class_at(3, 0), PixelClass::Interior);
    }

    /// At 2x the line is at physical y = 8, its stroke 2 px wide (rows 7
    /// and 8) and its fringe 1.5 px past the stroke on either side.
    #[test]
    fn a_line_s_stroke_and_fringe_are_scaled_to_physical_pixels() {
        let frame = render_at(
            &[Primitive::line(
                Point::new(0.0, 4.0),
                Point::new(8.0, 4.0),
                Stroke::new(Color::BLACK, 1.0),
            )],
            8,
            8,
            2.0,
        );
        assert_eq!([pixel(&frame, 3, 7), pixel(&frame, 3, 8)], [BLACK; 2]);
        assert_eq!([pixel(&frame, 3, 6), pixel(&frame, 3, 9)], [CLEAR; 2]);
        assert_eq!(frame.class_at(3, 6), PixelClass::Fringe);
        assert_eq!(frame.class_at(3, 9), PixelClass::Fringe);
        assert_eq!(frame.class_at(3, 7), PixelClass::Edge);
        assert_eq!(frame.class_at(3, 3), PixelClass::Interior);
    }

    /// A blur spreads a line's fringe into its stroke and past it by the
    /// kernel's reach, so the blurred line's stroke is not compared. A line
    /// drawn after the blur group is not spread.
    #[test]
    fn a_blur_makes_its_line_s_stroke_fringe_and_no_later_line_s() {
        let stroke = Stroke::new(Color::BLACK, 1.0);
        let blurred = Primitive::blur_group(
            vec![Primitive::line(
                Point::new(0.0, 3.0),
                Point::new(8.0, 3.0),
                stroke,
            )],
            1.0,
        );
        let after = Primitive::line(Point::new(0.0, 9.0), Point::new(8.0, 9.0), stroke);
        let frame = render(&[blurred, after], 8, 12);
        assert_eq!(
            frame.class_at(3, 2),
            PixelClass::Fringe,
            "the blurred stroke"
        );
        assert_eq!(
            frame.class_at(3, 3),
            PixelClass::Fringe,
            "the blurred stroke"
        );
        assert_eq!(frame.class_at(3, 8), PixelClass::Edge, "the later stroke");
        assert_eq!(frame.class_at(3, 9), PixelClass::Edge, "the later stroke");
    }

    /// A clip hides a line's fringe with the line, so the pixels past the
    /// clip are compared. Inside a blur the fringe spreads past the clip
    /// by the kernel's reach, one pixel here, and no further. A blur under
    /// a clip is composited within that clip, so its spread fringe stops
    /// there, unless a blur around the clip spreads it on by its reach;
    /// a line drawn after such a blur is not held to its clip.
    #[test]
    fn a_line_s_fringe_is_marked_only_where_its_clip_lets_it_show() {
        let line = |y: f32| {
            Primitive::line(
                Point::new(0.0, y),
                Point::new(8.0, y),
                Stroke::new(Color::BLACK, 1.0),
            )
        };
        let rows_0_to_2 = Rect::from_xywh(0.0, 0.0, 8.0, 3.0);

        let clipped = Primitive::clipped_group(vec![line(4.0)], rows_0_to_2);
        let frame = render(&[clipped], 8, 8);
        assert_eq!(frame.class_at(3, 2), PixelClass::Fringe, "inside the clip");
        assert_eq!(
            frame.class_at(3, 5),
            PixelClass::Interior,
            "past the clip, where kui draws nothing of the line"
        );

        let blurred = Primitive::blur_group(
            vec![Primitive::clipped_group(vec![line(3.0)], rows_0_to_2)],
            1.0,
        );
        let frame = render(&[blurred], 8, 12);
        assert_eq!(
            frame.class_at(3, 3),
            PixelClass::Fringe,
            "one row past the clip, within the blur's reach"
        );
        assert_eq!(
            frame.class_at(3, 4),
            PixelClass::Edge,
            "two rows past the clip, beyond the blur's reach"
        );

        let under_a_clip = || {
            Primitive::clipped_group(
                vec![Primitive::blur_group(vec![line(4.0)], 1.0)],
                rows_0_to_2,
            )
        };
        let frame = render(&[under_a_clip(), line(9.0)], 8, 12);
        let rows: Vec<PixelClass> = (1..6).map(|y| frame.class_at(3, y)).collect();
        assert_eq!(
            rows,
            [
                PixelClass::Fringe,
                PixelClass::Fringe,
                PixelClass::Edge,
                PixelClass::Interior,
                PixelClass::Interior,
            ],
            "rows 1 to 5: the spread fringe inside the clip, nothing of it past"
        );
        assert_eq!(
            frame.class_at(3, 7),
            PixelClass::Fringe,
            "the later line's fringe, past the blur's clip"
        );

        let frame = render(&[Primitive::blur_group(vec![under_a_clip()], 1.0)], 8, 8);
        assert_eq!(
            frame.class_at(3, 3),
            PixelClass::Fringe,
            "one row past the clip, where the outer blur carries the composite"
        );
        assert_eq!(
            frame.class_at(3, 4),
            PixelClass::Edge,
            "two rows past the clip, beyond the outer blur's reach"
        );
    }

    /// A blur group whose clip lies past the frame's right edge shows
    /// nothing. Its line, at x = 8.5, spreads a fringe band over columns 5
    /// to 7, none of which the clip lets show, so none is marked. What a
    /// group clipped off the frame holds is not drawn, whether the group
    /// has an effect or not, so it is never unsupported.
    #[test]
    fn a_group_clipped_off_the_frame_draws_and_marks_nothing() {
        let off_the_frame = Rect::from_xywh(10.0, 0.0, 2.0, 8.0);
        let line = Primitive::line(
            Point::new(8.5, 0.0),
            Point::new(8.5, 8.0),
            Stroke::new(Color::BLACK, 1.0),
        );
        let group = GroupPrimitive::with_primitives(vec![line])
            .clip(off_the_frame)
            .effect(GroupEffect::Blur(1.0));
        let frame = render(&[Primitive::Group(group)], 8, 8);
        for y in 0..8 {
            for x in 0..8 {
                assert_eq!(pixel(&frame, x, y), CLEAR, "({x}, {y})");
                assert_eq!(frame.class_at(x, y), PixelClass::Interior, "({x}, {y})");
            }
        }

        let shadow = || {
            Primitive::Shadow(ShadowPrimitive::new(
                Rect::from_xywh(2.0, 2.0, 4.0, 4.0),
                CornerRadii::ZERO,
                Shadow::new(0.0, 0.0, 4.0, Color::BLACK),
            ))
        };
        let hidden = Primitive::clipped_group(vec![shadow()], off_the_frame);
        assert_eq!(unsupported(&hidden), None, "in a plain group");
        let blurred = GroupPrimitive::with_primitives(vec![shadow()])
            .clip(off_the_frame)
            .effect(GroupEffect::Blur(1.0));
        assert_eq!(
            unsupported(&Primitive::Group(blurred)),
            None,
            "in a blur group"
        );
    }

    #[test]
    fn a_clip_takes_every_pixel_it_touches() {
        let clipped = Primitive::clipped_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 8.0, 8.0),
                Color::RED,
            )],
            Rect::from_xywh(0.5, 0.5, 2.0, 2.0),
        );
        let frame = render(&[clipped], 8, 8);
        assert_eq!(pixel(&frame, 0, 0), RED);
        assert_eq!(pixel(&frame, 2, 2), RED);
        assert_eq!(pixel(&frame, 3, 3), CLEAR);
    }

    #[test]
    fn a_clip_above_the_surface_draws_nothing() {
        let clipped = Primitive::clipped_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, -4.0, 8.0, 8.0),
                Color::RED,
            )],
            Rect::from_xywh(0.0, -8.0, 8.0, 6.0),
        );
        let frame = render(&[clipped], 8, 8);
        assert!(frame.image().pixels().all(|pixel| pixel.0 == CLEAR));
    }

    /// A blur's layer reaches above the frame, so a clip there may end
    /// above row 0 and still hold pixels. White fills rows -2 and -1; the
    /// blur's reach is one pixel, so only row -1 reaches row 0.
    #[test]
    fn a_clip_that_ends_above_the_frame_keeps_its_bottom_inside_a_blur() {
        let blurred = |clip_bottom: f32| {
            let clipped = Primitive::clipped_group(
                vec![Primitive::filled_rect(
                    Rect::from_xywh(0.0, -2.0, 8.0, 4.0),
                    Color::WHITE,
                )],
                Rect::from_xywh(0.0, -8.0, 8.0, 8.0 + clip_bottom),
            );
            render(&[Primitive::blur_group(vec![clipped], 1.0)], 8, 8)
        };
        assert_eq!(
            pixel(&blurred(0.0), 3, 0),
            [92, 92, 92, 27],
            "a clip ending at row 0 keeps row -1, which the blur brings down"
        );
        assert!(
            blurred(-1.0).image().pixels().all(|pixel| pixel.0 == CLEAR),
            "a clip ending at row -1 keeps only row -2, which the blur does not reach"
        );
    }

    #[test]
    fn a_clip_inside_a_clip_draws_only_where_both_meet() {
        let inner = Primitive::clipped_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 8.0, 8.0),
                Color::RED,
            )],
            Rect::from_xywh(0.0, 0.0, 6.0, 6.0),
        );
        let outer = Primitive::clipped_group(vec![inner], Rect::from_xywh(2.0, 2.0, 6.0, 6.0));
        let frame = render(&[outer], 8, 8);
        assert_eq!(pixel(&frame, 1, 1), CLEAR, "outside the outer clip");
        assert_eq!(pixel(&frame, 3, 3), RED);
        assert_eq!(pixel(&frame, 7, 7), CLEAR, "outside the inner clip");
    }

    #[test]
    fn an_effect_group_draws_within_its_own_clip() {
        let group = GroupPrimitive::with_primitives(vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 8.0, 8.0),
            Color::RED,
        )])
        .clip(Rect::from_xywh(0.0, 0.0, 2.0, 2.0))
        .effect(GroupEffect::Composite);
        let frame = render(&[Primitive::Group(group)], 8, 8);
        assert_eq!(pixel(&frame, 1, 1), RED);
        assert_eq!(pixel(&frame, 3, 3), CLEAR);
    }

    #[test]
    fn a_clip_cuts_text() {
        let style = TextStyle::new().font_size(20.0).color(Color::BLUE);
        let text = Primitive::text("Fg", Point::new(2.0, 2.0), style);
        let whole = render(std::slice::from_ref(&text), 32, 32);
        let clipped = render(
            &[Primitive::clipped_group(
                vec![text],
                Rect::from_xywh(0.0, 0.0, 32.0, 12.0),
            )],
            32,
            32,
        );
        let drawn_below_the_clip =
            |frame: &OracleFrame| (12..32).any(|y| (0..32).any(|x| pixel(frame, x, y)[3] > 0));
        assert!(
            drawn_below_the_clip(&whole),
            "the glyphs reach below the clip"
        );
        assert!(!drawn_below_the_clip(&clipped));
        for y in 0..12 {
            for x in 0..32 {
                assert_eq!(pixel(&clipped, x, y), pixel(&whole, x, y), "({x}, {y})");
            }
        }
    }

    #[test]
    fn a_rotated_rect_is_unsupported() {
        let rotated = Primitive::filled_rect(Rect::from_xywh(2.0, 2.0, 4.0, 4.0), Color::RED)
            .transformed(&Transform2D::rotate(0.5));
        let error = renderer()
            .render(&[rotated], Size::new(8.0, 8.0), 1.0)
            .err();
        assert_eq!(
            error,
            Some(OracleError::Unsupported(
                "a transform other than a translation"
            ))
        );
    }

    #[test]
    fn what_the_oracle_does_not_model_is_unsupported() {
        let bounds = Rect::from_xywh(2.0, 2.0, 4.0, 4.0);
        let (from, to) = (Point::new(1.0, 1.0), Point::new(7.0, 7.0));
        let solid = Stroke::new(Color::BLACK, 1.0);
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="red"/></svg>"#;
        let graphic = Arc::new(
            GraphicDocument::from_svg(svg, GraphicIntent::Artwork).expect("the SVG parses"),
        );
        let path = PathPrimitive::open(vec![from, to]);
        let gradient = Paint::linear(
            0.0,
            [
                GradientStop::new(0.0, Color::RED),
                GradientStop::new(1.0, Color::BLUE),
            ],
        );
        let shadow = Shadow::new(0.0, 0.0, 4.0, Color::BLACK);
        let unmodelled = [
            (
                Primitive::Shadow(ShadowPrimitive::new(bounds, CornerRadii::ZERO, shadow)),
                "a shadow",
            ),
            (Primitive::filled_rect(bounds, gradient), "a gradient paint"),
            (
                Primitive::Line(LinePrimitive::dashed(
                    from,
                    to,
                    solid,
                    DashPattern::new(2.0, 2.0),
                )),
                "a dashed line",
            ),
            (
                Primitive::Path(
                    path.clone()
                        .stroke(Stroke::dashed(Color::BLACK, 1.0, 2.0, 2.0)),
                ),
                "a dashed path stroke",
            ),
            (
                Primitive::StaticGraphic(
                    StaticGraphicPrimitive::new(Arc::clone(&graphic), bounds).tint(Color::RED),
                ),
                "a static-graphic tint",
            ),
        ];
        for (primitive, what) in unmodelled {
            assert_eq!(
                unsupported(&primitive),
                Some(OracleError::Unsupported(what)),
                "{what}"
            );
        }

        let rotation = Transform2D::rotate(0.5);
        let upright = [
            ("a line", Primitive::line(from, to, solid)),
            ("a path", Primitive::Path(path.stroke(solid))),
            (
                "a backdrop blur",
                Primitive::BackdropBlur(BackdropBlurPrimitive::new(bounds, CornerRadii::ZERO, 2.0)),
            ),
            (
                "a static graphic",
                Primitive::StaticGraphic(StaticGraphicPrimitive::new(graphic, bounds)),
            ),
        ];
        for (what, primitive) in &upright {
            assert_eq!(unsupported(primitive), None, "{what}, upright");
            assert_eq!(
                unsupported(&primitive.transformed(&rotation)),
                Some(OracleError::Unsupported(
                    "a transform other than a translation"
                )),
                "{what}, rotated"
            );
        }
    }

    #[test]
    fn text_is_drawn_the_same_every_time() {
        let style = TextStyle::new().font_size(20.0).color(Color::BLUE);
        let text = [Primitive::text("Fg", Point::new(2.0, 2.0), style)];
        let first = render(&text, 32, 32);
        let second = render(&text, 32, 32);
        assert_eq!(first.image(), second.image());
        assert!(
            first
                .image()
                .pixels()
                .any(|pixel| pixel.0[2] > 128 && pixel.0[3] > 128),
            "the glyphs are drawn in blue"
        );
    }
}
