//! tiny-skia's antialiased coverage of kui's shapes, and the fringe kui's
//! line pipeline draws beside a line.

use kui::style::{LineCap, LineJoin, Stroke};
use resvg::tiny_skia::{self, FillRule, Mask, Path, PathBuilder, Transform};

use super::canvas::PixelRect;

/// How far, in physical pixels, kui's line pipeline (LineAA) feathers a
/// line past either side of its stroke: kui's `LINE_AA_LUT_RANGE`.
///
/// tiny-skia draws no such fringe, so the oracle marks those pixels and does
/// not compare them (K4b-q). LineAA feathers no end, so outside a blur the
/// pixels at a line's ends are compared, and match only where an end lies
/// on a pixel edge
/// ([`OracleTolerance::LINE_EDGES`](super::OracleTolerance::LINE_EDGES)).
pub const LINE_FRINGE_PX: f32 = 1.5;

/// The control-point distance of a cubic that draws a quarter circle, per
/// unit of radius.
const KAPPA: f32 = 0.552_284_8;

/// How much of each pixel of an area a shape covers, 0 to 1.
pub(super) struct Coverage {
    area: PixelRect,
    values: Vec<u8>,
}

impl Coverage {
    pub(super) fn empty() -> Self {
        Self {
            area: PixelRect::new(0, 0, 0, 0),
            values: Vec::new(),
        }
    }

    pub(super) const fn area(&self) -> PixelRect {
        self.area
    }

    pub(super) fn at(&self, x: i32, y: i32) -> f32 {
        if !self.area.contains(x, y) {
            return 0.0;
        }
        let index = ((y - self.area.top) * self.area.width() + (x - self.area.left)) as usize;
        f32::from(self.values[index]) / 255.0
    }

    /// Full coverage of `area`: a sharp quad's pixels.
    pub(super) fn sharp_rect(area: PixelRect) -> Self {
        let len = (area.width() * area.height()) as usize;
        Self {
            area,
            values: vec![u8::MAX; len],
        }
    }

    /// tiny-skia's antialiased coverage of `path` filled with `rule`, over
    /// the pixels the path touches within `within`.
    pub(super) fn fill(path: &Path, rule: FillRule, within: PixelRect) -> Self {
        let bounds = path.bounds();
        let area =
            PixelRect::touched_by([bounds.left(), bounds.top(), bounds.right(), bounds.bottom()])
                .outset(1)
                .intersect(within);
        if area.is_empty() {
            return Self::empty();
        }
        let Some(mut mask) = Mask::new(area.width() as u32, area.height() as u32) else {
            return Self::empty();
        };
        mask.fill_path(
            path,
            rule,
            true,
            Transform::from_translate(-area.left as f32, -area.top as f32),
        );
        Self {
            area,
            values: mask.data().to_vec(),
        }
    }
}

/// A rect, `bounds` being left, top, right and bottom.
pub(super) fn rect_path(bounds: [f32; 4]) -> Option<Path> {
    let [left, top, right, bottom] = bounds;
    tiny_skia::Rect::from_ltrb(left, top, right, bottom).map(PathBuilder::from_rect)
}

/// The ellipse inscribed in `bounds`.
pub(super) fn oval_path(bounds: [f32; 4]) -> Option<Path> {
    let [left, top, right, bottom] = bounds;
    tiny_skia::Rect::from_ltrb(left, top, right, bottom).and_then(PathBuilder::from_oval)
}

/// A rounded rect. `radii` are top-left, top-right, bottom-right and
/// bottom-left, already clamped to half the shorter side.
pub(super) fn rounded_rect_path(bounds: [f32; 4], radii: [f32; 4]) -> Option<Path> {
    let mut builder = PathBuilder::new();
    push_rounded_rect(&mut builder, bounds, radii);
    builder.finish()
}

/// The ring a rounded rect's stroke of `width` draws: kui strokes inside
/// the rect, from its outline to the outline inset by `width`, whose radii
/// are the outer ones less `width`. Fill it with `FillRule::EvenOdd`.
pub(super) fn inner_stroke_path(bounds: [f32; 4], radii: [f32; 4], width: f32) -> Option<Path> {
    let [left, top, right, bottom] = bounds;
    let mut builder = PathBuilder::new();
    push_rounded_rect(&mut builder, bounds, radii);
    if right - left > 2.0 * width && bottom - top > 2.0 * width {
        push_rounded_rect(
            &mut builder,
            [left + width, top + width, right - width, bottom - width],
            radii.map(|radius| (radius - width).max(0.0)),
        );
    }
    builder.finish()
}

fn push_rounded_rect(builder: &mut PathBuilder, bounds: [f32; 4], radii: [f32; 4]) {
    let [left, top, right, bottom] = bounds;
    let [top_left, top_right, bottom_right, bottom_left] = radii;
    let short = |radius: f32| radius * (1.0 - KAPPA);
    builder.move_to(left + top_left, top);
    builder.line_to(right - top_right, top);
    if top_right > 0.0 {
        builder.cubic_to(
            right - short(top_right),
            top,
            right,
            top + short(top_right),
            right,
            top + top_right,
        );
    }
    builder.line_to(right, bottom - bottom_right);
    if bottom_right > 0.0 {
        builder.cubic_to(
            right,
            bottom - short(bottom_right),
            right - short(bottom_right),
            bottom,
            right - bottom_right,
            bottom,
        );
    }
    builder.line_to(left + bottom_left, bottom);
    if bottom_left > 0.0 {
        builder.cubic_to(
            left + short(bottom_left),
            bottom,
            left,
            bottom - short(bottom_left),
            left,
            bottom - bottom_left,
        );
    }
    builder.line_to(left, top + top_left);
    if top_left > 0.0 {
        builder.cubic_to(
            left,
            top + short(top_left),
            left + short(top_left),
            top,
            left + top_left,
            top,
        );
    }
    builder.close();
}

/// The outline of `path` stroked `width` wide, centred on it, with
/// `stroke`'s cap, join and miter limit. Solid: dashes are the caller's.
pub(super) fn stroke_path(path: &Path, width: f32, stroke: &Stroke) -> Option<Path> {
    let outline = tiny_skia::Stroke {
        width,
        miter_limit: stroke.miter_limit,
        line_cap: match stroke.line_cap {
            LineCap::Butt => tiny_skia::LineCap::Butt,
            LineCap::Round => tiny_skia::LineCap::Round,
            LineCap::Square => tiny_skia::LineCap::Square,
        },
        line_join: match stroke.line_join {
            LineJoin::Miter => tiny_skia::LineJoin::Miter,
            LineJoin::MiterClip => tiny_skia::LineJoin::MiterClip,
            LineJoin::Round => tiny_skia::LineJoin::Round,
            LineJoin::Bevel => tiny_skia::LineJoin::Bevel,
        },
        dash: None,
    };
    path.stroke(&outline, 1.0)
}

/// Mark in `fringe` (one flag per pixel of `frame`, row-major) the pixels
/// whose centres lie in the band LineAA feathers beside the line from
/// `from` to `to`: within `LINE_FRINGE_PX` past either side of its stroke
/// (`half_width` from the line) and between its ends, but outside the
/// stroke. LineAA's quad stops at the end points, and its cap distances
/// (`d_cap_a`, `d_cap_b`) are fully inside at every vertex, so a line ends
/// hard, whatever its cap, and nothing is feathered past an end. An end
/// off the pixel grid is compared all the same, and there the two differ:
/// LineAA cuts the end where pixel centres fall, and tiny-skia covers the
/// end's pixels by area.
///
/// A line inside a blur is spread by the blur's reach. With `spread` above
/// zero the band grows by it on every side, past the ends too, and takes
/// the stroke, since the blur mixes the fringe into it.
///
/// Only pixels in `within` are marked: the line's clip, outset by
/// `spread`, and no further than the clips the blurs around it are
/// composited within. A clip hides the fringe with the line, so kui draws
/// nothing of either past it.
pub(super) fn mark_line_fringe(
    fringe: &mut [bool],
    frame: PixelRect,
    within: PixelRect,
    from: [f32; 2],
    to: [f32; 2],
    half_width: f32,
    spread: f32,
) {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let length = dx.hypot(dy);
    if length < 1e-3 {
        return;
    }
    let (along_x, along_y) = (dx / length, dy / length);
    let reach = LINE_FRINGE_PX + spread;
    let outer = half_width + reach;
    let area = PixelRect::touched_by([
        from[0].min(to[0]) - outer,
        from[1].min(to[1]) - outer,
        from[0].max(to[0]) + outer,
        from[1].max(to[1]) + outer,
    ])
    .intersect(frame)
    .intersect(within);
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let offset = (x as f32 + 0.5 - from[0], y as f32 + 0.5 - from[1]);
            let along = offset.0 * along_x + offset.1 * along_y;
            let across = (offset.0 * along_y - offset.1 * along_x).abs();
            let in_band = (-spread..=length + spread).contains(&along) && across <= outer;
            let in_stroke = (0.0..=length).contains(&along) && across <= half_width;
            let marked = in_band && (spread > 0.0 || !in_stroke);
            if marked {
                fringe[((y - frame.top) * frame.width() + (x - frame.left)) as usize] = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui::style::Color;

    /// How far a quarter circle drawn as a cubic may cover a pixel
    /// differently from tiny-skia's own circle: tiny-skia samples coverage
    /// on a 4 x 4 grid in each pixel, so two flattenings of one arc may
    /// differ by a sample, and a mask stores a byte.
    const CIRCLE_TOLERANCE: f32 = 1.0 / 16.0 + 1.0 / 255.0;

    fn filled(path: Option<Path>, rule: FillRule) -> Coverage {
        Coverage::fill(&path.expect("a path"), rule, PixelRect::frame(16, 16))
    }

    #[test]
    fn a_rect_on_the_pixel_grid_covers_its_pixels_fully() {
        let coverage = filled(rect_path([1.0, 1.0, 3.0, 3.0]), FillRule::Winding);
        assert_eq!(coverage.at(1, 1), 1.0);
        assert_eq!(coverage.at(2, 2), 1.0);
        assert_eq!(coverage.at(0, 0), 0.0);
        assert_eq!(coverage.at(3, 3), 0.0);
    }

    #[test]
    fn a_sharp_rect_covers_its_pixels_and_an_oval_its_middle() {
        let sharp = Coverage::sharp_rect(PixelRect::new(1, 1, 3, 2));
        assert_eq!(sharp.area(), PixelRect::new(1, 1, 3, 2));
        assert_eq!(
            (sharp.at(1, 1), sharp.at(2, 1), sharp.at(3, 1)),
            (1.0, 1.0, 0.0)
        );
        let oval = filled(oval_path([0.0, 0.0, 8.0, 8.0]), FillRule::Winding);
        assert_eq!(oval.at(4, 4), 1.0);
        assert_eq!(oval.at(0, 0), 0.0, "outside the circle");
    }

    #[test]
    fn an_edge_through_a_pixel_s_middle_covers_half_of_it() {
        let coverage = filled(rect_path([0.0, 0.0, 2.5, 2.0]), FillRule::Winding);
        assert!(
            (coverage.at(2, 1) - 0.5).abs() <= 0.02,
            "{}",
            coverage.at(2, 1)
        );
    }

    #[test]
    fn a_rounded_rect_leaves_its_corner_pixel_empty() {
        let coverage = filled(
            rounded_rect_path([0.0, 0.0, 10.0, 10.0], [4.0; 4]),
            FillRule::Winding,
        );
        assert_eq!(coverage.at(0, 0), 0.0);
        assert_eq!(coverage.at(5, 5), 1.0);
        assert_eq!(coverage.at(5, 0), 1.0, "the straight top edge");

        // Each radius rounds its own corner: top-left, top-right,
        // bottom-right, bottom-left.
        let corners = [(0, 0), (9, 0), (9, 9), (0, 9)];
        for (rounded, corner) in corners.iter().enumerate() {
            let mut radii = [0.0; 4];
            radii[rounded] = 4.0;
            let coverage = filled(
                rounded_rect_path([0.0, 0.0, 10.0, 10.0], radii),
                FillRule::Winding,
            );
            for pixel in &corners {
                let expected = if pixel == corner { 0.0 } else { 1.0 };
                assert_eq!(
                    coverage.at(pixel.0, pixel.1),
                    expected,
                    "radii {radii:?}, pixel {pixel:?}"
                );
            }
        }

        // Radii of half the side draw the circle: each corner is a quarter
        // circle.
        let round = filled(
            rounded_rect_path([0.0, 0.0, 8.0, 8.0], [4.0; 4]),
            FillRule::Winding,
        );
        let circle = filled(oval_path([0.0, 0.0, 8.0, 8.0]), FillRule::Winding);
        let worst = (0..8)
            .flat_map(|y| (0..8).map(move |x| (x, y)))
            .map(|(x, y)| (round.at(x, y) - circle.at(x, y)).abs())
            .fold(0.0, f32::max);
        assert!(worst <= CIRCLE_TOLERANCE, "worst {worst}");
    }

    #[test]
    fn an_inner_stroke_lies_inside_the_rect() {
        let coverage = filled(
            inner_stroke_path([0.0, 0.0, 10.0, 10.0], [0.0; 4], 2.0),
            FillRule::EvenOdd,
        );
        assert_eq!(coverage.at(0, 5), 1.0);
        assert_eq!(coverage.at(1, 5), 1.0);
        assert_eq!(coverage.at(2, 5), 0.0);
        assert_eq!(coverage.at(9, 5), 1.0);

        let ring = filled(
            inner_stroke_path([0.0, 0.0, 20.0, 20.0], [8.0; 4], 2.0),
            FillRule::EvenOdd,
        );
        assert_eq!(ring.at(1, 10), 1.0, "beside a straight edge");
        assert_eq!(ring.at(0, 0), 0.0, "outside the outer corner");
        assert_eq!(
            ring.at(4, 4),
            0.0,
            "inside the inner corner, whose radius is the outer one less the width"
        );
    }

    #[test]
    fn a_sharp_stroke_is_centred_and_mitred() {
        let stroke = kui::style::Stroke::new(Color::BLACK, 4.0);
        let outline =
            rect_path([4.0, 4.0, 12.0, 12.0]).and_then(|path| stroke_path(&path, 4.0, &stroke));
        let coverage = filled(outline, FillRule::Winding);
        assert_eq!(coverage.at(2, 2), 1.0, "the outer corner");
        assert_eq!(coverage.at(1, 1), 0.0);
        assert_eq!(coverage.at(13, 8), 1.0);
        assert_eq!(coverage.at(7, 7), 0.0, "the inside");

        // The join, its miter limit and the cap are the kui stroke's.
        let solid = Stroke::new(Color::BLACK, 4.0);
        let corner = |line_join: LineJoin, miter_limit: f32| {
            let stroke = Stroke {
                line_join,
                miter_limit,
                ..solid
            };
            let outline =
                rect_path([4.0, 4.0, 12.0, 12.0]).and_then(|path| stroke_path(&path, 4.0, &stroke));
            filled(outline, FillRule::Winding).at(2, 2)
        };
        assert_eq!(corner(LineJoin::Miter, 1.0), 0.0, "a mitre past its limit");
        assert_eq!(corner(LineJoin::Bevel, 4.0), 0.0, "a bevel");
        for (join, limit) in [(LineJoin::Round, 4.0), (LineJoin::MiterClip, 1.0)] {
            let partial = corner(join, limit);
            assert!((0.1..0.9).contains(&partial), "{join:?}: {partial}");
        }

        let past_the_end = |line_cap: LineCap| {
            let mut builder = PathBuilder::new();
            builder.move_to(2.0, 8.0);
            builder.line_to(10.0, 8.0);
            let stroke = Stroke { line_cap, ..solid };
            let outline = builder
                .finish()
                .and_then(|path| stroke_path(&path, 4.0, &stroke));
            filled(outline, FillRule::Winding).at(11, 6)
        };
        assert_eq!(past_the_end(LineCap::Butt), 0.0, "a butt cap");
        assert_eq!(past_the_end(LineCap::Square), 1.0, "a square cap");
        let round = past_the_end(LineCap::Round);
        assert!((0.1..0.9).contains(&round), "a round cap: {round}");
    }

    #[test]
    fn a_line_s_fringe_is_the_band_past_its_stroke() {
        let frame = PixelRect::frame(8, 8);
        let mark = |from: [f32; 2], to: [f32; 2], spread: f32| {
            let mut fringe = vec![false; 64];
            mark_line_fringe(&mut fringe, frame, frame, from, to, 0.5, spread);
            fringe
        };
        let column = |fringe: &[bool], x: usize| -> Vec<usize> {
            (0..8).filter(|y| fringe[y * 8 + x]).collect()
        };
        let row = |fringe: &[bool], y: usize| -> Vec<usize> {
            (0..8).filter(|x| fringe[y * 8 + x]).collect()
        };

        let long = mark([0.0, 4.0], [8.0, 4.0], 0.0);
        assert_eq!(column(&long, 3), vec![2, 5], "column 3, beside the stroke");
        let long_blurred = mark([0.0, 4.0], [8.0, 4.0], 1.0);
        assert_eq!(
            column(&long_blurred, 3),
            vec![1, 2, 3, 4, 5, 6],
            "inside a blur"
        );

        // LineAA ends a line hard at its end points: no fringe past them.
        let short = mark([0.0, 4.0], [4.0, 4.0], 0.0);
        assert_eq!(
            row(&short, 2),
            vec![0, 1, 2, 3],
            "row 2, beside the stroke up to its end at x = 4"
        );
        assert_eq!(
            row(&short, 3),
            Vec::<usize>::new(),
            "row 3, the stroke and nothing past its end"
        );
        let short_blurred = mark([0.0, 4.0], [4.0, 4.0], 1.0);
        assert_eq!(
            row(&short_blurred, 3),
            vec![0, 1, 2, 3, 4],
            "a blur spreads the band past the end by its reach"
        );

        let upright = mark([4.0, 0.0], [4.0, 8.0], 0.0);
        assert_eq!(
            row(&upright, 3),
            vec![2, 5],
            "row 3, beside an upright line"
        );
    }
}
