//! Text decorations in the device's pictures (design note 1.13b §3.6):
//! every gated decorated row of the CoreText reference (`tests/data/
//! coretext/reference.json`) underlined and struck at 1x and 2x, read back
//! against the native geometry; the marked row's thick underline; a label
//! on an even and an odd baseline row at 2x; scroll offsets either side of
//! a half pixel; a press-scaled row; a stroke in another paint drawn over
//! its glyphs; and the draws check of stacked decorated labels.
//!
//! A stroke is read from the difference between the decorated picture and
//! the same text drawn plain, in linear coverage of black ink on white, so
//! glyph ink beside or under it does not count.
//!
//! Needs a Metal adapter: no adapter is a failure.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use kui_app::Viewport;
use kui_app::testing::{Env, Harness};
use kui_core::layout::Align2;
use kui_core::node::{MountSpec, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, MeasureCx, PaintCx, PropsCx, Rd, TextConfig, lane};
use kui_core::slots::At;
use kui_records::{Paint, RowIndex, RowKind, RowLocal};
use kui_text::{
    DeclaredStyles, DecorationKind, DecorationLine, FontLibrary, FontWeight, Stroke, SystemFonts,
    TextEngine, TextOverflow, TextShaping, TextStyle,
};
use kui_types::{Color, Size};
use serde_json::Value as Json;

const PLEX: &[u8] = include_bytes!("../../kui-text/fonts/IBMPlexSans-Regular.ttf");
const TUFFY: &[u8] = include_bytes!("../../kui-text/fonts/Tuffy.ttf");

/// Where every label's text starts, in points: the reference's pen.
const PEN_X: f32 = 12.0;

/// The identity row.
const IDENTITY: [[f32; 2]; 3] = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

fn fonts() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| {
        Arc::new(
            FontLibrary::builder()
                .system_fonts(SystemFonts::None)
                .font_data(PLEX)
                .font_data(TUFFY)
                .default_family("IBM Plex Sans")
                .build(),
        )
    }))
}

/// A bundled face at `size` points. Tuffy's one face is weight 500.
fn face(face: &str, size: f32) -> TextStyle {
    match face {
        "plex" => TextStyle::default().font_family("IBM Plex Sans"),
        "tuffy" => TextStyle::default()
            .font_family("Tuffy")
            .weight(FontWeight::Medium),
        other => panic!("not a bundled face: {other}"),
    }
    .font_size(size)
}

fn reference() -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data/coretext/reference.json");
    let text = std::fs::read_to_string(path).expect("reference.json");
    serde_json::from_str(&text).expect("reference.json is JSON")
}

fn num(value: &Json) -> f64 {
    value.as_f64().unwrap_or(f64::NAN)
}

// ---------------------------------------------------------------------------
// The window.

/// A line drawn with [`PaintCx::decoration`] after a label.
#[derive(Clone, Copy)]
struct Verb {
    line: DecorationLine,
    x: [f32; 2],
    baseline: f32,
    ink: Paint,
}

/// One label: its text in its style from `at` (its top-left, points).
#[derive(Clone)]
struct Label {
    text: String,
    style: TextStyle,
    at: [f32; 2],
    verb: Option<Verb>,
}

impl Label {
    /// `text` in `style`, its first line's whole-pixel baseline on the
    /// point row `baseline` at `scale` (`baseline` × `scale` whole).
    fn on(text: &str, style: TextStyle, baseline: f32, scale: f32) -> Self {
        let mut engine = TextEngine::new(&fonts());
        let shaped = engine.shape_style(text, &style, None, scale);
        let run = shaped.glyph_runs().first().expect("one line");
        let top = baseline - run.baseline() as f32 / scale;
        Self {
            text: text.to_owned(),
            style,
            at: [PEN_X, top],
            verb: None,
        }
    }
}

/// A segment root drawing its labels in black in its own row, which Props
/// gives `affine`; or, mounted with no row, a plain segment drawing them
/// in its parent's row.
struct Group {
    canvas: Size,
    labels: Vec<(String, kui_text::StyleId, [f32; 2], Option<Verb>)>,
    affine: [[f32; 2]; 3],
}

impl Body for Group {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(self.canvas)
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let Some(row) = cx.row(0) else {
            return;
        };
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let local = RowLocal::new(parent, RowKind::Affine).with_affine(self.affine);
        cx.delta().write_row(row, local);
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let ink = Paint::Literal(Color::rgb(0, 0, 0));
        let draw = |cx: &mut PaintCx<'_>| {
            for (text, style, at, verb) in &self.labels {
                cx.text_str_unbounded(*at, text, *style, Align2::LEFT_TOP, ink);
                if let Some(verb) = verb {
                    cx.decoration(verb.x, verb.baseline, *style, verb.line, verb.ink);
                }
            }
        };
        match cx.row(0) {
            Some(row) => cx.group(row, draw),
            // A row of a list: in its parent's row.
            None => draw(cx),
        }
    }
}

struct Root;

impl Body for Root {}

/// A picture read back from the device: BGRA rows.
struct Shot {
    width: u32,
    bgra: Vec<u8>,
}

impl Shot {
    /// Ink coverage at a pixel: black on white, in linear light.
    fn cov(&self, x: i64, y: i64) -> f64 {
        let at = 4 * (y as usize * self.width as usize + x as usize);
        let encoded = f64::from(self.bgra[at + 1]) / 255.0;
        let linear = if encoded <= 0.04045 {
            encoded / 12.92
        } else {
            ((encoded + 0.055) / 1.055).powf(2.4)
        };
        1.0 - linear
    }

    /// The pixel's red, green and blue.
    fn rgb(&self, x: i64, y: i64) -> [u8; 3] {
        let at = 4 * (y as usize * self.width as usize + x as usize);
        [self.bgra[at + 2], self.bgra[at + 1], self.bgra[at]]
    }
}

/// `labels` drawn in black on white at `scale` in a window `canvas` points
/// big, in one row given `affine`; with `decorated` false, each label's
/// style loses its decoration (its verb stays).
fn shoot(
    scale: f32,
    canvas: [u32; 2],
    labels: &[Label],
    affine: [[f32; 2]; 3],
    decorated: bool,
) -> Shot {
    shoot_with(scale, canvas, labels, affine, decorated, false, |_| ()).0
}

/// [`shoot`], with `read` given the window before it closes; `apart`
/// draws each label in a node of its own (a list's rows), not all in one.
fn shoot_with<R>(
    scale: f32,
    canvas: [u32; 2],
    labels: &[Label],
    affine: [[f32; 2]; 3],
    decorated: bool,
    apart: bool,
    read: impl FnOnce(&Harness) -> R,
) -> (Shot, R) {
    let fonts = fonts();
    let mut styles = DeclaredStyles::new();
    let mut numeric = Vec::new();
    let labels: Vec<_> = labels
        .iter()
        .map(|label| {
            let mut style = label.style;
            if !decorated {
                style.decoration = kui_text::TextDecoration::NONE;
            }
            if style.shape.shaping == TextShaping::Numeric {
                numeric.push(style);
            }
            (
                label.text.clone(),
                styles.declare(&style),
                label.at,
                label.verb,
            )
        })
        .collect();
    // A figure in a numeric style draws from its table from the first
    // frame on: the tables are the library's, proved once for every
    // engine on it.
    let mut proving = DeclaredStyles::new();
    let ids: Vec<_> = numeric.iter().map(|style| proving.declare(style)).collect();
    let (mut engine, _) = TextEngine::prepared(&fonts, &proving);
    for &id in &ids {
        kui_text::testing::wait_for_numeric_worker(
            &fonts,
            || {
                engine.drain_numeric();
                engine.numeric(id).map(|_| ())
            },
            "the numeric table did not land",
        );
    }
    let group = |labels| Group {
        canvas: Size::new(canvas[0] as f32, canvas[1] as f32),
        labels,
        affine,
    };
    let groups: Vec<Group> = if apart {
        labels.into_iter().map(|label| group(vec![label])).collect()
    } else {
        vec![group(labels)]
    };
    let viewport = Viewport {
        width: (canvas[0] as f32 * scale) as u32,
        height: (canvas[1] as f32 * scale) as u32,
        scale,
    };
    let env = Env::PANEL
        .with_pixels()
        .with_viewport(viewport)
        .with_background(Color::rgb(255, 255, 255));
    let config = Config::default().with_text(TextConfig::new(Arc::clone(&fonts), styles));
    let spec = MountSpec {
        rows: 1,
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    };
    // The device's raster worker is the process's: one window at a time.
    static DEVICE: Mutex<()> = Mutex::new(());
    let _device = DEVICE.lock().unwrap_or_else(PoisonError::into_inner);
    let mut harness = Harness::with_root(env, config, |cx| {
        let root = cx.root();
        let row = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: false,
        });
        for group in groups {
            cx.mount(Some(root), At::End, if apart { row } else { spec }, group)
                .expect("the group mounts");
        }
        Root
    });
    assert!(harness.start_glyphs(&fonts), "the device's raster worker");
    assert!(
        harness.wait_for_glyphs(Duration::from_secs(10)),
        "every glyph landed"
    );
    let shot = Shot {
        width: viewport.width,
        bgra: harness.pixels(),
    };
    (shot, read(&harness))
}

/// The stroke's coverage at a pixel: the decorated picture's less the
/// plain one's.
fn stroke_cov(decorated: &Shot, plain: &Shot, x: i64, y: i64) -> f64 {
    decorated.cov(x, y) - plain.cov(x, y)
}

/// How much of device row `row` (`[row, row + 1)`) lies in `[lo, hi)`.
fn overlap(row: i64, [lo, hi]: [f64; 2]) -> f64 {
    let (a, b) = (row as f64, row as f64 + 1.0);
    (hi.min(b) - lo.max(a)).max(0.0)
}

/// A stroke's device rows below the baseline row `b` at `scale`, as the
/// rule places it: `[top, bottom)`, fractional for a hairline.
fn rows_of(stroke: Stroke, b: i64, scale: f32) -> [f64; 2] {
    let s = f64::from(scale);
    let (offset, t) = (f64::from(stroke.offset), f64::from(stroke.thickness));
    let top = if stroke.hairline {
        offset - t / 2.0
    } else {
        offset
    };
    [b as f64 + top * s, b as f64 + (top + t) * s]
}

/// The runs of columns in `[from, to)` on device row `row` where the
/// stroke covers over half of `peak`, as `[start, end)` columns.
fn runs_on_row(
    decorated: &Shot,
    plain: &Shot,
    row: i64,
    from: i64,
    to: i64,
    peak: f64,
) -> Vec<[i64; 2]> {
    let mut runs: Vec<[i64; 2]> = Vec::new();
    let mut open: Option<i64> = None;
    for x in from..=to {
        let inked = x < to && stroke_cov(decorated, plain, x, row) > 0.5 * peak;
        match (inked, open) {
            (true, None) => open = Some(x),
            (false, Some(start)) => {
                runs.push([start, x]);
                open = None;
            }
            _ => {}
        }
    }
    runs
}

/// The device row the stroke covers most of.
fn middle_row(rows: [f64; 2]) -> i64 {
    let mid = (rows[0] + rows[1]) / 2.0;
    mid.floor() as i64
}

/// The stroke's coverage profile at column `x` matches `rows` over the
/// device rows `span` (`[from, to)`): whole rows inside, nothing outside, a
/// hairline's rows by their exact overlap (±`slack`).
fn assert_profile(
    decorated: &Shot,
    plain: &Shot,
    x: i64,
    rows: [f64; 2],
    span: [i64; 2],
    slack: f64,
    what: &str,
) {
    for y in span[0]..span[1] {
        let got = stroke_cov(decorated, plain, x, y);
        let want = overlap(y, rows);
        assert!(
            (got - want).abs() <= slack,
            "{what}: row {y} at column {x} covers {got:.3}, not {want:.3} (stroke rows {rows:?})"
        );
    }
}

// ---------------------------------------------------------------------------
// Tests.

/// The gated decorated rows of both drawings: C1's Plex and Tuffy at 13
/// and 16 pt, C1b's at 20, 32 and 48 pt.
fn gated_rows(doc: &Json) -> Vec<(String, String, f32, String)> {
    let rows = |list: &Json| {
        let list = list.as_array().expect("rows").clone();
        list.into_iter()
            .filter(|r| r["kind"] == "decorated" && (r["face"] == "plex" || r["face"] == "tuffy"))
    };
    let rows: Vec<(String, String, f32, String)> = rows(&doc["rows"])
        .chain(rows(&doc["second_drawing"]["rows"]))
        .map(|r| {
            let text = |key: &str| r[key].as_str().expect("a string").to_owned();
            (
                text("id"),
                text("face"),
                num(&r["size_pt"]) as f32,
                text("text"),
            )
        })
        .collect();
    let sizes: Vec<f32> = rows.iter().map(|r| r.2).collect();
    assert_eq!(sizes.len(), 10, "C1's 4 and C1b's 6: {sizes:?}");
    rows
}

/// Every gated decorated row underlined and struck at 1x and 2x: the
/// rule's strokes are native's (FIT.md's pinned Tuffy 20 pt underline 1 pt
/// above it); in the picture each snapped stroke fills exactly its rows,
/// 2x being 1x doubled about the baseline row, and Tuffy 13 pt's hairline
/// covers its rows by its exact overlap (row +1 about 0.32 at 1x, rows +2
/// and +3 about 0.48 and 0.15 at 2x); the underline's pieces end within a
/// device pixel of native's (the last end 1 pt past, see
/// `text_reference.rs`; the pinned underline cuts at its own rows, so its
/// pieces are not compared; one end at Plex 48 pt and 2x is pinned under
/// 2 px); and the strikethrough is unbroken.
#[test]
#[allow(clippy::too_many_lines)] // One walk over the rows, each read top to bottom.
fn every_gated_decorated_row_draws_the_native_strokes() {
    let doc = reference();
    let geometry = doc["readings"]["decoration_geometry"]
        .as_array()
        .expect("decoration_geometry");
    let rows = gated_rows(&doc);
    let mut engine = TextEngine::new(&fonts());
    let mut hairline_rows = Vec::new();
    // Piece ends more than a device pixel from native's.
    let mut wide = Vec::new();
    for scale in [1.0_f32, 2.0] {
        let mut labels = Vec::new();
        let mut baseline = 0.0_f32;
        for (_, face_id, size, text) in &rows {
            baseline += (size * 1.6).ceil();
            let style = face(face_id, *size).underline().strikethrough();
            labels.push(Label::on(text, style, baseline, scale));
        }
        let canvas = [600, baseline as u32 + 40];
        let decorated = shoot(scale, canvas, &labels, IDENTITY, true);
        let plain = shoot(scale, canvas, &labels, IDENTITY, false);
        let s = f64::from(scale);
        let mut baseline = 0.0_f32;
        for ((id, _, size, text), label) in rows.iter().zip(&labels) {
            baseline += (size * 1.6).ceil();
            let what = format!("{id} at {scale}x");
            let b = (baseline * scale) as i64;
            let native = (geometry.iter())
                .find(|g| g["row"] == id.as_str())
                .unwrap_or_else(|| panic!("{id}'s geometry"));
            let style_id = engine.style(&label.style);
            let rule = engine.decoration_geometry(style_id).expect("a style");
            let pen = (f64::from(PEN_X) * s) as i64;
            // The window for each profile: the label's line.
            let (from, to) = (
                b - (f64::from(*size) * s * 1.2) as i64,
                b + (f64::from(*size) * s * 0.5) as i64,
            );
            let (extent, pieces) = {
                let lines =
                    (engine.decorated(text, style_id, None, scale, None)).expect("decorated");
                let run = &lines.shaped.displayed_runs()[0];
                let extent = run.extent().expect("glyphs");
                let pieces = lines
                    .underline
                    .and_then(|p| p.runs().next())
                    .expect("pieces");
                (extent, pieces.to_vec())
            };
            for kind in [DecorationKind::Underline, DecorationKind::Strikethrough] {
                let (name, stroke) = match kind {
                    DecorationKind::Underline => ("underline", rule.underline),
                    DecorationKind::Strikethrough => ("strikethrough", rule.strike),
                };
                let n = &native[name];
                let (t, centre) = (num(&n["thickness_pt"]), num(&n["centre_pt_below_baseline"]));
                let ours = rows_of(stroke, 0, 1.0);
                // The rule against native, in points.
                let pinned = name == "underline" && id == "tuffy-20-decorated";
                let shift = if pinned { 1.0 } else { 0.0 };
                assert!(
                    (ours[0] + shift - (centre - t / 2.0)).abs() < 1e-3
                        && (ours[1] - ours[0] - t).abs() < 1e-3,
                    "{what} {name}: the rule's rows {ours:?} against native's centre {centre}, thickness {t}"
                );
                assert_eq!(
                    n["on_point_grid"] == true,
                    !stroke.hairline,
                    "{what} {name}"
                );
                let device = rows_of(stroke, b, scale);
                if !stroke.hairline {
                    assert_eq!(
                        device.map(f64::fract),
                        [0.0, 0.0],
                        "{what} {name}: whole rows"
                    );
                }
                // The column to read the profile at: the middle of the
                // longest underline piece, or of the widest gap in the
                // glyphs' ink for the strike (a word space).
                let column = match kind {
                    DecorationKind::Underline => {
                        let [x0, x1] = (pieces.iter())
                            .max_by(|a, b| (a[1] - a[0]).total_cmp(&(b[1] - b[0])))
                            .copied()
                            .expect("a piece");
                        pen + (f64::from(x0 + x1) / 2.0) as i64
                    }
                    DecorationKind::Strikethrough => {
                        let clear = |x: i64| (from..b).all(|y| plain.cov(x, y) < 0.02);
                        let (mut best, mut open) = ([0, 0], None);
                        for x in pen..pen + f64::from(extent[1]) as i64 {
                            match (clear(x), open) {
                                (true, None) => open = Some(x),
                                (false, Some(start)) => {
                                    if x - start > best[1] - best[0] {
                                        best = [start, x];
                                    }
                                    open = None;
                                }
                                _ => {}
                            }
                        }
                        assert!(best[1] - best[0] >= 2, "{what}: a word space");
                        (best[0] + best[1]) / 2
                    }
                };
                // Each stroke's side of the baseline: the other stroke
                // crosses the column too.
                let side = match kind {
                    DecorationKind::Underline => [b, to],
                    DecorationKind::Strikethrough => [from, b],
                };
                let slack = if stroke.hairline { 0.05 } else { 0.1 };
                assert_profile(
                    &decorated,
                    &plain,
                    column,
                    device,
                    side,
                    slack,
                    &format!("{what} {name}"),
                );
                if stroke.hairline {
                    hairline_rows.push((
                        what.clone(),
                        (b..b + 4)
                            .map(|y| stroke_cov(&decorated, &plain, column, y))
                            .collect::<Vec<_>>(),
                    ));
                }
                // The pieces, on the stroke's middle row.
                let row = middle_row(device);
                let peak = (overlap(row, device)).max(0.05);
                let native_pieces: Vec<[f64; 2]> = (n["pieces_pt_from_pen"].as_array())
                    .expect("pieces")
                    .iter()
                    .map(|p| [num(&p[0]), num(&p[1])])
                    .collect();
                let end = pen + f64::from(extent[1]).ceil() as i64 + 4;
                match kind {
                    // The pinned underline cuts at its own rows, a point
                    // above native's: its pieces are not native's.
                    DecorationKind::Underline if pinned => {}
                    DecorationKind::Underline => {
                        let runs = runs_on_row(&decorated, &plain, row, pen - 4, end, peak);
                        assert_eq!(
                            runs.len(),
                            native_pieces.len(),
                            "{what}: pieces {runs:?} against {native_pieces:?}"
                        );
                        let last = runs.len() - 1;
                        for (i, (run, piece)) in runs.iter().zip(&native_pieces).enumerate() {
                            let past = if i == last { 1.0 } else { 0.0 };
                            let want = [
                                pen as f64 + piece[0] * s,
                                pen as f64 + (piece[1] + past) * s,
                            ];
                            for end in 0..2 {
                                let miss = (run[end] as f64 - want[end]).abs();
                                assert!(
                                    miss < 2.0,
                                    "{what}: piece {run:?} against {want:?} (device px)"
                                );
                                if miss > 1.0 {
                                    wide.push(format!("{what} piece {i} end {end}"));
                                }
                            }
                        }
                    }
                    DecorationKind::Strikethrough => {
                        // Unbroken: every column of its middle row inked,
                        // across the glyphs too.
                        let inked: Vec<i64> = (pen - 4..end)
                            .filter(|&x| decorated.cov(x, row) > 0.5 * peak)
                            .collect();
                        let (first, last) = (inked[0], inked[inked.len() - 1] + 1);
                        assert_eq!(
                            inked.len() as i64,
                            last - first,
                            "{what}: the strike is unbroken"
                        );
                        let piece = &native_pieces[0];
                        let want = [pen as f64 + piece[0] * s, pen as f64 + (piece[1] + 1.0) * s];
                        assert!(
                            (first as f64 - want[0]).abs() <= 1.0
                                && (last as f64 - want[1]).abs() <= 1.0,
                            "{what}: the strike spans [{first}, {last}) against {want:?}"
                        );
                    }
                }
            }
        }
    }
    // Two ends in all the rows' miss by more than a device pixel (under
    // 2): at Plex 48 pt and 2x, the piece between the first two `g`s,
    // whose cuts in the 3 pt band are 0.9 and 0.4 pt wider than native's.
    let pinned = [
        "plex-48-decorated at 2x piece 1 end 0",
        "plex-48-decorated at 2x piece 1 end 1",
    ];
    assert_eq!(wide, pinned, "ends past a pixel");
    // Tuffy 13 pt's hairline underline: row +1 at 1x, rows +2 and +3 at 2x.
    let tuffy: Vec<&Vec<f64>> = (hairline_rows.iter())
        .filter(|(what, _)| what.starts_with("tuffy-13"))
        .map(|(_, rows)| rows)
        .collect();
    assert_eq!(tuffy.len(), 2, "{hairline_rows:?}");
    assert!((tuffy[0][1] - 0.32).abs() <= 0.05, "1x: {:?}", tuffy[0]);
    assert!(
        (tuffy[1][2] - 0.48).abs() <= 0.05 && (tuffy[1][3] - 0.15).abs() <= 0.05,
        "2x: {:?}",
        tuffy[1]
    );
}

/// C1b's marked row, Plex 20 pt: TextKit's thick underline
/// (`NSUnderlineStyle.thick`, the selected clause) is 3 pt thick, centred
/// 2.5 pt below the baseline, and its single one 2 pt centred at 2, both
/// from a 1 pt top. `DecorationLine::thick` draws the first and the
/// regular line the second: `ceil(2T)` points at `T` = 1.2 from the
/// regular top, where twice the whole points (4) would miss.
#[test]
fn the_marked_row_s_thick_underline_is_native() {
    let doc = reference();
    let native = (doc["readings"]["decoration_geometry"].as_array())
        .expect("decoration_geometry")
        .iter()
        .find(|g| g["row"] == "plex-20-marked")
        .expect("the marked row's geometry");
    let pieces = native["underline"]["pieces_pt_from_pen"]
        .as_array()
        .expect("pieces");
    let (thick, single) = (&pieces[0], &pieces[1]);
    let mut engine = TextEngine::new(&fonts());
    let id = engine.style(&face("plex", 20.0));
    let geometry = engine.decoration_geometry(id).expect("a style");
    assert!(
        (geometry.underline.raw - 1.2).abs() < 1e-3,
        "T: {geometry:?}"
    );
    let line = DecorationLine::new(DecorationKind::Underline);
    for (what, stroke, piece) in [
        ("thick", line.thick().stroke(&geometry), thick),
        ("single", line.stroke(&geometry), single),
    ] {
        let (centre, t) = (num(&piece[2]), num(&piece[3]));
        assert!(!stroke.hairline, "{what}");
        assert_eq!(
            rows_of(stroke, 0, 1.0),
            [centre - t / 2.0, centre + t / 2.0],
            "{what}: {stroke:?} against native's centre {centre}, thickness {t}"
        );
        for scale in [1.0_f32, 2.0] {
            let rows = rows_of(stroke, 0, scale);
            assert_eq!(rows.map(f64::fract), [0.0, 0.0], "{what} at {scale}x");
            assert_eq!(
                stroke.band(scale).map(f64::from),
                rows,
                "{what} at {scale}x"
            );
        }
    }
}

/// The underlined labels a few tests draw: Plex 16 pt (snapped strokes)
/// and Tuffy 13 pt (a hairline underline), both underlined only.
const SAMPLES: [(&str, f32); 2] = [("plex", 16.0), ("tuffy", 13.0)];
const TEXT: &str = "Ag gy fjord quay 1,234.56";

/// At 2x, one label on an even and one on an odd baseline row: each
/// stroke the same rows below its baseline row and the same pieces.
#[test]
fn even_and_odd_baseline_rows_draw_the_same_strokes() {
    let scale = 2.0;
    for (face_id, size) in SAMPLES {
        let style = face(face_id, size).underline().strikethrough();
        let labels = [
            Label::on(TEXT, style, 40.0, scale),
            Label::on(TEXT, style, 80.5, scale),
        ];
        let decorated = shoot(scale, [300, 120], &labels, IDENTITY, true);
        let plain = shoot(scale, [300, 120], &labels, IDENTITY, false);
        let (even, odd) = (80, 161);
        let what = format!("{face_id} {size} pt");
        let width = 600;
        for dy in -30..12 {
            for x in 0..width {
                let (a, b) = (
                    stroke_cov(&decorated, &plain, x, even + dy),
                    stroke_cov(&decorated, &plain, x, odd + dy),
                );
                assert!(
                    (a - b).abs() <= 0.02,
                    "{what}: row {dy} from the baseline, column {x}: {a:.3} even, {b:.3} odd"
                );
            }
        }
    }
}

/// An underlined label scrolled by n + 0.49, n + 0.5 and n + 0.51 device
/// pixels draws the unscrolled picture moved by a whole number of rows:
/// its strokes stay on the same rows below its glyphs' baseline row, and
/// the hairline keeps its exact offset from it.
#[test]
fn scroll_offsets_keep_the_strokes_on_their_rows() {
    for scale in [1.0_f32, 2.0] {
        for (face_id, size) in SAMPLES {
            let style = face(face_id, size).underline();
            let labels = [Label::on(TEXT, style, 30.0, scale)];
            let canvas = [240, 60];
            let still = shoot(scale, canvas, &labels, IDENTITY, true);
            let height = (canvas[1] as f32 * scale) as i64;
            let width = (canvas[0] as f32 * scale) as i64;
            for offset in [3.49_f32, 3.5, 3.51] {
                let moved = [[1.0, 0.0], [0.0, 1.0], [0.0, offset / scale]];
                let shot = shoot(scale, canvas, &labels, moved, true);
                let what = format!("{face_id} {size} pt at {scale}x scrolled {offset} px");
                let matches = |k: i64| {
                    (0..height - k).all(|y| {
                        (0..width).all(|x| {
                            let (a, b) = (still.rgb(x, y), shot.rgb(x, y + k));
                            (0..3).all(|c| a[c].abs_diff(b[c]) <= 1)
                        })
                    })
                };
                let k = (offset + 0.5).floor() as i64;
                assert!(matches(k), "{what}: not the still picture moved {k} rows");
            }
        }
    }
}

/// An underlined label in a row scaled 0.97, 0.98 and 0.99 about its
/// centre (a press), and a snapped stroke's about the canvas's corner too
/// (a larger control's press, which moves the label): the stroke keeps its
/// distance from the glyph ink (centroid to centroid), scaled with the
/// row, within 0.2 device px. The stroke snaps only where its glyphs do
/// (`LINE_SNAP_ON_SCALE`): snapped under the scaled row, it would step by
/// up to half a pixel against them as the press moves. A hairline's
/// centroid is not a measure of where it is, since it lies inside one
/// row, so it is pressed about its own centre alone, where it moves
/// least.
#[test]
fn a_press_scaled_row_keeps_the_stroke_by_its_glyphs() {
    for scale in [1.0_f32, 2.0] {
        for (face_id, size) in SAMPLES {
            let style = face(face_id, size).underline();
            let labels = [Label::on(TEXT, style, 30.0, scale)];
            let canvas = [240, 60];
            let (width, height) = ((240.0 * scale) as i64, (60.0 * scale) as i64);
            let distance = |affine: [[f32; 2]; 3]| {
                let decorated = shoot(scale, canvas, &labels, affine, true);
                let plain = shoot(scale, canvas, &labels, affine, false);
                let (mut glyph, mut stroke) = ([0.0, 0.0], [0.0, 0.0]);
                for y in 0..height {
                    for x in 0..width {
                        let g = plain.cov(x, y);
                        let d = (decorated.cov(x, y) - g).max(0.0);
                        glyph = [glyph[0] + g * y as f64, glyph[1] + g];
                        stroke = [stroke[0] + d * y as f64, stroke[1] + d];
                    }
                }
                stroke[0] / stroke[1] - glyph[0] / glyph[1]
            };
            let still = distance(IDENTITY);
            let mut engine = TextEngine::new(&fonts());
            let id = engine.style(&style);
            let hairline = (engine.decoration_geometry(id))
                .expect("a style")
                .underline
                .hairline;
            let centres: &[(f32, f32)] = if hairline {
                &[(120.0, 30.0)]
            } else {
                &[(120.0, 30.0), (0.0, 0.0)]
            };
            for &(cx, cy) in centres {
                for k in [0.97_f32, 0.98, 0.99] {
                    let pressed = [[k, 0.0], [0.0, k], [cx * (1.0 - k), cy * (1.0 - k)]];
                    let d = distance(pressed);
                    let off = (d - f64::from(k) * still).abs();
                    let what = format!("{face_id} {size} pt at {scale}x pressed {k} about {cx}");
                    eprintln!("{what}: off by {off:.3} px");
                    assert!(off <= 0.2, "{what}: {d:.3} px against {still:.3} scaled");
                }
            }
        }
    }
}

/// A strikethrough drawn with `PaintCx::decoration` in red after black
/// text draws over the glyphs: wherever the glyphs ink the strike's row,
/// the picture is red.
#[test]
fn a_stroke_in_another_paint_draws_over_the_glyphs() {
    for scale in [1.0_f32, 2.0] {
        let style = face("plex", 32.0);
        let mut engine = TextEngine::new(&fonts());
        let id = engine.style(&style);
        let strike = engine.decoration_geometry(id).expect("a style").strike;
        let mut label = Label::on("HHHH", style, 50.0, scale);
        let width = engine.shape_style("HHHH", &style, None, 1.0).size().width;
        label.verb = Some(Verb {
            line: DecorationLine::new(DecorationKind::Strikethrough),
            x: [PEN_X, PEN_X + width],
            baseline: 50.0,
            ink: Paint::Literal(Color::rgb(255, 0, 0)),
        });
        let plain = {
            let mut bare = label.clone();
            bare.verb = None;
            shoot(scale, [200, 70], &[bare], IDENTITY, true)
        };
        let shot = shoot(scale, [200, 70], &[label], IDENTITY, true);
        let b = (50.0 * scale) as i64;
        let row = middle_row(rows_of(strike, b, scale));
        let mut over = 0;
        for x in 0..(200.0 * scale) as i64 {
            if plain.cov(x, row) > 0.95 {
                let [r, g, b] = shot.rgb(x, row);
                assert!(
                    r > 200 && g < 60 && b < 60,
                    "{scale}x: column {x} is {:?}",
                    [r, g, b]
                );
                over += 1;
            }
        }
        assert!(
            over >= 8,
            "{scale}x: the strike crosses the stems ({over} columns)"
        );
    }
}

/// The layers `count` labels in `styles` (taken in turn) stacked `pitch`
/// × the first's size apart draw in at 1x, all in one node or `apart`, one
/// a node: one past the last painter entry's layer; and how many times the
/// window shaped.
fn stacked_layers(
    text: &str,
    styles: &[TextStyle],
    count: usize,
    pitch: f32,
    apart: bool,
) -> (u32, u64) {
    let size = styles[0].font_size;
    let labels: Vec<Label> = (0..count)
        .map(|i| Label {
            text: text.to_owned(),
            style: styles[i % styles.len()],
            at: [PEN_X, 4.0 + i as f32 * pitch * size],
            verb: None,
        })
        .collect();
    let canvas = [240, (8.0 + count as f32 * pitch * size).ceil() as u32];
    let (_, (layers, shapes)) =
        shoot_with(1.0, canvas, &labels, IDENTITY, true, apart, |harness| {
            let drawing = harness.core().drawing().expect("a drawing window");
            let shapes = harness
                .core()
                .phases()
                .text()
                .map_or(0, TextEngine::shape_invocations);
            (drawing.renderer().layers(), shapes)
        });
    (layers.iter().max().map_or(0, |top| top + 1), shapes)
}

/// The draws check (design note 1.13b §3.6): 100 underlined Plex 13 pt
/// labels stacked at a line height of 1.2, in one node or one a node, draw
/// in as many layers as 10 do, so one row's underline does not chain the
/// next row's glyphs. Pre-registered: it must hold. It holds because the
/// underline is pushed before its glyphs: pushed after them (as the note
/// first drew it), it chained, 10 layers at 10 labels and 82 at 100. At a
/// line height of 1.0 with accented capitals a chain would be a stated
/// limit; there is none.
///
/// Labels both underlined and struck hold too, and labels struck and
/// underlined in turn (done items beside links), in one
/// node or one a node, and so do underlined figures drawn from their
/// numeric table (their underline pushed after them chained at a line
/// height of 1.0, 20 layers at 10 and 200 at 100, where they hold at 2).
/// Both lines go before the glyphs: pushed after them, one label's
/// strike and the next one's underline in one node were adjacent line
/// records of one row, which the recorder joins into one run spanning both
/// rows, and the rows chained (21 layers at 10, 201 at 100).
#[test]
fn stacked_decorated_labels_do_not_chain_their_layers() {
    let text = "Ag gy fjord quay 1,234.56";
    let accented = "\u{c0}\u{c9}\u{ce} gy fjord quay 1,234.56";
    let underlined = face("plex", 13.0).underline();
    let both = underlined.strikethrough();
    let struck = face("plex", 13.0).strikethrough();
    let layers = |text: &str, styles: &[TextStyle], pitch: f32, apart: bool| {
        let (few, _) = stacked_layers(text, styles, 10, pitch, apart);
        let (many, _) = stacked_layers(text, styles, 100, pitch, apart);
        (few, many)
    };
    for apart in [false, true] {
        for pitch in [1.2, 1.0] {
            let sample = if pitch == 1.0 { accented } else { text };
            let (few, many) = layers(sample, &[underlined], pitch, apart);
            assert_eq!(
                few, many,
                "underlined, line height {pitch}, apart {apart}: {few} layers at 10, {many} at 100"
            );
        }
        for (what, styles) in [
            ("underlined and struck", &[both][..]),
            ("struck and underlined in turn", &[struck, underlined][..]),
        ] {
            let (few, many) = layers(text, styles, 1.2, apart);
            assert_eq!(
                few, many,
                "{what}, apart {apart}: {few} layers at 10, {many} at 100"
            );
        }
    }
    let numeric = |style: TextStyle| {
        style
            .max_lines(1)
            .overflow(TextOverflow::Visible)
            .shaping(TextShaping::Numeric)
    };
    let figures = numeric(underlined);
    let cases: [(&str, Vec<TextStyle>, &[f32]); 3] = [
        ("underlined figures", vec![figures], &[1.2, 1.0]),
        ("underlined and struck figures", vec![numeric(both)], &[1.2]),
        (
            "struck and underlined figures in turn",
            vec![numeric(struck), figures],
            &[1.2],
        ),
    ];
    for apart in [false, true] {
        for (what, styles, pitches) in &cases {
            let advanced: Vec<TextStyle> = (styles.iter())
                .map(|style| style.shaping(TextShaping::Advanced))
                .collect();
            let (_, shaping) = stacked_layers("1,234.56", &advanced, 10, 1.2, apart);
            for &pitch in *pitches {
                let (few, shapes) = stacked_layers("1,234.56", styles, 10, pitch, apart);
                let (many, _) = stacked_layers("1,234.56", styles, 100, pitch, apart);
                assert!(
                    shapes < shaping,
                    "anchor: the {what} drew from their table, {shapes} shapes to {shaping} shaped"
                );
                assert_eq!(
                    few, many,
                    "{what}, line height {pitch}, apart {apart}: {few} layers at 10, {many} at 100"
                );
            }
        }
    }
}
