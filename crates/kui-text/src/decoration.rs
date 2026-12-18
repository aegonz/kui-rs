//! Underline and strikethrough: where macOS draws them, and where an
//! underline breaks for descender ink.
//!
//! [`DecorationGeometry::from_metrics`] is the rule TextKit 1 follows,
//! fitted on its PDF strokes over five faces at 5 to 48 pt
//! (`crates/kui-app/tests/data/coretext/FIT.md`): computed once per style,
//! in points, from the style's primary face, one position per line. The
//! engine reads the face's tables as CoreText reads them
//! ([`DecorationMetrics::of_face`]); kui-app's fit test calls the same rule
//! on CoreText's own metrics.
//!
//! The underline skips ink (`GlyphBounds::underline_cuts`): a glyph whose
//! outline reaches the stroke's band cuts it over the outline's x-extent
//! inside the band, widened on each side by the stroke's device thickness.
//! The strikethrough never does. Colour faces cut nothing, by face: every
//! glyph of a face with any colour glyphs (colour outlines or bitmaps),
//! its outline glyphs too, leaves the underline whole.

use swash::scale::ScaleContext;

/// A face's metrics in points at one size, as CoreText reads them: hhea's
/// ascender, descender and line gap (OS/2's `USE_TYPO_METRICS` ignored),
/// post's underline thickness and OS/2's x-height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecorationMetrics {
    /// hhea's ascender (`CTFontGetAscent`).
    pub ascent: f64,
    /// hhea's descender as a positive number (`CTFontGetDescent`).
    pub descent: f64,
    /// hhea's line gap (`CTFontGetLeading`); a negative gap reads 0.
    pub line_gap: f64,
    /// post's underline thickness (`CTFontGetUnderlineThickness`).
    pub underline_thickness: f64,
    /// OS/2's x-height (`CTFontGetXHeight`).
    pub x_height: f64,
}

/// One decoration line in points, y down from the baseline: the top edge
/// of a snapped stroke, or the centre of a hairline.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    /// Points from the baseline, down: a snapped stroke's top edge, a
    /// hairline's centre.
    pub offset: f32,
    /// Points.
    pub thickness: f32,
    /// The thickness the rule started from, in points, before a snapped
    /// stroke's ceil: post's underline thickness `T` for the underline,
    /// `r` for the strikethrough (lowered as the rule lowers them). A
    /// hairline's is its `thickness`. [`DecorationWeight::Thick`] is drawn
    /// from it.
    pub raw: f32,
    /// A hairline: drawn at its exact width and offset, never snapped to
    /// whole points. A snapped stroke's offset and thickness are whole
    /// points.
    pub hairline: bool,
}

impl Stroke {
    /// The device rows the stroke covers at `scale`, down from its
    /// whole-pixel baseline row: `[top, bottom)`, the stroke's band. A
    /// hairline's is its exact extent. A snapped stroke's is the rows a
    /// snapped line draws (`line.wgsl`): its device thickness rounded to
    /// whole pixels (halves up, at least 1), its centre on a pixel centre
    /// (odd widths) or edge (even), which at a whole scale is
    /// `[offset, offset + thickness]` times the scale.
    #[must_use]
    pub fn band(self, scale: f32) -> [f32; 2] {
        let (offset, thickness) = (self.offset * scale, self.thickness * scale);
        if self.hairline {
            return [offset - thickness * 0.5, offset + thickness * 0.5];
        }
        let width = (thickness + 0.5).floor().max(1.0);
        let centre = offset + thickness * 0.5;
        let centre = if (width as u32) & 1 == 1 {
            centre.floor() + 0.5
        } else {
            (centre + 0.5).floor()
        };
        [centre - width * 0.5, centre + width * 0.5]
    }
}

/// Where a style's underline and strikethrough go, in points
/// ([`DecorationGeometry::from_metrics`]). Scale-free: a display move
/// recomputes nothing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecorationGeometry {
    /// The underline.
    pub underline: Stroke,
    /// The strikethrough.
    pub strike: Stroke,
}

// Two 16-byte strokes (three `f32`s and a flag each); the engine keeps one
// a style in its table, `None` in the flag's niche.
const _: () = assert!(
    size_of::<DecorationGeometry>() == 32,
    "a style's geometry is 32 bytes"
);
const _: () = assert!(
    size_of::<Option<DecorationGeometry>>() == 32,
    "an unset geometry takes no more room"
);

/// The relative amount each input is lowered by before any rounding:
/// CoreText's values sit a hair under the exact table values (IBM Plex
/// Sans at 40 pt has a descent of 10.9998 where its hhea gives 11), and
/// the rule needs that side of each step.
const LOWER: f64 = 1e-5;
/// Below this thickness, in points, a stroke is a hairline.
const HAIRLINE_BELOW: f64 = 0.35;
/// Below this line descent, in points, the underline is a hairline.
const SHORT_DESCENT_BELOW: f64 = 2.0;
/// A hairline underline's centre, in floored descents below the baseline.
const HAIRLINE_CENTRE: f64 = 0.4723;
/// The strikethrough's thickness, per point of floored default line
/// height.
const STRIKE_PER_LINE: f64 = 0.04403;

impl DecorationGeometry {
    /// TextKit 1's rule (design note 1.13b, decision 11), from `metrics`.
    ///
    /// Each input is lowered by a relative 1e-5 first. `round(x)` is
    /// `floor(x + 0.5)`; `A`, `D`, `L`, `T` and `xh` are the metrics.
    /// - **Underline.** A hairline if `T < 0.35` or `round(D) + L < 2`: `T`
    ///   thick, centred `0.4723 × floor(D)` below the baseline. Otherwise
    ///   `t = ceil(T)` thick, its top `max(1, floor(D/2 − t/2 + e))` below
    ///   the baseline, with `e` 0.5 for a face with a line gap and 0
    ///   without (fitted on one face with a gap; provisional).
    /// - **Strikethrough.** `r = 0.04403 × floor(round(A) + round(D) + L)`.
    ///   A hairline if `r < 0.35`: `r` thick, centred `xh/2` above the
    ///   baseline. Otherwise `t = ceil(r)` thick, its top
    ///   `round(xh/2 + t/2)` above the baseline.
    #[must_use]
    pub fn from_metrics(metrics: &DecorationMetrics) -> Self {
        let lower = |x: f64| x * (1.0 - LOWER);
        let round = |x: f64| (x + 0.5).floor();
        let ascent = lower(metrics.ascent);
        let descent = lower(metrics.descent);
        let gap = lower(metrics.line_gap.max(0.0));
        let thickness = lower(metrics.underline_thickness);
        let x_height = lower(metrics.x_height);
        let underline = if thickness < HAIRLINE_BELOW || round(descent) + gap < SHORT_DESCENT_BELOW
        {
            Stroke {
                offset: (HAIRLINE_CENTRE * descent.floor()) as f32,
                thickness: thickness as f32,
                raw: thickness as f32,
                hairline: true,
            }
        } else {
            let t = thickness.ceil();
            let e = if gap > 0.0 { 0.5 } else { 0.0 };
            Stroke {
                offset: (descent / 2.0 - t / 2.0 + e).floor().max(1.0) as f32,
                thickness: t as f32,
                raw: thickness as f32,
                hairline: false,
            }
        };
        let r = STRIKE_PER_LINE * (round(ascent) + round(descent) + gap).floor();
        let strike = if r < HAIRLINE_BELOW {
            Stroke {
                offset: (-x_height / 2.0) as f32,
                thickness: r as f32,
                raw: r as f32,
                hairline: true,
            }
        } else {
            let t = r.ceil();
            Stroke {
                offset: -round(x_height / 2.0 + t / 2.0) as f32,
                thickness: t as f32,
                raw: r as f32,
                hairline: false,
            }
        };
        Self { underline, strike }
    }

    /// The stroke of `kind`.
    #[must_use]
    pub const fn stroke(&self, kind: DecorationKind) -> Stroke {
        match kind {
            DecorationKind::Underline => self.underline,
            DecorationKind::Strikethrough => self.strike,
        }
    }
}

/// Which line a decoration is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DecorationKind {
    /// Below the baseline.
    Underline,
    /// Through the x-height.
    Strikethrough,
}

/// How heavy a drawn decoration line is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DecorationWeight {
    /// The style's own stroke.
    #[default]
    Regular,
    /// A snapped stroke `ceil(2T)` points thick with the regular stroke's
    /// top, `T` the thickness the rule started from ([`Stroke::raw`]); a
    /// hairline twice its width, still unsnapped. TextKit's
    /// `NSUnderlineStyle.thick` on C1b's Plex 20 pt marked row is 3 pt at
    /// `T` = 1.2 with the regular top. A thick strike's placement and other
    /// sizes are not measured (F-706).
    Thick,
}

/// How a drawn decoration line is dashed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DecorationDash {
    /// Unbroken.
    #[default]
    Solid,
    /// Dots one stroke long, one apart.
    Dotted,
    /// Dashes four strokes long, two apart.
    Dashed,
}

/// One decoration line to draw beside text the caller places itself (an
/// input method's clauses, a styled run): which line, how heavy and how
/// dashed. It is drawn solid where the ink is, with no cuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DecorationLine {
    /// Underline or strikethrough.
    pub kind: DecorationKind,
    /// Regular or thick.
    pub weight: DecorationWeight,
    /// Solid, dotted or dashed.
    pub dash: DecorationDash,
}

impl DecorationLine {
    /// A regular solid line of `kind`.
    #[must_use]
    pub const fn new(kind: DecorationKind) -> Self {
        Self {
            kind,
            weight: DecorationWeight::Regular,
            dash: DecorationDash::Solid,
        }
    }

    /// The same line, thick.
    #[must_use]
    pub const fn thick(mut self) -> Self {
        self.weight = DecorationWeight::Thick;
        self
    }

    /// The same line with `dash`.
    #[must_use]
    pub const fn dash(mut self, dash: DecorationDash) -> Self {
        self.dash = dash;
        self
    }

    /// The stroke this line draws in a style of `geometry`: the style's
    /// stroke of its kind; when thick, a snapped stroke `ceil(2T)` points
    /// thick from the same top, a hairline twice as wide
    /// ([`DecorationWeight::Thick`]).
    #[must_use]
    pub const fn stroke(self, geometry: &DecorationGeometry) -> Stroke {
        let mut stroke = geometry.stroke(self.kind);
        if matches!(self.weight, DecorationWeight::Thick) {
            stroke.thickness = if stroke.hairline {
                stroke.thickness * 2.0
            } else {
                (stroke.raw * 2.0).ceil()
            };
        }
        stroke
    }
}

/// A big-endian `u16` at `at` in `table`, or `None` past its end.
fn be_u16(table: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*table.get(at)?, *table.get(at + 1)?]))
}

/// A big-endian `i16` at `at` in `table`, or `None` past its end.
fn be_i16(table: &[u8], at: usize) -> Option<i16> {
    be_u16(table, at).map(|v| v as i16)
}

/// A face's values in points as its tables give them, before fallbacks:
/// `None` where a table or field is missing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Read {
    ascent: f64,
    descent: f64,
    line_gap: f64,
    underline_thickness: Option<f64>,
    x_height: Option<f64>,
}

impl DecorationMetrics {
    /// `face`'s metrics at `size` points, read from its tables as CoreText
    /// reads them ([`Self::from_read`] gives the fallbacks): hhea's
    /// ascender, descender and line gap, post's underline thickness and
    /// OS/2's x-height (version 2 on). The values are the tables' own:
    /// a variable face's metric variations (`MVAR`) are not applied.
    #[must_use]
    pub(crate) fn of_face(face: swash::FontRef<'_>, size: f32) -> Self {
        let tag = |name: &[u8; 4]| swash::Tag::from_be_bytes(*name);
        let size = f64::from(size);
        let em = face
            .table(tag(b"head"))
            .and_then(|head| be_u16(head, 18))
            .filter(|&em| em > 0)
            .map_or(1000.0, f64::from);
        let points = |units: i16| f64::from(units) * size / em;
        let hhea = face.table(tag(b"hhea"));
        let hhea_at = |at: usize| hhea.and_then(|t| be_i16(t, at)).map_or(0.0, points);
        let read = Read {
            ascent: hhea_at(4),
            descent: -hhea_at(6),
            line_gap: hhea_at(8),
            underline_thickness: face
                .table(tag(b"post"))
                .and_then(|post| be_i16(post, 10))
                .map(points),
            x_height: face
                .table(tag(b"OS/2"))
                .filter(|os2| be_u16(os2, 0).is_some_and(|version| version >= 2))
                .and_then(|os2| be_i16(os2, 86))
                .map(points),
        };
        Self::from_read(read, size, || x_outline_top(face, size))
    }

    /// The metrics `read` gives at `size` points, with fallbacks: a
    /// thickness of 0 or none reads `size / 14`; an x-height of 0 or none
    /// reads `x_top` (the top of the face's `x` outline), else half the
    /// size; a negative line gap reads 0. A face with no hhea reads 0 for
    /// its three values, which gives a hairline underline (the rule's
    /// short-descent branch).
    fn from_read(read: Read, size: f64, x_top: impl FnOnce() -> Option<f64>) -> Self {
        Self {
            ascent: read.ascent,
            descent: read.descent,
            line_gap: read.line_gap.max(0.0),
            underline_thickness: read
                .underline_thickness
                .filter(|&t| t > 0.0)
                .unwrap_or(size / 14.0),
            x_height: read
                .x_height
                .filter(|&xh| xh > 0.0)
                .or_else(x_top)
                .unwrap_or(size / 2.0),
        }
    }

    /// Metrics for a style no face matched, at `size` points: an ascent of
    /// 0.8 em and a descent of 0.2 em with no gap, the fallback thickness
    /// (`size / 14`) and half an em of x-height.
    #[must_use]
    pub(crate) fn without_face(size: f32) -> Self {
        let size = f64::from(size);
        Self::from_read(
            Read {
                ascent: 0.8 * size,
                descent: 0.2 * size,
                ..Read::default()
            },
            size,
            || None,
        )
    }
}

/// The top of `face`'s `x` outline at `size` points, unhinted; `None`
/// when the face has no `x` or it draws nothing.
fn x_outline_top(face: swash::FontRef<'_>, size: f64) -> Option<f64> {
    let glyph = face.charmap().map('x');
    if glyph == 0 {
        return None;
    }
    let mut context = ScaleContext::new();
    let mut scaler = context.builder(face).size(size as f32).hint(false).build();
    let outline = scaler.scale_outline(glyph)?;
    let top = f64::from(outline.bounds().max.y);
    (top > 0.0).then_some(top)
}

/// The end of a displayed run's pieces in a kept list.
const RUN_END: [f32; 2] = [f32::INFINITY; 2];

/// A shape's underline pieces, borrowed from its cache slot
/// ([`crate::TextEngine::decorated`]).
///
/// Per displayed run, in order, the x spans (device pixels from the text's
/// left) the underline draws: the run's extent less its ink cuts
/// ([`underline_pieces`]), made once a shape and stroke and kept, so a
/// paint reads them and walks no glyph.
#[derive(Clone, Copy, Debug)]
pub struct UnderlinePieces<'a> {
    list: &'a [[f32; 2]],
}

impl<'a> UnderlinePieces<'a> {
    /// The pieces in `list`, as [`end_run`] ends each run's.
    pub(crate) const fn new(list: &'a [[f32; 2]]) -> Self {
        Self { list }
    }

    /// Each displayed run's pieces, in the order of
    /// [`crate::ShapedText::displayed_runs`].
    pub fn runs(self) -> impl Iterator<Item = &'a [[f32; 2]]> {
        self.list
            .split_inclusive(|piece| *piece == RUN_END)
            .map(|run| &run[..run.len() - 1])
    }
}

/// The pieces of the span `extent` outside `cuts` (sorted and merged).
///
/// What an underline draws between a run's ink cuts. A cut that reaches
/// past the span trims it; no piece is empty. The rule the kept pieces
/// follow ([`UnderlinePieces`]).
pub fn underline_pieces(
    extent: [f32; 2],
    cuts: &[[f32; 2]],
) -> impl Iterator<Item = [f32; 2]> + '_ {
    let mut x = extent[0];
    let mut rest = cuts.iter();
    let mut done = false;
    std::iter::from_fn(move || {
        if done {
            return None;
        }
        for &[c0, c1] in rest.by_ref() {
            let piece = [x, c0.min(extent[1])];
            x = x.max(c1);
            if piece[1] > piece[0] {
                return Some(piece);
            }
        }
        done = true;
        (extent[1] > x).then_some([x, extent[1]])
    })
}

/// Sort and merge the cuts `list` holds past `start` (one displayed run's,
/// one per glyph).
pub(crate) fn merge_run(list: &mut Vec<[f32; 2]>, start: usize) {
    let kept = merge_cuts(&mut list[start..]);
    list.truncate(start + kept);
}

/// Sort `cuts` (one per glyph) by their left ends and merge the ones that
/// touch or overlap, in place: the merged cuts are the first ones, and
/// their count is returned. Allocates nothing.
pub(crate) fn merge_cuts(cuts: &mut [[f32; 2]]) -> usize {
    cuts.sort_unstable_by(|a, b| a[0].total_cmp(&b[0]));
    let mut kept = 0;
    for at in 0..cuts.len() {
        let cut = cuts[at];
        if kept > 0 && cut[0] <= cuts[kept - 1][1] {
            cuts[kept - 1][1] = cuts[kept - 1][1].max(cut[1]);
        } else {
            cuts[kept] = cut;
            kept += 1;
        }
    }
    kept
}

/// End a run's cuts or pieces in `list` with [`RUN_END`].
pub(crate) fn end_run(list: &mut Vec<[f32; 2]>) {
    list.push(RUN_END);
}

/// Replace the merged cuts `list` holds past `start` with the pieces of
/// `extent` outside them.
///
/// As [`underline_pieces`] gives them, in place: a piece is written no
/// later than the cut it ends at. A run with no extent keeps no piece.
pub(crate) fn into_pieces(list: &mut Vec<[f32; 2]>, start: usize, extent: Option<[f32; 2]>) {
    let Some([left, right]) = extent else {
        list.truncate(start);
        return;
    };
    let (mut x, mut pieces) = (left, start);
    for at in start..list.len() {
        let [c0, c1] = list[at];
        let piece = [x, c0.min(right)];
        x = x.max(c1);
        if piece[1] > piece[0] {
            list[pieces] = piece;
            pieces += 1;
        }
    }
    list.truncate(pieces);
    if right > x {
        list.push([x, right]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn metrics(ascent: f64, descent: f64, gap: f64, t: f64, xh: f64) -> DecorationMetrics {
        DecorationMetrics {
            ascent,
            descent,
            line_gap: gap,
            underline_thickness: t,
            x_height: xh,
        }
    }

    /// Merged in place: sorted by their left ends, the ones that overlap
    /// or touch made one, the rest kept apart.
    #[test]
    fn cuts_merge_in_place_when_they_touch() {
        let mut cuts = [[6.0, 7.0], [0.0, 1.0], [1.0, 2.0], [3.0, 5.0], [4.0, 4.5]];
        let kept = merge_cuts(&mut cuts);
        assert_eq!(&cuts[..kept], [[0.0, 2.0], [3.0, 5.0], [6.0, 7.0]]);
        assert_eq!(merge_cuts(&mut []), 0);
    }

    #[test]
    fn pieces_skip_the_cuts_and_keep_the_rest() {
        let pieces = |extent, cuts: &[[f32; 2]]| underline_pieces(extent, cuts).collect::<Vec<_>>();
        assert_eq!(pieces([0.0, 10.0], &[]), [[0.0, 10.0]]);
        assert_eq!(
            pieces([0.0, 10.0], &[[2.0, 3.0], [5.0, 7.0]]),
            [[0.0, 2.0], [3.0, 5.0], [7.0, 10.0]]
        );
        assert_eq!(
            pieces([0.0, 10.0], &[[-1.0, 1.0], [9.0, 11.0]]),
            [[1.0, 9.0]]
        );
        assert_eq!(pieces([0.0, 10.0], &[[-1.0, 11.0]]), Vec::<[f32; 2]>::new());
        assert_eq!(
            pieces([0.0, 10.0], &[[0.0, 4.0], [4.0, 6.0]]),
            [[6.0, 10.0]]
        );
    }

    /// The rule's two branches for each stroke, with and without a line
    /// gap, and its fallbacks' effects.
    #[test]
    fn the_rule_takes_each_branch() {
        // IBM Plex Sans at 13 pt: snapped strokes, no line gap.
        let plex = DecorationGeometry::from_metrics(&metrics(13.325, 3.575, 0.0, 0.78, 6.708));
        let fields = |s: Stroke| (s.offset, s.thickness, s.hairline);
        assert_eq!(fields(plex.underline), (1.0, 1.0, false));
        assert!((plex.underline.raw - 0.78).abs() < 1e-4);
        // h = 13 + 4 = 17, r = 0.749, t = 1; top round(3.354 + 0.5) = 4.
        assert_eq!(fields(plex.strike), (-4.0, 1.0, false));
        assert!((plex.strike.raw - 0.748_51).abs() < 1e-4);
        // A thin underline is a hairline centred 0.4723 floor(D) down.
        let thin = DecorationGeometry::from_metrics(&metrics(13.0, 3.2056, 0.0, 0.3174, 6.8));
        assert!(thin.underline.hairline);
        assert!((thin.underline.offset - 1.4169).abs() < 1e-4);
        assert!((thin.underline.thickness - 0.3174).abs() < 1e-4);
        // A short line descent is a hairline too, whatever T.
        let short = DecorationGeometry::from_metrics(&metrics(6.0, 1.4, 0.0, 0.5, 3.0));
        assert!(short.underline.hairline);
        // A small line height gives a hairline strike, centred xh/2 up.
        let small = DecorationGeometry::from_metrics(&metrics(4.0, 1.4, 0.0, 0.5, 2.5));
        assert!(small.strike.hairline);
        assert!((small.strike.offset + 1.25).abs() < 1e-4);
        assert!((small.strike.thickness - 0.04403 * 5.0).abs() < 1e-6);
        // A line gap hangs the underline half a point lower: D/2 − t/2 =
        // 1.75 floors to 1 without, 2.25 to 2 with.
        let without = DecorationGeometry::from_metrics(&metrics(16.0, 5.5, 0.0, 2.0, 8.0));
        let with = DecorationGeometry::from_metrics(&metrics(16.0, 5.5, 0.5, 2.0, 8.0));
        assert_eq!(
            (without.underline.offset, with.underline.offset),
            (1.0, 2.0)
        );
        // The top is at least a point down.
        let tight = DecorationGeometry::from_metrics(&metrics(16.0, 2.5, 0.0, 2.0, 8.0));
        assert_eq!(tight.underline.offset, 1.0);
    }

    /// The lowering keeps a value on its step's low side: an exact 11-point
    /// descent with a 2.4-point stroke reads as CoreText's 10.9998.
    #[test]
    fn the_rule_lowers_each_input() {
        let exact = metrics(41.0, 11.0, 0.0, 2.4, 20.64);
        // floor(11/2 − 3/2) = 4 exactly; lowered, floor(3.99995) = 3.
        assert_eq!(
            DecorationGeometry::from_metrics(&exact).underline.offset,
            3.0
        );
        // T = 3 exactly would give ceil(3) = 3 either way; T a hair above
        // 3 from rounding in a table read still gives 3.
        let whole = metrics(40.0, 11.0, 0.0, 3.0 * (1.0 + 1e-7), 20.0);
        assert_eq!(
            DecorationGeometry::from_metrics(&whole).underline.thickness,
            3.0
        );
    }

    /// A thickness of 0 or none reads an em over 14; an x-height of 0 or
    /// none reads the `x` outline's top, else half an em; a negative gap
    /// reads 0.
    #[test]
    fn missing_values_fall_back() {
        let read = Read {
            ascent: 10.0,
            descent: 3.0,
            line_gap: -1.0,
            underline_thickness: Some(0.0),
            x_height: Some(0.0),
        };
        let metrics = DecorationMetrics::from_read(read, 14.0, || Some(6.5));
        assert_eq!(metrics.underline_thickness, 1.0);
        assert_eq!(metrics.x_height, 6.5);
        assert_eq!(metrics.line_gap, 0.0);
        let none = Read {
            underline_thickness: None,
            x_height: None,
            ..read
        };
        let metrics = DecorationMetrics::from_read(none, 14.0, || None);
        assert_eq!((metrics.underline_thickness, metrics.x_height), (1.0, 7.0));
        let given = Read {
            underline_thickness: Some(0.7),
            x_height: Some(7.3),
            ..read
        };
        let metrics = DecorationMetrics::from_read(given, 14.0, || unreachable!());
        assert_eq!((metrics.underline_thickness, metrics.x_height), (0.7, 7.3));
    }

    /// The tables as read for IBM Plex Sans (1000 units an em; hhea 1025,
    /// -275 and 0; post thickness 60; OS/2 x-height 516), and its `x`
    /// outline's top, the x-height fallback, within its overshoot.
    #[test]
    fn a_face_s_tables_are_read_in_points() {
        let face = swash::FontRef::from_index(crate::library::tests::PLEX, 0).unwrap();
        let metrics = DecorationMetrics::of_face(face, 20.0);
        let near = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(near(metrics.ascent, 20.5), "{metrics:?}");
        assert!(near(metrics.descent, 5.5), "{metrics:?}");
        assert!(near(metrics.line_gap, 0.0), "{metrics:?}");
        assert!(near(metrics.underline_thickness, 1.2), "{metrics:?}");
        assert!(near(metrics.x_height, 10.32), "{metrics:?}");
        let top = x_outline_top(face, 20.0).unwrap();
        assert!((top - 10.32).abs() < 0.3, "the x reaches {top}");
    }

    #[test]
    fn a_band_is_the_stroke_s_device_rows() {
        let snapped = Stroke {
            offset: 1.0,
            thickness: 2.0,
            raw: 2.0,
            hairline: false,
        };
        assert_eq!(snapped.band(2.0), [2.0, 6.0]);
        assert_eq!(snapped.band(1.0), [1.0, 3.0]);
        // At 1.25x a point is 1.25 px: the 2.5 px stroke draws 3 rows,
        // centred on the row holding 2.5 px down.
        assert_eq!(snapped.band(1.25), [1.0, 4.0]);
        let thin = Stroke {
            offset: 1.0,
            thickness: 1.0,
            raw: 1.0,
            hairline: false,
        };
        assert_eq!(thin.band(1.25), [1.0, 2.0]);
        let hairline = Stroke {
            offset: 1.4,
            thickness: 0.4,
            raw: 0.4,
            hairline: true,
        };
        let [top, bottom] = hairline.band(2.0);
        assert!((top - 2.4).abs() < 1e-6 && (bottom - 3.2).abs() < 1e-6);
    }

    /// Thick: a snapped stroke `ceil(2T)` points from the regular top (`T`
    /// = 1.2 draws 3, where twice the whole points would draw 4; a whole
    /// `T` doubles), a hairline twice as wide; regular is the style's. A
    /// thick strike takes `ceil(2r)` from its own top.
    #[test]
    fn a_thick_line_is_ceil_2t_from_the_same_top() {
        let thick = |t: f64| {
            let geometry = DecorationGeometry::from_metrics(&metrics(20.5, 5.5, 0.0, t, 10.32));
            let line = DecorationLine::new(DecorationKind::Underline);
            (
                geometry.underline,
                line.thick().stroke(&geometry),
                line.stroke(&geometry),
            )
        };
        let (regular, wide, same) = thick(1.2);
        assert_eq!(same, regular);
        assert_eq!((regular.offset, regular.thickness), (1.0, 2.0));
        assert_eq!(
            (wide.offset, wide.thickness, wide.hairline),
            (1.0, 3.0, false)
        );
        let (regular, wide, _) = thick(1.0);
        assert_eq!((regular.thickness, wide.thickness), (1.0, 2.0));
        assert_eq!(wide.offset, regular.offset);
        let (regular, wide, _) = thick(0.3);
        assert!(regular.hairline && wide.hairline);
        assert!((wide.thickness - 2.0 * regular.thickness).abs() < 1e-6);
        // A thick strike the same way, from its own `r` (F-706 measures
        // where native places one).
        let geometry = DecorationGeometry::from_metrics(&metrics(20.5, 5.5, 0.0, 1.2, 10.32));
        let regular = geometry.strike;
        let wide = DecorationLine::new(DecorationKind::Strikethrough)
            .thick()
            .stroke(&geometry);
        assert!(!regular.hairline && !wide.hairline);
        assert_eq!(
            (wide.offset, wide.thickness),
            (regular.offset, (2.0 * regular.raw).ceil())
        );
        assert!(wide.thickness > regular.thickness);
    }
}

/// The engine's side: geometry per style, cuts per shape.
#[cfg(test)]
mod engine_tests {
    use std::sync::Arc;

    use super::*;
    use crate::library::tests::{PLEX, PLEX_ITALIC, TUFFY, bundled};
    use crate::{FontLibrary, GlyphRun, StyleId, TextEngine, TextOverflow, TextStyle};

    fn library() -> FontLibrary {
        bundled()
            .font_data(PLEX)
            .font_data(TUFFY)
            .default_family("IBM Plex Sans")
            .build()
    }

    fn plex(size: f32) -> TextStyle {
        TextStyle::default()
            .font_family("IBM Plex Sans")
            .font_size(size)
    }

    /// `text`'s underline cuts in `style` at `scale`, per displayed run.
    fn cuts(
        engine: &mut TextEngine,
        text: &str,
        style: &TextStyle,
        scale: f32,
    ) -> Vec<Vec<[f32; 2]>> {
        let id = engine.style(style);
        engine.underline_cuts(text, id, None, scale)
    }

    /// The underline pieces the engine keeps for `text` in `id` at `scale`,
    /// per displayed run.
    fn pieces(
        engine: &mut TextEngine,
        text: &str,
        id: StyleId,
        max_width_px: Option<u32>,
        scale: f32,
    ) -> Vec<Vec<[f32; 2]>> {
        let lines = engine
            .decorated(text, id, max_width_px, scale, None)
            .expect("an underlined style");
        (lines
            .underline
            .expect("an underlined style has pieces")
            .runs())
        .map(<[[f32; 2]]>::to_vec)
        .collect()
    }

    /// Sorted, apart (merged) and inside the run's extent widened by the
    /// pad.
    fn assert_well_formed(list: &[[f32; 2]], extent: [f32; 2], pad: f32) {
        for cut in list {
            assert!(cut[0] < cut[1], "{list:?}");
            assert!(
                cut[0] >= extent[0] - pad - 1.0 && cut[1] <= extent[1] + pad + 1.0,
                "{list:?}"
            );
        }
        for pair in list.windows(2) {
            assert!(pair[0][1] < pair[1][0], "merged and sorted: {list:?}");
        }
    }

    #[test]
    fn the_geometry_is_the_rule_on_the_primary_face_s_tables() {
        let mut engine = TextEngine::new(&library());
        for size in [9.0, 13.0, 16.0, 20.0, 40.0] {
            let id = engine.style(&plex(size));
            let face = swash::FontRef::from_index(PLEX, 0).unwrap();
            let expected =
                DecorationGeometry::from_metrics(&DecorationMetrics::of_face(face, size));
            assert_eq!(engine.decoration_geometry(id), Some(expected), "{size} pt");
        }
        // Kept: a second call reads the table.
        let id = engine.style(&plex(13.0));
        assert_eq!(
            engine.decoration_geometry(id),
            engine.decoration_geometry(id)
        );
        assert_eq!(engine.decoration_geometry(crate::StyleId::at(999)), None);
    }

    /// The geometry is in points, worked out once per style: a display
    /// move (the same style drawn at 2x, then at 1.5x) reads the same
    /// strokes and works nothing out again.
    #[test]
    fn a_display_move_works_out_no_geometry() {
        let mut engine = TextEngine::new(&library());
        let id = engine.style(&plex(13.0).underline().strikethrough());
        let text = "a quiet gully";
        let first = engine
            .decorated(text, id, None, 1.0, None)
            .unwrap()
            .geometry;
        assert_eq!(engine.geometry_misses, 1);
        for scale in [2.0, 1.5, 1.0] {
            let lines = engine.decorated(text, id, None, scale, None).unwrap();
            assert_eq!(lines.geometry, first, "{scale}x");
            assert_eq!(engine.decoration_geometry(id), Some(first));
        }
        assert_eq!(
            engine.geometry_misses, 1,
            "a display move works nothing out"
        );
    }

    /// A declared style that draws a decoration has its geometry from
    /// `prepared` (start-up work), so its first decorated paint works
    /// nothing out; a declared plain style and a style registered later
    /// work theirs out on their first call, once each.
    #[test]
    fn a_declared_decorated_style_has_its_geometry_before_its_first_paint() {
        let library = library();
        let mut declared = crate::DeclaredStyles::new();
        let underlined = declared.declare(&plex(13.0).underline());
        let struck = declared.declare(&plex(16.0).strikethrough());
        let plain = declared.declare(&plex(20.0));
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        assert_eq!(engine.undeclared_scans(), 0, "the geometry scans nothing");
        for (id, scale) in [(underlined, 1.0), (struck, 2.0)] {
            let lines = engine.decorated("a quiet gully", id, None, scale, None);
            let geometry = lines.expect("decorated").geometry;
            let style = *engine.text_style(id).expect("declared");
            let mut fresh = TextEngine::new(&library);
            let own = fresh.style(&style);
            assert_eq!(fresh.decoration_geometry(own), Some(geometry));
        }
        assert_eq!(engine.geometry_misses, 0, "worked out in prepared");
        engine.decoration_geometry(plain);
        assert_eq!(
            engine.geometry_misses, 1,
            "a plain style, on its first call"
        );
        let later = engine.style(&plex(24.0).underline());
        for _ in 0..2 {
            engine.decorated("a quiet gully", later, None, 1.0, None);
        }
        assert_eq!(
            engine.geometry_misses, 2,
            "a later style, on its first call"
        );
    }

    #[test]
    fn descenders_cut_the_underline_and_other_glyphs_do_not() {
        let mut engine = TextEngine::new(&library());
        for scale in [1.0, 2.0] {
            for size in [13.0, 16.0] {
                let style = plex(size).underline();
                let what = format!("{size} pt at {scale}x");
                let none: [Vec<[f32; 2]>; 1] = [vec![]];
                assert_eq!(cuts(&mut engine, "xoax", &style, scale), none, "{what}");
                let one = cuts(&mut engine, "g", &style, scale);
                assert_eq!(one[0].len(), 1, "{what}: {one:?}");
                let text = "Ag gy fjord quay 1,234.56";
                let id = engine.style(&style);
                let shaped = Arc::clone(engine.shape(text, id, None, scale).unwrap());
                let extent = shaped.displayed_runs()[0].extent().unwrap();
                let list = &cuts(&mut engine, text, &style, scale)[0];
                // g, gy, j, q and y, and the comma: five cuts or more,
                // each apart from the next.
                assert!(list.len() >= 5, "{what}: {list:?}");
                let geometry = engine.decoration_geometry(id).unwrap();
                assert_well_formed(list, extent, geometry.underline.thickness * scale);
            }
        }
    }

    /// One cut per glyph: Tuffy's `g`, whose loop crosses the band twice,
    /// cuts once, its hull. Two glyphs whose cuts meet make one.
    #[test]
    fn one_cut_per_glyph_and_touching_cuts_merge() {
        let mut engine = TextEngine::new(&library());
        let tuffy = TextStyle::default()
            .font_family("Tuffy")
            .font_size(16.0)
            .underline();
        for scale in [1.0, 2.0] {
            assert_eq!(
                cuts(&mut engine, "g", &tuffy, scale)[0].len(),
                1,
                "{scale}x"
            );
            let gg = cuts(&mut engine, "gg", &tuffy.letter_spacing(-6.0), scale);
            assert_eq!(
                gg[0].len(),
                1,
                "{scale}x: the cuts overlap and merge: {gg:?}"
            );
        }
    }

    /// The cut list holds one entry per displayed run, in order, on wrapped
    /// text and on a right-to-left line.
    #[test]
    fn cuts_follow_the_displayed_runs() {
        let mut engine = TextEngine::new(&library());
        let style = plex(13.0).underline().max_lines(2);
        let id = engine.style(&style);
        let text = "gg gg gg gg gg gg gg gg";
        let lines = engine.decorated(text, id, Some(40), 1.0, None).unwrap();
        let extents: Vec<_> = lines.shaped.extents().collect();
        assert_eq!(extents.len(), 2, "wrapped to two shown lines");
        assert_eq!(lines.underline.unwrap().runs().count(), 2);
        let lists = engine.underline_cuts(text, id, Some(40), 1.0);
        assert_eq!(lists.len(), 2);
        for (extent, list) in extents.iter().zip(&lists) {
            assert!(!list.is_empty());
            assert_well_formed(list, extent.unwrap(), 1.0);
        }
        let rtl = cuts(&mut engine, "gאבג g", &plex(13.0).underline(), 1.0);
        assert_eq!(rtl.len(), 1);
        assert_eq!(rtl[0].len(), 2, "{rtl:?}");
    }

    /// Every window's geometry table has room for its declared styles from
    /// the start, decorated or not, so the decoration verb's first use in
    /// a declared style grows nothing in a frame.
    #[test]
    fn the_geometry_table_has_room_for_every_declared_style() {
        let library = library();
        let mut plain = crate::DeclaredStyles::new();
        plain.declare(&plex(13.0));
        plain.declare(&plex(16.0));
        let (mut engine, _) = TextEngine::prepared(&library, &plain);
        let room = engine.geometry_room();
        assert!(room >= 2, "no decorated style, still a table: {room}");
        let geometry = engine.decoration_geometry(StyleId::at(1));
        assert!(geometry.is_some(), "anchor: the verb's geometry");
        assert_eq!(engine.geometry_room(), room, "the first use grew nothing");
        let mut mixed = crate::DeclaredStyles::new();
        mixed.declare(&plex(13.0));
        mixed.declare(&plex(16.0).underline());
        mixed.declare(&plex(20.0));
        let (engine, _) = TextEngine::prepared(&library, &mixed);
        assert!(engine.geometry_room() >= 3, "room for the declared styles");
    }

    /// A handle names the shape its slot held when the cache issued it:
    /// another engine's handle draws no lines, nor does one whose slot has
    /// since taken another shape.
    #[test]
    fn a_stale_or_foreign_handle_draws_no_lines() {
        let text = "a quiet gully";
        let mut engine = TextEngine::new(&library());
        let id = engine.style(&plex(13.0).underline());
        let (handle, _) = engine.shape_with_handle(text, id, None, 1.0, None).unwrap();
        assert!(
            engine.decorated_shape(handle, id, 1.0).is_some(),
            "anchor: live"
        );
        let mut other = TextEngine::new(&library());
        let other_id = other.style(&plex(13.0).underline());
        let (own, _) = other
            .shape_with_handle(text, other_id, None, 1.0, None)
            .unwrap();
        assert!(
            other.decorated_shape(own, other_id, 1.0).is_some(),
            "anchor: its own"
        );
        assert!(
            other.decorated_shape(handle, other_id, 1.0).is_none(),
            "another engine's handle"
        );
        for index in 0..20_000 {
            engine.shape(&format!("w{index}"), id, None, 1.0);
        }
        assert!(engine.evictions() > 0, "anchor: the cache turned over");
        assert!(
            engine.decorated_shape(handle, id, 1.0).is_none(),
            "a stale handle"
        );
    }

    /// A thick underline draws as the regular one where `ceil(2T)` and
    /// `ceil(T)` are both 1 point: `T` in [0.35, 0.5], Tuffy's at 15 to
    /// 20 pt (its post thickness is 0.0244 em). Pinned so a change to the
    /// rule is made on purpose (native's thick stroke is measured only on
    /// Plex 20 pt, F-706); at 21 pt the two part.
    #[test]
    fn a_thick_stroke_under_half_a_point_draws_as_the_regular_one() {
        let mut engine = TextEngine::new(&library());
        let lines = |engine: &mut TextEngine, size: f32| {
            let id = engine.style(&TextStyle::default().font_family("Tuffy").font_size(size));
            let geometry = engine.decoration_geometry(id).unwrap();
            let line = DecorationLine::new(DecorationKind::Underline);
            (
                geometry.underline,
                line.stroke(&geometry),
                line.thick().stroke(&geometry),
            )
        };
        for size in 15..=20 {
            let (underline, regular, thick) = lines(&mut engine, size as f32);
            assert!(
                !underline.hairline && (0.35..=0.5).contains(&underline.raw),
                "{size} pt: {underline:?}"
            );
            assert_eq!(thick, regular, "{size} pt");
        }
        let (_, regular, thick) = lines(&mut engine, 21.0);
        assert!(thick.thickness > regular.thickness, "21 pt: {thick:?}");
    }

    /// What the engine keeps is each displayed run's extent less its cuts,
    /// as [`underline_pieces`] gives them, and a shape's extents are its
    /// runs' (the first kept, the rest walked): on one line, with no cut,
    /// around an empty line, wrapped, right to left, at 1x and 2x.
    #[test]
    fn the_kept_pieces_are_each_extent_less_its_cuts() {
        let mut engine = TextEngine::new(&library());
        for (text, style, width) in [
            ("Ag gy fjord quay 1,234.56", plex(16.0).underline(), None),
            ("xoax", plex(13.0).underline(), None),
            ("gy\n\ngy", plex(13.0).underline().max_lines(0), None),
            (
                "gg gg gg gg gg gg gg gg",
                plex(13.0).underline().max_lines(2),
                Some(40),
            ),
            ("gאבג g", plex(13.0).underline(), None),
        ] {
            let id = engine.style(&style);
            for scale in [1.0, 2.0] {
                let shaped = engine.shape(text, id, width, scale).unwrap();
                let extents: Vec<_> = shaped.extents().collect();
                let walked: Vec<_> = shaped
                    .displayed_runs()
                    .iter()
                    .map(GlyphRun::extent)
                    .collect();
                assert_eq!(extents, walked, "{text:?} {scale}x");
                let cuts = engine.underline_cuts(text, id, width, scale);
                let expected: Vec<Vec<_>> = (extents.iter().zip(&cuts))
                    .map(|(extent, cuts)| {
                        extent.map_or_else(Vec::new, |extent| {
                            underline_pieces(extent, cuts).collect()
                        })
                    })
                    .collect();
                assert!(expected.iter().any(|run| !run.is_empty()), "{text:?}");
                let kept = pieces(&mut engine, text, id, width, scale);
                assert_eq!(kept, expected, "{text:?} {scale}x");
            }
        }
    }

    /// Underline on and off on one label: no shape, the handle still
    /// serves, and the cut pass runs once. A strikethrough cuts nothing,
    /// and an undecorated style has no lines.
    #[test]
    fn the_toggle_reshapes_nothing_and_cuts_once() {
        let mut engine = TextEngine::new(&library());
        let plain = engine.style(&plex(13.0));
        let underlined = engine.style(&plex(13.0).underline());
        let struck = engine.style(&plex(13.0).strikethrough());
        let text = "a quiet gully";
        let (handle, _) = engine
            .shape_with_handle(text, plain, None, 1.0, None)
            .unwrap();
        let shapes = engine.shape_invocations();
        assert!(
            engine
                .decorated(text, plain, None, 1.0, Some(handle))
                .is_none()
        );
        assert_eq!(engine.cut_passes(), 0);
        let lines = engine
            .decorated(text, struck, None, 1.0, Some(handle))
            .unwrap();
        assert!(lines.underline.is_none() && lines.decoration.strikethrough);
        assert_eq!(engine.cut_passes(), 0, "a strikethrough alone cuts nothing");
        let lines = engine
            .decorated(text, underlined, None, 1.0, Some(handle))
            .unwrap();
        assert!(lines.decoration.underline && !lines.underline.unwrap().list.is_empty());
        assert_eq!(engine.cut_passes(), 1);
        for _ in 0..3 {
            engine.decorated(text, underlined, None, 1.0, Some(handle));
            engine.decorated(text, underlined, None, 1.0, None);
            let (again, _) = engine
                .shape_with_handle(text, plain, None, 1.0, Some(handle))
                .unwrap();
            assert_eq!(again, handle, "the handle still serves");
        }
        assert_eq!(engine.cut_passes(), 1, "one cut pass a shape");
        let lines = engine
            .decorated(text, struck, None, 1.0, Some(handle))
            .unwrap();
        assert!(lines.underline.is_none() && lines.decoration.strikethrough);
        assert_eq!(engine.cut_passes(), 1, "a strikethrough cuts nothing");
        assert_eq!(engine.shape_invocations(), shapes, "nothing reshaped");
    }

    /// A shape's slot keeps its cuts until it takes another shape.
    /// Plex 16 pt at 2x and Plex 32 pt at 1x are one shape (its key is in
    /// device pixels) whose underlines sit at other rows: each gets the
    /// cuts of its own rows, and asking again for the first makes them
    /// again.
    #[test]
    fn a_shared_shape_cuts_at_each_style_s_rows() {
        let mut engine = TextEngine::new(&library());
        let text = "Ag gy fjord quay 1,234.56";
        let small = engine.style(&plex(16.0).underline());
        let large = engine.style(&plex(32.0).underline());
        let fresh = |size: f32, scale: f32| {
            let mut engine = TextEngine::new(&library());
            let id = engine.style(&plex(size).underline());
            pieces(&mut engine, text, id, None, scale)
        };
        let (own_small, own_large) = (fresh(16.0, 2.0), fresh(32.0, 1.0));
        assert_ne!(own_small, own_large, "anchor: the rows cut other x-extents");
        let read = |engine: &mut TextEngine, id, scale| pieces(engine, text, id, None, scale);
        assert_eq!(read(&mut engine, small, 2.0), own_small);
        let shapes = engine.shape_invocations();
        assert_eq!(read(&mut engine, large, 1.0), own_large);
        assert_eq!(engine.shape_invocations(), shapes, "anchor: one shape");
        assert_eq!(read(&mut engine, small, 2.0), own_small);
        assert_eq!(engine.cut_passes(), 3);
    }

    /// A slot drops its cuts with its shape. The room for the kept cuts
    /// grows with the slots that have had them: nothing before the first
    /// underline, none of it reserved ahead, and never past the slots.
    #[test]
    fn a_slot_drops_its_cuts_with_its_shape() {
        let mut engine = TextEngine::new(&library());
        let underlined = engine.style(&plex(13.0).underline());
        assert_eq!(engine.cuts_room(), 0, "nothing before an underline");
        engine.decorated("gully", underlined, None, 1.0, None);
        assert_eq!(engine.cut_passes(), 1);
        let slots = usize::from(crate::engine::SHAPE_CACHE_CAPACITY.get());
        let room = engine.cuts_room();
        assert!(room > 0 && room < slots, "room as far as the slot: {room}");
        // A different scale is a different key and shape.
        engine.decorated("gully", underlined, None, 2.0, None);
        assert_eq!(engine.cut_passes(), 2);
        let shapes = engine.shape_invocations();
        for index in 0..20_000 {
            engine.decorated(&format!("w{index}"), underlined, None, 1.0, None);
        }
        assert!(engine.evictions() > 0, "anchor: the cache turned over");
        let room = engine.cuts_room();
        assert_eq!(room, slots, "every slot cut, room for no more");
        let passes = engine.cut_passes();
        engine.decorated("gully", underlined, None, 1.0, None);
        assert!(engine.shape_invocations() > shapes);
        assert_eq!(engine.cut_passes(), passes + 1, "a new shape, new cuts");
    }

    /// Extents: left to right from the first pen to the last advance,
    /// tracked (the letter spacing in), per wrapped line, right to left,
    /// and an ellipsized label's (its ellipsis in).
    #[test]
    fn a_run_s_extent_spans_its_advances() {
        let mut engine = TextEngine::new(&library());
        let style = plex(13.0);
        let width = |engine: &mut TextEngine, text: &str, style: &TextStyle| {
            let shaped = engine.shape_style(text, style, None, 1.0);
            let [x0, x1] = shaped.displayed_runs()[0].extent().unwrap();
            assert!(x0.abs() < 1e-4, "{text:?} starts at its pen: {x0}");
            x1 - x0
        };
        let plain = width(&mut engine, "Agjq", &style);
        assert!((plain - engine.shape_style("Agjq", &style, None, 1.0).width()).abs() <= 1.0);
        let tracked = width(&mut engine, "Agjq", &style.letter_spacing(2.0));
        assert!(
            (tracked - plain - 6.0).abs() < 1e-3,
            "{tracked} against {plain}"
        );
        let rtl = engine.shape_style("אבג", &style, None, 1.0);
        let [x0, x1] = rtl.displayed_runs()[0].extent().unwrap();
        assert!(x0 >= -1e-4 && x1 > x0, "{x0} {x1}");
        let wrapped = engine.shape_style("gg gg gg gg", &style.max_lines(0), Some(30), 1.0);
        assert!(wrapped.displayed_runs().len() > 1);
        for run in wrapped.displayed_runs() {
            let [x0, x1] = run.extent().unwrap();
            assert!(x0.abs() < 1e-4 && x1 <= 31.0, "{x0} {x1}");
        }
        let cut = style.overflow(TextOverflow::Ellipsis).max_lines(1);
        let ellipsized = engine.shape_style("a long label cut short", &cut, Some(60), 1.0);
        let [_, x1] = ellipsized.displayed_runs()[0].extent().unwrap();
        assert!(x1 <= 60.0 && x1 > 40.0, "{x1}");
    }

    /// `text`'s underline cuts drawn from `id`'s landed numeric table at
    /// `scale`, placed as a window places it (on the digit pitch in the
    /// hinted regime, as the shaper's figure is), into a list of `room`.
    fn numeric_cuts(
        engine: &mut TextEngine,
        text: &str,
        id: crate::StyleId,
        style: &TextStyle,
        scale: f32,
        room: usize,
    ) -> Vec<[f32; 2]> {
        let table = *engine.numeric(id).expect("a landed table");
        let size = style.font_size * scale;
        let mut placed = [crate::GlyphPlace::default(); 48];
        let placed = &mut placed[..text.len()];
        table.place(text.as_bytes(), size, placed).expect("placed");
        if crate::snaps_digit_pitch(scale, size) {
            crate::snap_places(placed);
        }
        let line_y = table.baseline(size, size * style.shape.line_height);
        let mut out = vec![[0.0; 2]; room];
        engine
            .numeric_underline_cuts(id, text.as_bytes(), placed, size, scale, line_y, &mut out)
            .to_vec()
    }

    /// A window that declares an underlined numeric style has room for
    /// its figures' underline extents, and for the shared band extents
    /// they are measured into, before its first paint, so that paint
    /// allocates neither; a window that declares none keeps no room.
    #[test]
    fn a_declared_underlined_figure_has_room_for_its_extents() {
        let library = library();
        let room = |styles: &[TextStyle]| {
            let mut declared = crate::DeclaredStyles::new();
            for style in styles {
                declared.declare(style);
            }
            let engine = TextEngine::prepared(&library, &declared).0;
            (engine.numeric_cuts_room(), engine.band_extents_room() > 0)
        };
        let figure = plex(13.0).numeric().max_lines(1);
        assert_eq!(
            room(&[figure.underline()]),
            (64, true),
            "reserved at prewarm"
        );
        let others = [figure.strikethrough(), plex(13.0).underline()];
        assert_eq!(room(&others), (0, false));
        assert_eq!(room(&[figure]), (0, false));
    }

    /// Wait until `ids`' numeric tables have landed in `engine`.
    fn land(library: &FontLibrary, engine: &mut TextEngine, ids: &[crate::StyleId]) {
        // The load-proof wait (F-419, F-510): no wall-clock bound.
        crate::numeric::table::wait_for_worker(
            library,
            || {
                engine.drain_numeric();
                (ids.iter().all(|&id| engine.numeric(id).is_some())).then_some(())
            },
            "no numeric table landed",
        );
    }

    /// The outlines an IBM Plex Sans numeric table's warm-up scales: one
    /// for each of the 19 characters it accepts, the space's empty one
    /// included.
    const PLEX_OUTLINES: u64 = 19;

    /// The table of an underlined numeric style has its characters'
    /// outlines scaled at the frame start it lands on, once for the table
    /// whatever number of underlined styles draw from it; a table only a
    /// struck style draws from is not scaled.
    #[test]
    fn an_underlined_figure_s_outlines_are_scaled_when_its_table_lands() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let under = plex(13.0).numeric().max_lines(1).underline();
        let styles = [
            under,
            under.font_size(20.0),
            // Synthesized italic: a table of its own on the same face.
            plex(14.0).italic().numeric().max_lines(1).strikethrough(),
        ];
        let specs: Vec<crate::FontSpec> = styles.iter().map(crate::FontSpec::of).collect();
        engine.prewarm(&specs);
        let ids = styles.map(|style| engine.style(&style));
        let warm = |engine: &TextEngine| ids.map(|id| engine.numeric_outlines_warm(id));
        assert_eq!(warm(&engine), [false; 3], "anchor: no table yet");
        land(&library, &mut engine, &ids);
        assert!(
            !std::ptr::eq(
                engine.numeric(ids[0]).unwrap(),
                engine.numeric(ids[2]).unwrap()
            ),
            "anchor: the struck style draws from a table of its own"
        );
        assert_eq!(warm(&engine), [true, true, false]);
        assert_eq!(
            engine.outlines_warmed(),
            PLEX_OUTLINES,
            "each accepted character, once for the table"
        );
    }

    /// An underlined style registered after its table landed (a palette
    /// or feel switch makes new style ids; a plain figure's underlined
    /// variant) has the table's outlines scaled when it is registered,
    /// once for the table.
    #[test]
    fn an_underlined_style_registered_after_its_table_landed_scales_it() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let plain = plex(13.0).numeric().max_lines(1);
        engine.prewarm(&[crate::FontSpec::of(&plain)]);
        let plain_id = engine.style(&plain);
        land(&library, &mut engine, &[plain_id]);
        assert!(
            !engine.numeric_outlines_warm(plain_id),
            "anchor: nothing underlines"
        );
        assert_eq!(engine.outlines_warmed(), 0, "anchor");
        let under = engine.style(&plain.underline());
        assert!(engine.numeric_outlines_warm(under));
        assert_eq!(engine.outlines_warmed(), PLEX_OUTLINES);
        let recoloured = plain.underline().color(kui_types::Color::BLACK);
        assert_ne!(engine.style(&recoloured), under, "anchor: a new style id");
        assert_eq!(
            engine.outlines_warmed(),
            PLEX_OUTLINES,
            "once for the table"
        );
    }

    /// A style that a later prewarm keys to a table that landed before
    /// (its spec names the same face another way) gets no landing: the
    /// prewarm scales the table's outlines.
    #[test]
    fn a_style_a_late_prewarm_keys_to_a_landed_table_scales_it() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let plain = plex(13.0).numeric().max_lines(1);
        engine.prewarm(&[crate::FontSpec::of(&plain)]);
        let plain_id = engine.style(&plain);
        land(&library, &mut engine, &[plain_id]);
        // The default family, which is IBM Plex Sans here: another spec.
        let under = TextStyle::default()
            .font_size(13.0)
            .numeric()
            .max_lines(1)
            .underline();
        let under_id = engine.style(&under);
        assert!(
            engine.numeric(under_id).is_none(),
            "anchor: not declared yet"
        );
        assert_eq!(engine.outlines_warmed(), 0, "anchor");
        engine.prewarm(&[crate::FontSpec::of(&under)]);
        assert!(
            std::ptr::eq(
                engine.numeric(under_id).unwrap(),
                engine.numeric(plain_id).unwrap()
            ),
            "anchor: keyed to the landed table, with no landing"
        );
        assert!(!engine.drain_numeric(), "anchor: no landing");
        assert!(engine.numeric_outlines_warm(under_id));
        assert_eq!(engine.outlines_warmed(), PLEX_OUTLINES);
    }

    /// A table's outline warm-up sets up one scaler for all of its
    /// characters, not one a character.
    #[test]
    fn a_table_s_outline_warm_up_sets_up_one_scaler() {
        let library = library();
        let mut engine = TextEngine::new(&library);
        let under = plex(13.0).numeric().max_lines(1).underline();
        engine.prewarm(&[crate::FontSpec::of(&under)]);
        let id = engine.style(&under);
        land(&library, &mut engine, &[id]);
        assert_eq!(engine.outlines_warmed(), PLEX_OUTLINES, "anchor: landed");
        engine.unscale_numeric_outlines(id, false);
        let before = crate::raster::scalers_built();
        engine.warm_numeric_outlines_now();
        assert_eq!(
            (
                engine.outlines_warmed(),
                crate::raster::scalers_built() - before
            ),
            (2 * PLEX_OUTLINES, 1),
            "each character again, through one scaler"
        );
    }

    /// What the outline warm-up of a table costs at the frame start it
    /// lands on (IBM Plex Sans, 19 outlines): on a rasterizer that has
    /// scaled nothing yet, so its outline buffers grow and its face is
    /// set up, and on one that scaled the same outlines before. The
    /// median of 201 runs each. Timed, so ignored by default; run in
    /// release:
    /// `cargo test --release -p kui-text --lib what_a_table_s_outline_warm_up_costs -- --ignored --nocapture`.
    #[test]
    #[ignore = "timed"]
    fn what_a_table_s_outline_warm_up_costs() {
        use std::time::Instant;

        use crate::glyph_bounds::tests::allocations;
        let library = library();
        let mut engine = TextEngine::new(&library);
        let under = plex(13.0).numeric().max_lines(1).underline();
        engine.prewarm(&[crate::FontSpec::of(&under)]);
        let id = engine.style(&under);
        land(&library, &mut engine, &[id]);
        let mut time = |fresh: bool| {
            let mut runs: Vec<(f64, u64)> = (0..201)
                .map(|_| {
                    engine.unscale_numeric_outlines(id, fresh);
                    let (before, start) = (allocations(), Instant::now());
                    engine.warm_numeric_outlines_now();
                    let ns = start.elapsed().as_nanos() as f64;
                    (ns, allocations() - before)
                })
                .collect();
            assert!(engine.numeric_outlines_warm(id), "anchor: it scaled");
            runs.sort_by(|a, b| a.0.total_cmp(&b.0));
            runs[runs.len() / 2]
        };
        let ((fresh, fresh_allocs), (warm, warm_allocs)) = (time(true), time(false));
        eprintln!(
            "a table's outline warm-up ({PLEX_OUTLINES} outlines): {:.2} µs on a fresh \
             rasterizer ({fresh_allocs} allocations), {:.2} µs on a warm one \
             ({warm_allocs} allocations); {:.0} ns an outline warm",
            fresh / 1_000.0,
            warm / 1_000.0,
            warm / PLEX_OUTLINES as f64,
        );
    }

    /// A figure drawn from its numeric table cuts its underline where the
    /// same text shaped does, to the bit: the same glyphs at the same
    /// positions, and the same extents. The comma and the brackets cut;
    /// the digits do not; commas close together cut once. Held with the
    /// style, size, scale and line (one key a style apart from another at
    /// the same size, scale and line), a figure's extents are not measured
    /// again, even after the shared boxes and extents start again, while
    /// its key is among the 64 the list holds; past them the list starts
    /// again, and a figure cut after that, its key held before or never,
    /// cuts where its shape does. A list too short for every cut keeps the
    /// first ones; a style with no table, or one unknown, cuts nothing.
    #[test]
    fn a_numeric_figure_cuts_where_its_shape_does() {
        let library = bundled()
            .font_data(PLEX)
            .font_data(PLEX_ITALIC)
            .font_data(TUFFY)
            .default_family("IBM Plex Sans")
            .build();
        let mut engine = TextEngine::new(&library);
        let styles: Vec<TextStyle> = [9.0, 13.0, 14.0, 20.0, 40.0]
            .map(|size| plex(size).numeric().max_lines(1).underline())
            .to_vec();
        let italic = plex(13.0).italic().numeric().max_lines(1).underline();
        let specs: Vec<crate::FontSpec> = (styles.iter().chain([&italic]))
            .map(crate::FontSpec::of)
            .collect();
        engine.prewarm(&specs);
        let ids: Vec<crate::StyleId> = styles.iter().map(|style| engine.style(style)).collect();
        let italic_id = engine.style(&italic);
        // The load-proof wait (F-419, F-510): no wall-clock bound.
        crate::numeric::table::wait_for_worker(
            &library,
            || {
                engine.drain_numeric();
                (ids.iter().chain([&italic_id]))
                    .all(|&id| engine.numeric(id).is_some())
                    .then_some(())
            },
            "no numeric table landed",
        );
        for (style, &id) in styles.iter().zip(&ids) {
            for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
                for text in [
                    "1,234.56",
                    "(9,876.50)",
                    "-0.42%",
                    "+12:34",
                    "1,000,000",
                    "1,,,000",
                ] {
                    let numeric = numeric_cuts(&mut engine, text, id, style, scale, 48);
                    let shaped = cuts(&mut engine, text, style, scale);
                    let at = format!("{text:?} at {} pt, {scale}x", style.font_size);
                    assert_eq!(numeric, shaped[0], "{at}");
                    let commas = text.matches(',').count();
                    assert!(numeric.len() >= commas.min(1), "anchor: {at} cuts");
                    let pad = engine.decoration_geometry(id).unwrap().underline.thickness * scale;
                    let right = numeric.last().map_or(0.0, |cut| cut[1]);
                    assert_well_formed(&numeric, [0.0, right], pad);
                }
            }
        }
        // Held: the figures above cut again from the extents held with
        // their style, with the shared ones started again.
        let (style, id) = (&styles[1], ids[1]);
        let held = engine.numeric_cuts_held();
        assert_eq!(held, styles.len() * 5, "one a style and scale");
        let first = numeric_cuts(&mut engine, "(1,234.56)", id, style, 2.0, 48);
        assert_eq!(first.len(), 3, "the brackets and the comma: {first:?}");
        engine.forget_glyph_bounds();
        let again = numeric_cuts(&mut engine, "(1,234.56)", id, style, 2.0, 48);
        assert_eq!(again, first);
        assert_eq!(engine.bands_measured(), 0, "held with the style");
        assert_eq!(engine.numeric_cuts_held(), held);
        // Placed at another size on the same line and scale: held apart.
        let table = *engine.numeric(id).expect("a landed table");
        let size = style.font_size * 2.0;
        let line_y = table.baseline(size, size * style.shape.line_height);
        let text = b"(1,234.56)";
        let mut placed = [crate::GlyphPlace::default(); 10];
        table.place(text, size * 1.5, &mut placed).expect("placed");
        let mut out = [[0.0; 2]; 16];
        let larger =
            (engine.numeric_underline_cuts(id, text, &placed, size * 1.5, 2.0, line_y, &mut out))
                .to_vec();
        assert_eq!(engine.numeric_cuts_held(), held + 1, "another size");
        assert!(larger[2][1] > first[2][1], "{larger:?} against {first:?}");
        // The same glyphs at another scale (another band and pad): held
        // apart too.
        engine.numeric_underline_cuts(id, text, &placed, size * 1.5, 3.0, line_y, &mut out);
        assert_eq!(engine.numeric_cuts_held(), held + 2, "another scale");
        // Another style at the same size, scale and line: the italic, whose
        // line is the regular's. Held apart, and cut by its own glyphs.
        let slanted_table = *engine.numeric(italic_id).expect("a landed table");
        let size = italic.font_size * 2.0;
        let line_height = size * italic.shape.line_height;
        assert_eq!(
            slanted_table.baseline(size, line_height).to_bits(),
            table.baseline(size, line_height).to_bits(),
            "anchor: the same line"
        );
        let slanted = numeric_cuts(&mut engine, "(1,234.56)", italic_id, &italic, 2.0, 48);
        assert_eq!(engine.numeric_cuts_held(), held + 3, "another style");
        assert_eq!(slanted, cuts(&mut engine, "(1,234.56)", &italic, 2.0)[0]);
        assert_ne!(slanted, first, "anchor: the italic cuts elsewhere");
        // Short of room: the first glyphs' cuts, sorted.
        let short = numeric_cuts(&mut engine, "(1,234.56)", id, style, 2.0, 1);
        assert_eq!(short.len(), 1);
        assert!(
            short[0][0] <= first[0][0] + 1e-3,
            "{short:?} against {first:?}"
        );
        // No table, or no style: no cut.
        let plain = engine.style(&plex(13.0).max_lines(1).underline());
        let placed = [crate::GlyphPlace::default(); 3];
        let mut out = [[0.0; 2]; 8];
        for id in [plain, crate::StyleId::at(999)] {
            assert!(
                engine
                    .numeric_underline_cuts(id, b"1,2", &placed, 13.0, 1.0, 12.0, &mut out)
                    .is_empty()
            );
        }
        // Past 64 styles and scales the list starts again: 28 keys held,
        // then 67 new ones (3 of the 70 are held) fill it, and the 37th
        // starts it again, so 31 are held after.
        let before = engine.numeric_cuts_held();
        for step in 0..70_u16 {
            let scale = 1.0 + f32::from(step) / 64.0;
            numeric_cuts(&mut engine, "1,2", id, style, scale, 4);
        }
        assert_eq!(
            (before, engine.numeric_cuts_held()),
            (28, 31),
            "anchor: the list started again"
        );
        // After it, a figure held before the restart and one never held cut
        // where their shapes do: each starts from extents of its own.
        for (style, &id, scale) in [(&styles[4], &ids[4], 3.0), (&styles[2], &ids[2], 1.75)] {
            for text in ["(9,876.50)", "1,234.56"] {
                let numeric = numeric_cuts(&mut engine, text, id, style, scale, 48);
                let shaped = cuts(&mut engine, text, style, scale);
                let at = format!("{text:?} at {} pt, {scale}x", style.font_size);
                assert_eq!(numeric, shaped[0], "after the restart: {at}");
            }
        }
    }

    /// A colour glyph cuts nothing: an underlined "a😀gy" cuts as "agy"
    /// does.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_colour_glyph_cuts_nothing() {
        let library = FontLibrary::builder()
            .system_fonts(crate::SystemFonts::Curated)
            .app_family("Apple Color Emoji")
            .font_data(PLEX)
            .build();
        let mut engine = TextEngine::new(&library);
        let style = plex(16.0).underline();
        let id = engine.style(&style);
        let shaped = Arc::clone(engine.shape("a😀gy", id, None, 1.0).unwrap());
        let emoji = shaped.displayed_runs()[0].located().nth(1).unwrap().0;
        let first = shaped.displayed_runs()[0].located().next().unwrap().0;
        assert_ne!(
            emoji.face_index(),
            first.face_index(),
            "anchor: the emoji is in its own face"
        );
        let with = cuts(&mut engine, "a😀gy", &style, 1.0);
        let without = cuts(&mut engine, "agy", &style, 1.0);
        assert_eq!(
            with[0].len(),
            without[0].len(),
            "{with:?} against {without:?}"
        );
    }
}
