//! Numeric figures' decorations (F-689): an underlined figure drawn from
//! its numeric table skips ink as the same text shaped does, its pieces
//! within a device pixel of the shape's, so nothing moves when its table
//! lands or when an ellipsizing figure falls back to its shape; its strike
//! is drawn whole, after its underline and before its glyphs; and a warm
//! paint allocates nothing.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, OnceLock};

use kui_core::layout::{Align2, Flex, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, PAINT, PaintCx, Phases, Rd, TextConfig, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphRec, KindId, LineCap, LineRec, Paint, Record, flags,
};
use kui_text::{
    DeclaredStyles, FontLibrary, NumericStatus, StyleId, TextOverflow, TextShaping, TextStyle,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 256,
    runs: 512,
    edits: 128,
    ids: 256,
};

/// The bundled IBM Plex Sans alone, shared by the tests that hold no proof.
fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// A one-line numeric style of IBM Plex Sans at `size` points.
fn figure(size: f32) -> TextStyle {
    TextStyle::default()
        .font_size(size)
        .max_lines(1)
        .overflow(TextOverflow::Visible)
        .shaping(TextShaping::Numeric)
}

/// One figure, `texts[shown]`, drawn `at` from the node's origin; within
/// `width` points when it has one.
struct Figure {
    texts: Vec<String>,
    shown: usize,
    style: StyleId,
    at: [f32; 2],
    width: Option<f32>,
}

impl Figure {
    fn new(text: &str, style: StyleId) -> Self {
        Self {
            texts: vec![text.to_owned()],
            shown: 0,
            style,
            at: [0.0, 0.0],
            width: None,
        }
    }
}

impl Body for Figure {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let text = &self.texts[self.shown];
        match self.width {
            Some(width) => cx.text_within(text, self.style, width).size,
            None => cx.text(text, self.style).size,
        }
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let text = &self.texts[self.shown];
        let (at, align, paint) = (self.at, Align2::LEFT_TOP, Paint::slot(3));
        match self.width {
            Some(width) => cx.text_str_within(at, text, self.style, width, align, paint),
            None => cx.text_str(at, text, self.style, align, paint),
        }
    }
}

/// A window at `scale` on `library` with `styles` declared, and a wake
/// counter.
fn window(
    library: &Arc<FontLibrary>,
    styles: &[TextStyle],
    scale: f32,
) -> (Phases, Vec<StyleId>, Arc<AtomicUsize>) {
    let mut declared = DeclaredStyles::new();
    let ids = styles.iter().map(|style| declared.declare(style)).collect();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake = {
        let wakes = Arc::clone(&wakes);
        move || {
            wakes.fetch_add(1, Ordering::Release);
        }
    };
    let cfg = Config {
        nodes: 128,
        ..Config::default()
    }
    .with_text(TextConfig::new(Arc::clone(library), declared));
    let mut phases = Phases::new(cfg, wake, Flex::column());
    phases.set_viewport(800, 600, scale);
    (phases, ids, wakes)
}

/// Drain until every one of `ids`' tables has landed.
fn wait_for_tables(library: &FontLibrary, phases: &mut Phases, ids: &[StyleId]) {
    let engine = phases.text_mut().expect("a window with text");
    kui_text::testing::wait_for_numeric_worker(
        library,
        || {
            engine.drain_numeric();
            ids.iter()
                .all(|&id| engine.numeric(id).is_some())
                .then_some(())
        },
        "numeric table did not land",
    );
}

fn mount(phases: &mut Phases, figure: Figure) -> NodeId {
    let root = phases.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Line, 8).glyph_run(16),
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    };
    phases
        .lease()
        .mount(Some(root), At::End, spec, figure)
        .unwrap()
}

/// A node's run kinds, glyphs and lines in `delta`.
fn records(delta: &FrameDelta, node: NodeId) -> (Vec<KindId>, Vec<GlyphRec>, Vec<LineRec>) {
    let write = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())
        .expect("the node wrote its segment");
    let runs = delta.runs_of(write);
    let (mut glyphs, mut lines) = (Vec::new(), Vec::new());
    for run in runs {
        if let Some(slice) = delta.run_records::<GlyphRec>(run) {
            glyphs.extend_from_slice(slice);
        }
        if let Some(slice) = delta.run_records::<LineRec>(run) {
            lines.extend_from_slice(slice);
        }
    }
    (runs.iter().map(|run| run.kind).collect(), glyphs, lines)
}

/// The underline's pieces among `lines` (those below the glyphs'
/// baseline), in device pixels.
fn underline_px(lines: &[LineRec], glyphs: &[GlyphRec], scale: f32) -> Vec<[f32; 2]> {
    let baseline = glyphs[0].origin[1];
    lines
        .iter()
        .filter(|line| line.ab[1] > baseline)
        .map(|line| [line.ab[0] * scale, line.ab[2] * scale])
        .collect()
}

/// `text`'s underline pieces shaped in `style` at `scale` within `max_px`,
/// in device pixels from the text's left.
fn shaped_pieces(
    phases: &mut Phases,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Vec<[f32; 2]> {
    shaped(phases, text, style, max_px, scale).pieces
}

/// An underline as drawn: its glyphs' pen positions and its pieces, in
/// device pixels from one origin, and where it hangs (its pieces' y ends
/// and width, in points; `None` for one drawn from no records).
#[derive(Debug)]
struct Drawn {
    xs: Vec<f32>,
    pieces: Vec<[f32; 2]>,
    hangs: Option<[f32; 3]>,
}

impl Drawn {
    /// A node's, from its records.
    fn of(lines: &[LineRec], glyphs: &[GlyphRec], scale: f32) -> Self {
        let baseline = glyphs[0].origin[1];
        let under: Vec<&LineRec> = lines.iter().filter(|line| line.ab[1] > baseline).collect();
        let hangs = under
            .first()
            .map(|line| [line.ab[1], line.ab[3], line.width]);
        assert!(
            under
                .iter()
                .all(|line| Some([line.ab[1], line.ab[3], line.width]) == hangs),
            "one row: {lines:?}"
        );
        Self {
            xs: glyphs.iter().map(|glyph| glyph.origin[0] * scale).collect(),
            pieces: underline_px(lines, glyphs, scale),
            hangs,
        }
    }

    /// The cuts between its pieces, in order, each from the pen position
    /// of the glyph that makes it: the comma's or a bracket's, the k-th of
    /// `text`'s (the glyphs of the numeric alphabet that reach below the
    /// baseline; one glyph a byte).
    fn cuts(&self, text: &str) -> Vec<(usize, [f32; 2])> {
        let cutters: Vec<usize> = (text.bytes().enumerate())
            .filter(|(_, byte)| b",()".contains(byte))
            .map(|(at, _)| at)
            .collect();
        let gaps: Vec<[f32; 2]> = (self.pieces.windows(2))
            .map(|pair| [pair[0][1], pair[1][0]])
            .collect();
        assert_eq!(
            gaps.len(),
            cutters.len(),
            "{text:?}: a cut a comma or bracket: {self:?}"
        );
        (cutters.into_iter().zip(gaps))
            .map(|(at, [left, right])| (at, [left - self.xs[at], right - self.xs[at]]))
            .collect()
    }
}

/// `text` shaped in `style` at `scale` within `max_px`, from the text's
/// left.
fn shaped(
    phases: &mut Phases,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Drawn {
    let engine = phases.text_mut().unwrap();
    let lines = engine.decorated(text, style, max_px, scale, None).unwrap();
    let run = &lines.shaped.displayed_runs()[0];
    let pieces = lines.underline.unwrap().runs().next().unwrap();
    Drawn {
        xs: run.located().map(|(_, [x, _])| x as f32).collect(),
        pieces: pieces.to_vec(),
        hangs: None,
    }
}

/// Each glyph cuts where it cuts in `shaped`, within a device pixel of its
/// own pen position, and the first piece starts as far from the first
/// glyph: what holds when 1x places the digits on whole pixels and the
/// shape does not quite.
fn assert_same_cuts(drawn: &Drawn, shaped: &Drawn, text: &str, at: &str) {
    assert_eq!(
        drawn.pieces.len(),
        shaped.pieces.len(),
        "{at}: {drawn:?} against {shaped:?}"
    );
    for ((i, a), (_, b)) in drawn.cuts(text).into_iter().zip(shaped.cuts(text)) {
        assert!(
            (a[0] - b[0]).abs() <= 1.0 && (a[1] - b[1]).abs() <= 1.0,
            "{at}: glyph {i}: {a:?} against {b:?}"
        );
    }
    let start = |d: &Drawn| d.pieces[0][0] - d.xs[0];
    assert!(
        (start(drawn) - start(shaped)).abs() <= 1.0,
        "{at}: {drawn:?} against {shaped:?}"
    );
}

/// Whether a figure at `size` points places its digits on whole pixels at
/// `scale` (the window's 1x pitch: below 1.5x, up to 24 device pixels).
fn snaps(size: f32, scale: f32) -> bool {
    scale < 1.5 && size * scale <= 24.0
}

/// The same number of pieces, each end within a device pixel.
fn assert_close(drawn: &[[f32; 2]], shaped: &[[f32; 2]], at: &str) {
    assert_eq!(
        drawn.len(),
        shaped.len(),
        "{at}: {drawn:?} against {shaped:?}"
    );
    for (a, b) in drawn.iter().zip(shaped) {
        assert!(
            (a[0] - b[0]).abs() <= 1.0 && (a[1] - b[1]).abs() <= 1.0,
            "{at}: {drawn:?} against {shaped:?}"
        );
    }
}

const TEXTS: [&str; 6] = [
    "1,234.56",
    "(9,876.50)",
    "-0,42",
    "1,000,000.00",
    "+12:30",
    "98.6%",
];

/// At every size and scale, a figure drawn from its table cuts its
/// underline where its text shaped cuts it: each piece within a device
/// pixel of the shape's where the figure's glyphs are the shape's, and
/// where 1x places the digits on whole pixels (and the shape does not
/// quite), each glyph's cut within a device pixel of the shape's from the
/// glyph. The comma and the brackets cut, the digits do not. No shape is
/// made to draw them.
#[test]
fn a_figure_s_underline_pieces_match_its_shape_s() {
    let library = library();
    let sizes = [11.0, 13.0, 14.0, 16.0, 20.0];
    let styles: Vec<TextStyle> = sizes.map(|size| figure(size).underline()).to_vec();
    for scale in [1.0, 1.25, 1.5, 2.0, 3.0] {
        let (mut phases, ids, _) = window(&library, &styles, scale);
        wait_for_tables(&library, &mut phases, &ids);
        let mut nodes = Vec::new();
        for (&id, &size) in ids.iter().zip(&sizes) {
            for text in TEXTS {
                nodes.push((mount(&mut phases, Figure::new(text, id)), id, size, text));
            }
        }
        let mut delta = FrameDelta::with_capacity(CAP);
        let shapes = phases.text().unwrap().shape_invocations();
        phases.frame(true, &mut delta);
        assert_eq!(
            phases.text().unwrap().shape_invocations(),
            shapes,
            "anchor: {scale}x drew from the tables"
        );
        for (node, id, size, text) in nodes {
            let at = format!("{text:?} at {size} pt, {scale}x");
            let (kinds, glyphs, lines) = records(&delta, node);
            assert_eq!(kinds, [KindId::Line, KindId::Glyph], "{at}");
            let drawn = Drawn::of(&lines, &glyphs, scale);
            assert_eq!(drawn.pieces.len(), lines.len(), "{at}: no strike");
            let cutters = text.matches([',', '(', ')']).count();
            assert!(drawn.pieces.len() > cutters.min(1), "{at}: cut: {drawn:?}");
            let shape = shaped(&mut phases, text, id, None, scale);
            assert_same_cuts(&drawn, &shape, text, &at);
            if !snaps(size, scale) {
                assert_eq!(drawn.xs, shape.xs, "anchor: {at}: the shape's glyphs");
                assert_close(&drawn.pieces, &shape.pieces, &at);
            }
            if !text.ends_with(')') {
                // To the figure's right, where 1x places the digits too.
                let right = phases.rect(node).unwrap()[2] * scale;
                let end = drawn.pieces.last().unwrap()[1];
                assert!((end - right).abs() < 1e-3, "{at}: {end} against {right}");
            }
        }
        assert_eq!(phases.recheck_paint(), [], "{scale}x");
    }
}

/// A figure drawn while its table is pending is shaped, and cuts its
/// underline; once the table lands it is drawn from the table and cuts
/// it in the same places, within a device pixel, so the underline does
/// not switch to solid. (At 1x the table places the digits on whole
/// pixels, so the glyphs themselves move, and their cuts with them.)
#[test]
fn an_underlined_figure_keeps_its_pieces_when_its_table_lands() {
    for scale in [1.0, 2.0] {
        let library = Arc::new(kui_text::testing::plex_sans());
        let barrier = Arc::new(Barrier::new(2));
        kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));
        let (mut phases, ids, wakes) = window(&library, &[figure(14.0).underline()], scale);
        let texts = ["1,234.56", "(1,234.56)"];
        let nodes: Vec<NodeId> = texts
            .into_iter()
            .map(|text| mount(&mut phases, Figure::new(text, ids[0])))
            .collect();
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        assert!(matches!(
            phases.text().unwrap().numeric_status(ids[0]),
            Some((_, NumericStatus::Pending))
        ));
        let pending: Vec<Drawn> = nodes
            .iter()
            .map(|&node| {
                let (_, glyphs, lines) = records(&delta, node);
                Drawn::of(&lines, &glyphs, scale)
            })
            .collect();
        barrier.wait();
        kui_text::testing::hold_numeric_proof(&library, None);
        kui_text::testing::wait_for_numeric_worker(
            &library,
            || (wakes.load(Ordering::Acquire) >= 1).then_some(()),
            "the window was not woken",
        );
        let shapes = phases.text().unwrap().shape_invocations();
        delta.reset();
        phases.frame(false, &mut delta);
        assert!(matches!(
            phases.text().unwrap().numeric_status(ids[0]),
            Some((_, NumericStatus::Ready(_)))
        ));
        assert_eq!(
            phases.text().unwrap().shape_invocations(),
            shapes,
            "anchor: drawn from the table at {scale}x"
        );
        for ((&node, before), text) in nodes.iter().zip(&pending).zip(texts) {
            let (_, glyphs, lines) = records(&delta, node);
            let landed = Drawn::of(&lines, &glyphs, scale);
            assert!(landed.pieces.len() >= 2, "anchor: cut: {landed:?}");
            let at = format!("landing at {scale}x");
            assert_same_cuts(&landed, before, text, &at);
            if !snaps(14.0, scale) {
                assert_close(&landed.pieces, &before.pieces, &at);
            }
            assert_eq!(landed.hangs, before.hangs, "{at}: where it hangs");
        }
        assert_eq!(phases.recheck_paint(), []);
    }
}

/// An ellipsizing figure drawn from its table while it fits, then cut
/// off and shaped once its box is too narrow: the comma cuts the same
/// place in both (and the shaped one's pieces are its shape's).
#[test]
fn an_ellipsizing_figure_cuts_at_the_same_place_when_it_falls_back() {
    let library = library();
    let style = figure(14.0).overflow(TextOverflow::Ellipsis).underline();
    for scale in [1.0, 2.0] {
        let (mut phases, ids, _) = window(&library, &[style], scale);
        wait_for_tables(&library, &mut phases, &ids);
        let text = "1,234,567.89";
        let mut wide = Figure::new(text, ids[0]);
        wide.width = Some(300.0);
        let mut narrow = Figure::new(text, ids[0]);
        narrow.width = Some(40.0);
        let (wide, narrow) = (mount(&mut phases, wide), mount(&mut phases, narrow));
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        let (_, glyphs, lines) = records(&delta, wide);
        let whole = underline_px(&lines, &glyphs, scale);
        let (_, glyphs, lines) = records(&delta, narrow);
        let cut_off = underline_px(&lines, &glyphs, scale);
        let max_px = Some((40.0 * scale) as u32);
        let shaped = shaped_pieces(&mut phases, text, ids[0], max_px, scale);
        assert_eq!(cut_off, shaped, "the cut-off figure is its shape's");
        assert!(
            whole.len() > cut_off.len() && cut_off.len() >= 2,
            "anchor: {whole:?} and {cut_off:?}"
        );
        assert_close(
            &whole[..1],
            &cut_off[..1],
            &format!("{scale}x: the first comma"),
        );
        assert!(
            (whole[1][0] - cut_off[1][0]).abs() <= 1.0,
            "{scale}x: after the first comma: {whole:?} and {cut_off:?}"
        );
    }
}

/// Underlined and struck, drawn 5 points in: the underline's pieces, cut
/// at the comma, from the figure's left, then the strike whole from the
/// same left, both before the glyphs, in the figure's row and paint.
#[test]
fn a_struck_figure_draws_its_strike_whole_after_its_underline() {
    let library = library();
    let (mut phases, ids, _) = window(&library, &[figure(14.0).underline().strikethrough()], 1.0);
    wait_for_tables(&library, &mut phases, &ids);
    let mut struck = Figure::new("1,234.56", ids[0]);
    struck.at = [5.0, 0.0];
    let node = mount(&mut phases, struck);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let (kinds, glyphs, lines) = records(&delta, node);
    assert_eq!(kinds, [KindId::Line, KindId::Glyph], "the lines first");
    assert_eq!(glyphs[0].origin[0], 5.0, "anchor: 5 points in");
    let baseline = glyphs[0].origin[1];
    let pieces = lines
        .iter()
        .take_while(|line| line.ab[1] > baseline)
        .count();
    assert!(pieces >= 2, "the comma cuts: {lines:?}");
    assert_eq!(lines.len(), pieces + 1, "then one strike: {lines:?}");
    let strike = lines[pieces];
    assert!(strike.ab[1] < baseline, "{strike:?}");
    assert_eq!(strike.ab[0], glyphs[0].origin[0].floor(), "from the left");
    assert_eq!(strike.ab[0], lines[0].ab[0], "where the underline starts");
    assert!(
        strike.ab[2] >= lines[pieces - 1].ab[2],
        "to where it ends: {lines:?}"
    );
    for line in &lines {
        assert_eq!(line.cap(), Some(LineCap::Butt));
        assert_eq!(line.dash(), 0, "solid");
        assert_eq!(line.row(), glyphs[0].row());
        assert_eq!(line.color_paint(), Some(Paint::slot(3)));
        assert_eq!(line.flags() & flags::SNAP, flags::SNAP);
        assert_eq!(
            line.flags() & flags::LINE_SNAP_ON_SCALE,
            flags::LINE_SNAP_ON_SCALE
        );
        assert_eq!(line.ab[1], line.ab[3], "horizontal");
    }
    assert_eq!(phases.recheck_paint(), []);
}

/// Ticking through 64 underlined, struck amounts, each drawn from the
/// table with its comma cut: once each has been drawn, a frame that
/// measures and paints one again allocates nothing and shapes nothing.
#[test]
fn a_warm_underlined_figure_paints_without_allocating() {
    let (control, boxed) = allocations(|| std::hint::black_box(Box::new(7_u64)));
    assert!(control >= 1, "the counter counts: {control}");
    drop(boxed);
    let library = library();
    for scale in [1.0, 2.0] {
        let style = figure(13.0).underline().strikethrough();
        let (mut phases, ids, _) = window(&library, &[style], scale);
        wait_for_tables(&library, &mut phases, &ids);
        let mut amounts = Figure::new("", ids[0]);
        amounts.texts = (0..64_u32)
            .map(|k| format!("1,{:03}.{:02}", 200 + 7 * k, (13 * k) % 100))
            .collect();
        let node = mount(&mut phases, amounts);
        let mut delta = FrameDelta::with_capacity(CAP);
        phases.frame(true, &mut delta);
        let show = |phases: &mut Phases, delta: &mut FrameDelta, shown: usize| {
            {
                let mut lease = phases.lease();
                lease.body_mut::<Figure>(node).unwrap().shown = shown;
                lease.dirty(node, LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)));
            }
            delta.reset();
            phases.frame(false, delta);
        };
        for shown in (1..64).chain([0]) {
            show(&mut phases, &mut delta, shown);
            let (_, glyphs, lines) = records(&delta, node);
            let under = underline_px(&lines, &glyphs, scale);
            assert!(under.len() >= 2, "{scale}x, amount {shown}: cut: {under:?}");
        }
        let shapes = phases.text().unwrap().shape_invocations();
        let (allocs, ()) = allocations(|| {
            for round in 0..2 {
                for shown in 0..64 {
                    show(&mut phases, &mut delta, (shown + round) % 64);
                }
            }
        });
        assert_eq!(allocs, 0, "{scale}x: warm frames allocate nothing");
        assert_eq!(phases.text().unwrap().shape_invocations(), shapes);
    }
}

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}
