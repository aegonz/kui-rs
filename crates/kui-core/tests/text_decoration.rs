//! Text decorations drawn by the paint verbs: the line records a decorated
//! style's text adds before its glyph run (the underline's pieces, then
//! the strike; count, row, paint, cap, flags and where they hang), a
//! wrapped and a right-to-left label's lines, the numeric path's solid
//! lines, the recheck pass, one cut list for labels on even and odd rows,
//! and `PaintCx::decoration`.

use std::sync::{Arc, OnceLock};

use kui_core::layout::{Align2, Flex, Size};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{Body, Config, MeasureCx, PaintCx, Phases, Rd, TextConfig, lane};
use kui_core::slots::At;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphRec, KindId, LineCap, LineRec, Paint, Record, Run, flags,
};
use kui_text::{
    DeclaredStyles, DecorationDash, DecorationKind, DecorationLine, FontLibrary, FontWeight,
    StyleId, SystemFonts, TextOverflow, TextShaping, TextStyle,
};

const PLEX: &[u8] = include_bytes!("../../kui-text/fonts/IBMPlexSans-Regular.ttf");
const TUFFY: &[u8] = include_bytes!("../../kui-text/fonts/Tuffy.ttf");

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| {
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

fn plex(size: f32) -> TextStyle {
    TextStyle::default()
        .font_family("IBM Plex Sans")
        .font_size(size)
}

/// Tuffy's one face is weight 500.
fn tuffy(size: f32) -> TextStyle {
    TextStyle::default()
        .font_family("Tuffy")
        .weight(FontWeight::Medium)
        .font_size(size)
}

fn seg_spec() -> MountSpec {
    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
        overlay: false,
        root: false,
    })
}

/// One label; with `verb`, a `PaintCx::decoration` call after it across
/// `verb_at`'s x range from its baseline.
struct Label {
    text: String,
    style: StyleId,
    at: [f32; 2],
    paint: Paint,
    verb: Option<DecorationLine>,
    verb_at: ([f32; 2], f32),
}

impl Label {
    fn new(text: &str, style: StyleId) -> Self {
        Self {
            text: text.to_owned(),
            style,
            at: [0.0, 0.0],
            paint: Paint::slot(3),
            verb: None,
            verb_at: ([2.0, 40.0], 12.0),
        }
    }
}

/// A node `height` points tall that draws nothing.
struct Spacer(f32);

/// A node drawing `texts` one under another in `style`.
struct Labels {
    texts: Vec<String>,
    style: StyleId,
}

impl Body for Labels {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let mut size = Size::new(0.0, 0.0);
        for text in &self.texts {
            let text = cx.text(text, self.style).size;
            size = Size::new(size.width.max(text.width), size.height + 20.0);
        }
        size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        for (at, text) in self.texts.iter().enumerate() {
            let y = 20.0 * at as f32;
            cx.text_str([0.0, y], text, self.style, Align2::LEFT_TOP, Paint::slot(3));
        }
    }
}

impl Body for Spacer {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, _cx: &mut MeasureCx<'_>) -> Size {
        Size::new(10.0, self.0)
    }
}

impl Body for Label {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.text(&self.text, self.style).size;
        Size::new(size.width, size.height + self.at[1])
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.text_str(
            self.at,
            &self.text,
            self.style,
            Align2::LEFT_TOP,
            self.paint,
        );
        if let Some(line) = self.verb {
            let (x, baseline) = self.verb_at;
            cx.decoration(x, baseline, self.style, line, self.paint);
        }
    }
}

/// A window at `scale` whose engine has `styles` declared.
fn window(styles: &[TextStyle], scale: f32) -> (Phases, Vec<StyleId>) {
    let mut declared = DeclaredStyles::new();
    let ids = styles.iter().map(|style| declared.declare(style)).collect();
    let cfg = Config {
        nodes: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut phases = Phases::new(cfg, || {}, Flex::column());
    phases.set_viewport(400, 300, scale);
    (phases, ids)
}

fn mount(phases: &mut Phases, label: impl Body) -> NodeId {
    let root = phases.root();
    phases
        .lease()
        .mount(Some(root), At::End, seg_spec(), label)
        .unwrap()
}

/// A node's runs, its glyphs and its lines.
fn records(delta: &FrameDelta, node: NodeId) -> (Vec<Run>, Vec<GlyphRec>, Vec<LineRec>) {
    let write = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())
        .expect("the node wrote its segment");
    let runs = delta.runs_of(write).to_vec();
    let (mut glyphs, mut lines) = (Vec::new(), Vec::new());
    for run in &runs {
        if let Some(slice) = delta.run_records::<GlyphRec>(run) {
            glyphs.extend_from_slice(slice);
        }
        if let Some(slice) = delta.run_records::<LineRec>(run) {
            lines.extend_from_slice(slice);
        }
    }
    (runs, glyphs, lines)
}

fn assert_decoration_line(line: &LineRec, glyph: &GlyphRec, paint: Paint) {
    assert_eq!(line.cap(), Some(LineCap::Butt));
    assert_eq!(line.dash(), 0, "solid");
    assert_eq!(line.row(), glyph.row(), "the text's row");
    assert_eq!(line.color_paint(), Some(paint), "the text's paint");
    assert_eq!(line.flags() & flags::SNAP, flags::SNAP);
    assert_eq!(
        line.flags() & flags::LINE_SNAP_ON_SCALE,
        flags::LINE_SNAP_ON_SCALE
    );
}

/// Plex 14 pt at 1x: a 1 pt underline whose top is 1 pt below the
/// baseline, broken by the descenders, and a 1 pt strike whose top is 4 pt
/// above it, unbroken, the underline's pieces first, in one line run
/// before the glyph run (under the glyphs, so stacked rows do not chain
/// their layers), each in the text's row and paint.
#[test]
fn a_decorated_label_draws_its_lines_before_its_glyphs() {
    let base = plex(14.0);
    let (mut phases, ids) = window(
        &[
            base,
            base.underline(),
            base.strikethrough(),
            base.underline().strikethrough(),
        ],
        1.0,
    );
    let text = "gully quay";
    let nodes: Vec<NodeId> = ids
        .iter()
        .map(|&style| mount(&mut phases, Label::new(text, style)))
        .collect();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let engine = phases.text_mut().unwrap();
    let geometry = engine.decoration_geometry(ids[1]).unwrap();
    assert_eq!(engine.decoration_geometry(ids[0]), Some(geometry));
    let (underline, strike) = (geometry.underline, geometry.strike);
    assert!(!underline.hairline && !strike.hairline);
    assert_eq!((underline.offset, underline.thickness), (1.0, 1.0));
    assert_eq!((strike.offset, strike.thickness), (-4.0, 1.0));
    let lines = engine.decorated(text, ids[1], None, 1.0, None).unwrap();
    let [x0, x1] = lines.shaped.displayed_runs()[0].extent().unwrap();
    let list = lines.underline.unwrap().runs().next().unwrap();
    let pieces = list.len();
    let drawn: f32 = list.iter().map(|[a, b]| b - a).sum();
    assert!(
        pieces >= 2 && drawn < x1 - x0 - 1.0,
        "g, y, q and y cut: {list:?}"
    );

    let (runs, _, lines) = records(&delta, nodes[0]);
    assert!(lines.is_empty() && runs.iter().all(|run| run.kind == KindId::Glyph));

    for (node, (strikes, underlines)) in nodes[1..].iter().zip([(0, pieces), (1, 0), (1, pieces)]) {
        let (runs, glyphs, lines) = records(&delta, *node);
        let kinds: Vec<KindId> = runs.iter().map(|run| run.kind).collect();
        assert_eq!(
            kinds,
            [KindId::Line, KindId::Glyph],
            "the lines before the glyphs"
        );
        assert_eq!(lines.len(), strikes + underlines);
        let baseline = glyphs[0].origin[1];
        let left = glyphs[0].origin[0];
        for line in &lines {
            assert_decoration_line(line, &glyphs[0], Paint::slot(3));
            assert_eq!(line.flags() & flags::LINE_BASELINE, 0, "snapped strokes");
            assert_eq!(line.ab[1], line.ab[3], "horizontal");
            assert_eq!(line.width, 1.0);
            assert!(line.ab[0] < line.ab[2]);
            assert!(line.ab[0] >= left - 1.0, "{line:?} starts at the text");
        }
        let strike_y = baseline + strike.offset + 0.5;
        let under_y = baseline + underline.offset + 0.5;
        let struck = lines.iter().filter(|line| line.ab[1] == strike_y).count();
        let under: Vec<&LineRec> = lines.iter().filter(|line| line.ab[1] == under_y).collect();
        assert_eq!((struck, under.len()), (strikes, underlines));
        if strikes > 0 {
            assert_eq!(lines.last().unwrap().ab[1], strike_y, "the strike last");
        }
        for pair in under.windows(2) {
            assert!(pair[0].ab[2] < pair[1].ab[0], "pieces apart, in order");
        }
    }
    assert_eq!(
        phases.recheck_paint(),
        [],
        "the recheck records the same lines"
    );
}

/// Tuffy 13 pt: a hairline underline (T = 0.3174 pt) hung from the glyphs'
/// own baseline: `a` on it exactly, `b` at its centre, its exact width.
#[test]
fn a_hairline_hangs_from_the_glyph_baseline() {
    for scale in [1.0, 2.0] {
        let (mut phases, ids) = window(&[tuffy(13.0).underline()], scale);
        let node = mount(&mut phases, Label::new("max", ids[0]));
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        let underline = phases
            .text_mut()
            .unwrap()
            .decoration_geometry(ids[0])
            .unwrap()
            .underline;
        assert!(underline.hairline, "{underline:?}");
        let (_, glyphs, lines) = records(&delta, node);
        assert_eq!(lines.len(), 1, "no descender, no cut");
        let line = lines[0];
        assert_decoration_line(&line, &glyphs[0], Paint::slot(3));
        assert_eq!(line.flags() & flags::LINE_BASELINE, flags::LINE_BASELINE);
        assert_eq!(line.ab[1], glyphs[0].origin[1], "at {scale}x");
        assert!((line.ab[3] - line.ab[1] - underline.offset).abs() < 1e-5);
        assert_eq!(line.width, underline.thickness);
    }
}

/// A node that draws more texts than it keeps shape handles for (two)
/// strikes every one: past its kept slots the shape path still hands the
/// decorated paint the handle it vouched for.
#[test]
fn every_text_of_a_many_text_node_is_struck() {
    let (mut phases, ids) = window(&[plex(14.0).strikethrough()], 1.0);
    let texts = (0..5).map(|at| format!("label {at}")).collect();
    let node = mount(
        &mut phases,
        Labels {
            texts,
            style: ids[0],
        },
    );
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let (_, glyphs, lines) = records(&delta, node);
    assert!(glyphs.len() >= 5 * 7, "anchor: five labels drawn");
    assert_eq!(lines.len(), 5, "one strike a text");
}

/// Paint's pre-filter passes numeric and decorated styles and carries the
/// numeric bit; Measure's word passes numeric ones only, so a decorated
/// style that is not numeric tries no numeric table: in the first word's
/// 64 styles and past them, where one cold call reads both bits.
#[test]
fn the_numeric_word_leaves_decorated_styles_out() {
    let numeric = plex(14.0).max_lines(1).shaping(TextShaping::Numeric);
    let cases = [
        (plex(14.0), false, false),
        (plex(14.0).underline(), true, false),
        (numeric, true, true),
        (numeric.strikethrough(), true, true),
        (plex(15.0).strikethrough(), true, false),
    ];
    for filler in [0, 66] {
        let mut styles: Vec<TextStyle> =
            (0..filler).map(|at| plex(30.0 + at as f32 * 0.5)).collect();
        styles.extend(cases.iter().map(|case| case.0));
        let (phases, ids) = window(&styles, 1.0);
        for (at, &(_, apart, numeric)) in cases.iter().enumerate() {
            let id = ids[filler + at];
            assert_eq!(
                phases.style_apart(id),
                apart.then_some(numeric),
                "{filler} + {at}"
            );
            assert_eq!(phases.style_maybe_numeric(id), numeric, "{filler} + {at}");
        }
        // An id past every style is drawn apart and tried as numeric.
        let unknown = StyleId::at(u16::try_from(filler + 200).unwrap());
        assert_eq!(phases.style_apart(unknown), Some(true), "{filler}: unknown");
    }
}

/// A numeric decorated style whose text its table does not draw ("n/a")
/// still draws its lines, around its shape: the numeric word sends it to
/// the table first, then, refused, to its lines.
#[test]
fn a_numeric_style_s_refused_text_keeps_its_lines() {
    let style = plex(14.0)
        .max_lines(1)
        .overflow(TextOverflow::Visible)
        .shaping(TextShaping::Numeric)
        .strikethrough();
    let (mut phases, ids) = window(&[style], 1.0);
    assert!(phases.style_maybe_numeric(ids[0]), "anchor: numeric");
    let node = mount(&mut phases, Label::new("n/a", ids[0]));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let (_, glyphs, lines) = records(&delta, node);
    assert!(!glyphs.is_empty(), "anchor: drawn");
    assert_eq!(lines.len(), 1, "its strike");
}

/// A wrapped label and a right-to-left one, underlined and struck: each
/// displayed line has its own underline pieces and its own strike, hung
/// from its own baseline, every line record before the glyphs.
#[test]
fn every_displayed_line_is_decorated_from_its_own_baseline() {
    let style = plex(14.0).max_lines(0).underline().strikethrough();
    let (mut phases, ids) = window(&[style], 1.0);
    let texts = ["gully\nquay jig", "\u{5d0}\u{5d1}\u{5d2} gy"];
    let nodes: Vec<NodeId> = texts
        .iter()
        .map(|text| mount(&mut phases, Label::new(text, ids[0])))
        .collect();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let engine = phases.text_mut().unwrap();
    let geometry = engine.decoration_geometry(ids[0]).unwrap();
    let (underline, strike) = (geometry.underline, geometry.strike);
    assert!(!underline.hairline && !strike.hairline);
    for ((text, node), lines_shaped) in texts.iter().zip(&nodes).zip([2, 1]) {
        let decorated = engine.decorated(text, ids[0], None, 1.0, None).unwrap();
        let shaped_runs = decorated.shaped.displayed_runs();
        assert_eq!(shaped_runs.len(), lines_shaped, "anchor: {text:?}'s lines");
        let kept = decorated.underline.unwrap();
        let pieces: Vec<usize> = shaped_runs
            .iter()
            .zip(kept.runs())
            .map(|(run, pieces)| {
                let [x0, x1] = run.extent().unwrap();
                let drawn: f32 = pieces.iter().map(|[a, b]| b - a).sum();
                assert!(
                    drawn < x1 - x0 - 1.0,
                    "anchor: the descenders cut every line of {text:?}"
                );
                pieces.len()
            })
            .collect();
        let (runs, glyphs, lines) = records(&delta, *node);
        let kinds: Vec<KindId> = runs.iter().map(|run| run.kind).collect();
        assert_eq!(kinds.first(), Some(&KindId::Line), "{text:?}: {kinds:?}");
        assert!(
            kinds[1..].iter().all(|&kind| kind == KindId::Glyph),
            "{text:?}: the lines before the glyphs: {kinds:?}"
        );
        let mut baselines: Vec<f32> = glyphs.iter().map(|glyph| glyph.origin[1]).collect();
        baselines.dedup();
        assert_eq!(baselines.len(), lines_shaped, "{text:?}'s baselines");
        assert_eq!(lines.len(), pieces.iter().sum::<usize>() + lines_shaped);
        for (baseline, pieces) in baselines.iter().zip(&pieces) {
            let at = |offset: f32| baseline + offset + 0.5;
            let under: Vec<&LineRec> = lines
                .iter()
                .filter(|line| line.ab[1] == at(underline.offset))
                .collect();
            let struck = lines
                .iter()
                .filter(|line| line.ab[1] == at(strike.offset))
                .count();
            assert_eq!(
                (under.len(), struck),
                (*pieces, 1),
                "{text:?} at {baseline}"
            );
            for pair in under.windows(2) {
                assert!(
                    pair[0].ab[2] < pair[1].ab[0],
                    "{text:?}: pieces apart, in order"
                );
            }
        }
        for line in &lines {
            assert_decoration_line(line, &glyphs[0], Paint::slot(3));
        }
    }
}

/// At 2x, a label on an even baseline row and one on an odd row: the same
/// offsets from the baseline and the same pieces, from one cut list.
#[test]
fn even_and_odd_rows_share_one_cut_list() {
    let (mut phases, ids) = window(&[plex(16.0).underline()], 2.0);
    let even = mount(&mut phases, Label::new("gully", ids[0]));
    phases.frame(true, &mut FrameDelta::with_capacity(CAP));
    // Half a point lower when the first label's height is whole device
    // pixels even, so the second's baseline row is odd.
    let height = (phases.rect(even).unwrap()[3] * 2.0).round() as i32;
    let mut odd = Label::new("gully", ids[0]);
    odd.at = [0.0, if height % 2 == 0 { 0.5 } else { 0.0 }];
    let odd = mount(&mut phases, odd);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    assert_eq!(phases.text_mut().unwrap().cut_passes(), 1, "one cut list");
    let (_, even_glyphs, even_lines) = records(&delta, even);
    let (_, odd_glyphs, odd_lines) = records(&delta, odd);
    let rows = |glyphs: &[GlyphRec]| (glyphs[0].origin[1] * 2.0) as i32;
    assert_eq!(
        (rows(&odd_glyphs) - rows(&even_glyphs)) % 2,
        1,
        "anchor: odd and even rows"
    );
    assert_eq!(even_lines.len(), odd_lines.len());
    for (a, b) in even_lines.iter().zip(&odd_lines) {
        assert_eq!(
            a.ab[1] - even_glyphs[0].origin[1],
            b.ab[1] - odd_glyphs[0].origin[1]
        );
        assert_eq!([a.ab[0], a.ab[2]], [b.ab[0], b.ab[2]]);
    }
}

/// A figure drawn from its numeric table draws its decoration solid: the
/// comma that cuts the shaped underline cuts nothing here. Its lines go
/// before its glyphs, the underline first, as a shaped run's do.
#[test]
fn a_numeric_figure_draws_its_decoration_solid() {
    let style = plex(14.0)
        .max_lines(1)
        .overflow(TextOverflow::Visible)
        .shaping(TextShaping::Numeric)
        .underline()
        .strikethrough();
    let (mut phases, ids) = window(&[style], 1.0);
    let text = "1,234.56";
    {
        let engine = phases.text_mut().unwrap();
        kui_text::testing::wait_for_numeric_worker(
            &library(),
            || {
                engine.drain_numeric();
                engine.numeric(ids[0]).map(|_| ())
            },
            "numeric table did not land",
        );
        let shaped = engine.decorated(text, ids[0], None, 1.0, None).unwrap();
        let [x0, x1] = shaped.shaped.displayed_runs()[0].extent().unwrap();
        let pieces = shaped.underline.unwrap().runs().next().unwrap();
        let drawn: f32 = pieces.iter().map(|[a, b]| b - a).sum();
        assert!(drawn < x1 - x0 - 1.0, "anchor: the shaped comma cuts");
    }
    let node = mount(&mut phases, Label::new(text, ids[0]));
    let mut delta = FrameDelta::with_capacity(CAP);
    let shapes = phases.text_mut().unwrap().shape_invocations();
    phases.frame(true, &mut delta);
    assert_eq!(
        phases.text_mut().unwrap().shape_invocations(),
        shapes,
        "anchor: drawn from the table"
    );
    let (runs, glyphs, lines) = records(&delta, node);
    assert_eq!(
        runs.iter().map(|run| run.kind).collect::<Vec<_>>(),
        [KindId::Line, KindId::Glyph],
        "the lines before the glyphs"
    );
    assert_eq!(lines.len(), 2, "one solid underline, one strike");
    let baseline = glyphs[0].origin[1];
    assert!(lines[0].ab[1] > baseline, "the underline first: {lines:?}");
    assert!(lines[1].ab[1] < baseline, "then the strike: {lines:?}");
    for line in &lines {
        assert_decoration_line(line, &glyphs[0], Paint::slot(3));
        assert_eq!(line.ab[0], glyphs[0].origin[0].floor());
    }
    assert_eq!(phases.recheck_paint(), []);
}

/// `PaintCx::decoration`: one line each, solid, dashed or dotted (the
/// built-in dash ids), thick at `ceil(2T)` points from the regular top,
/// hung from the given baseline in the node's units.
#[test]
fn the_decoration_verb_draws_one_line() {
    let (mut phases, ids) = window(&[plex(14.0)], 1.0);
    let lines = [
        DecorationLine::new(DecorationKind::Underline),
        DecorationLine::new(DecorationKind::Underline)
            .thick()
            .dash(DecorationDash::Dashed),
        DecorationLine::new(DecorationKind::Strikethrough).dash(DecorationDash::Dotted),
    ];
    let nodes: Vec<NodeId> = lines
        .iter()
        .map(|&line| {
            let mut label = Label::new("x", ids[0]);
            label.verb = Some(line);
            mount(&mut phases, label)
        })
        .collect();
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let engine = phases.text_mut().unwrap();
    let geometry = engine.decoration_geometry(ids[0]).unwrap();
    let text_baseline = engine
        .shape("x", ids[0], None, 1.0)
        .unwrap()
        .displayed_runs()[0]
        .baseline() as f32;
    for (index, (node, line)) in nodes.iter().zip(lines).enumerate() {
        let (_, glyphs, records) = records(&delta, *node);
        assert_eq!(records.len(), 1);
        let record = records[0];
        assert_eq!(record.dash(), [0, 1, 2][index]);
        let stroke = line.stroke(&geometry);
        assert!(!stroke.hairline);
        assert_eq!(record.width, stroke.thickness);
        // The node's origin, from its text's glyph.
        let [x, y] = [
            glyphs[0].origin[0].floor(),
            glyphs[0].origin[1] - text_baseline,
        ];
        assert_eq!([record.ab[0], record.ab[2]], [x + 2.0, x + 40.0]);
        let centre = y + 12.0 + stroke.offset + stroke.thickness / 2.0;
        assert_eq!([record.ab[1], record.ab[3]], [centre, centre]);
        assert_eq!(record.cap(), Some(LineCap::Butt));
        assert_eq!(record.color_paint(), Some(Paint::slot(3)));
        assert_eq!(record.flags() & flags::LINE_BASELINE, 0);
    }
    let width = |index: usize| records(&delta, nodes[index]).2[0].width;
    let raw = geometry.underline.raw;
    assert_eq!(width(1), (2.0 * raw).ceil(), "thick is ceil(2T): T = {raw}");
}

/// `PaintCx::decoration` snaps as the text verbs do: with the node's offset
/// on a half point (2x) and the text's `at` on a half device pixel (0.3
/// of one at 1.5x, where a half sits on float error), the verb's
/// underline, given `at` plus the text's whole-pixel baseline, hangs from
/// the glyphs' own baseline row and its ends sit whole device pixels from
/// their pen. A node's offset is a whole number of device pixels (each
/// offset rounded on the way up to its segment root), so rounding the
/// offset and the point apart or rounding their sum agree on every offset
/// a layout makes; the verb takes the text verbs' own rounding, which is
/// what keeps the two together.
#[test]
fn the_decoration_verb_snaps_as_the_text_verbs_do() {
    for scale in [1.0_f32, 1.5, 2.0] {
        let (mut phases, ids) = window(&[plex(14.0)], scale);
        let baseline_px = phases
            .text_mut()
            .unwrap()
            .shape("x", ids[0], None, scale)
            .unwrap()
            .displayed_runs()[0]
            .baseline();
        mount(&mut phases, Spacer(10.5));
        let nudge = if scale == 1.5 { 0.3 } else { 0.5 } / scale;
        let mut label = Label::new("x", ids[0]);
        label.at = [nudge, nudge];
        label.verb = Some(DecorationLine::new(DecorationKind::Underline));
        label.verb_at = (
            [nudge + 2.0, nudge + 40.0],
            nudge + baseline_px as f32 / scale,
        );
        let node = mount(&mut phases, label);
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        let rect = phases.abs_rect(node).unwrap();
        if scale == 2.0 {
            assert_eq!(rect[1].fract(), 0.5, "anchor: the offset on a half point");
        }
        // The run's origin, as the text verbs place it.
        let origin = [
            (rect[0] * scale).round() + (nudge * scale + 0.5).floor(),
            (rect[1] * scale).round() + (nudge * scale + 0.5).floor(),
        ];
        let geometry = phases
            .text_mut()
            .unwrap()
            .decoration_geometry(ids[0])
            .unwrap();
        let (_, glyphs, lines) = records(&delta, node);
        assert_eq!(
            glyphs[0].origin[1],
            (origin[1] + baseline_px as f32) / scale,
            "anchor: the glyphs' baseline row at {scale}x"
        );
        let stroke = geometry.underline;
        assert!(!stroke.hairline);
        let centre = glyphs[0].origin[1] + stroke.offset + stroke.thickness / 2.0;
        let line = lines[0];
        assert_eq!([line.ab[1], line.ab[3]], [centre, centre], "{scale}x");
        let x = |points: f32| (origin[0] + points * scale) / scale;
        assert_eq!([line.ab[0], line.ab[2]], [x(2.0), x(40.0)], "{scale}x");
    }
}
