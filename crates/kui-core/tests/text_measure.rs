//! Measure's text verbs (F-211a and F-211c): a label's size and baselines
//! from the window's engine at the device scale, shaped once and drawn
//! from the same shape, at whole-pixel widths, and laid out again when its
//! pixels or the engine change; a re-break at an unchanged size, the climb
//! to a tight ancestor, and a memo's backdating with text.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use kui_core::cells::Local;
use kui_core::layout::{Constraints, Size, snap, text_px};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, Memo, PaintCx, Phases, Rd, StateId, TextConfig, TextSize,
    lane,
};
use kui_core::slots::At;
use kui_records::FrameDelta;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextEngine, TextOverflow, TextStyle};

/// A label's spec: it draws its text, so it declares a segment (Paint
/// runs only on a node with one).
fn label() -> MountSpec {
    MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default())
}

fn library() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The declared styles, by index.
const WRAP: usize = 0;
/// One line, never cut (`Visible`).
const LINE: usize = 1;
const CUT: usize = 2;
const BIG: usize = 3;
const TRACK: usize = 4;
const TWO: usize = 5;
/// Two lines, negatively tracked.
const TRACK2: usize = 6;

fn declared() -> (DeclaredStyles, Vec<StyleId>) {
    let base = TextStyle::default().font_size(14.0);
    let mut declared = DeclaredStyles::new();
    let ids = [
        base,
        base.max_lines(1).overflow(TextOverflow::Visible),
        base.single_line().overflow(TextOverflow::Ellipsis),
        TextStyle::default().font_size(21.0),
        base.letter_spacing(-0.6),
        base.max_lines(2).overflow(TextOverflow::Visible),
        base.letter_spacing(-0.6)
            .max_lines(2)
            .overflow(TextOverflow::Visible),
    ]
    .iter()
    .map(|style| declared.declare(style))
    .collect::<Vec<_>>();
    assert_eq!(declared.styles().len(), ids.len(), "distinct styles");
    (declared, ids)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What a label saw in its last Measure and Paint.
#[derive(Debug, Default)]
struct Seen {
    measures: u32,
    paints: u32,
    size: Option<TextSize>,
    measured: bool,
    width: Option<u32>,
}

/// A one-string leaf: its text's size, its first baseline declared.
struct Label {
    text: Arc<Mutex<String>>,
    style: StyleId,
    seen: Arc<Mutex<Seen>>,
}

impl Body for Label {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.text(&lock(&self.text), self.style);
        if let Some(y) = size.first_baseline {
            cx.set_baseline(y);
        }
        let mut seen = lock(&self.seen);
        seen.measures += 1;
        seen.size = Some(size);
        size.size
    }

    fn paint(&mut self, _: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let mut seen = lock(&self.seen);
        seen.paints += 1;
        seen.measured = cx.measured();
        seen.width = cx.text_width_px();
    }
}

/// The root: its children in a column, each under a width it is told and
/// a min width; with an ask, it first asks its first child's size, dry,
/// at that width.
struct Column {
    width: Arc<AtomicU32>,
    min: f32,
    ask: Arc<AtomicU32>,
    asked: Arc<Mutex<Option<Size>>>,
    runs: Arc<AtomicU32>,
}

impl Body for Column {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let width = f32::from_bits(self.width.load(Ordering::Relaxed));
        let max = Size::new(width, f32::INFINITY);
        let min = Size::new(self.min, 0.0);
        let ask = f32::from_bits(self.ask.load(Ordering::Relaxed));
        let mut child = cx.first_child();
        while let Some(at) = child {
            if ask > 0.0 && Some(at) == cx.first_child() {
                let c = Constraints {
                    min: Size::ZERO,
                    max: Size::new(ask, f32::INFINITY),
                };
                *lock(&self.asked) = Some(cx.size_of(at, c));
            }
            cx.measure(at, Constraints { min, max });
            child = cx.next_sibling(at);
        }
        cx.constraints().max
    }
}

struct Probe {
    node: NodeId,
    text: Arc<Mutex<String>>,
    style: StyleId,
    seen: Arc<Mutex<Seen>>,
}

/// A window at `scale` whose root lays `labels` out under `width`.
struct Rig {
    phases: Phases,
    delta: FrameDelta,
    labels: Vec<Probe>,
    width: Arc<AtomicU32>,
    ask: Arc<AtomicU32>,
    asked: Arc<Mutex<Option<Size>>>,
    runs: Arc<AtomicU32>,
    scale: f32,
}

impl Rig {
    fn new(scale: f32, width: f32, min: f32, labels: &[(&str, usize)]) -> Self {
        let (styles, ids) = declared();
        let config = Config::default().with_text(TextConfig::new(library(), styles));
        let (width, runs) = (Arc::new(AtomicU32::new(width.to_bits())), Arc::default());
        let (ask, asked): (Arc<AtomicU32>, Arc<Mutex<Option<Size>>>) = Default::default();
        let root = Column {
            width: Arc::clone(&width),
            min,
            ask: Arc::clone(&ask),
            asked: Arc::clone(&asked),
            runs: Arc::clone(&runs),
        };
        let mut phases = Phases::new(config, || {}, root);
        phases.set_viewport(1600, 1200, scale);
        let mut lease = phases.lease();
        let parent = lease.root();
        let labels = labels
            .iter()
            .map(|&(text, style)| {
                let (text, seen) = (Arc::new(Mutex::new(text.to_owned())), Arc::default());
                let body = Label {
                    text: Arc::clone(&text),
                    style: ids[style],
                    seen: Arc::clone(&seen),
                };
                let node = lease
                    .mount(Some(parent), At::End, label(), body)
                    .expect("a mount");
                Probe {
                    node,
                    text,
                    style: ids[style],
                    seen,
                }
            })
            .collect();
        Self {
            phases,
            delta: FrameDelta::new(),
            labels,
            width,
            ask,
            asked,
            runs,
            scale,
        }
    }

    fn frame(&mut self) {
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
    }

    fn engine(&mut self) -> &mut TextEngine {
        self.phases.text_mut().expect("a window with text")
    }

    fn shapes(&mut self) -> u64 {
        self.engine().shape_invocations()
    }

    fn set_width(&mut self, width: f32) {
        self.width.store(width.to_bits(), Ordering::Relaxed);
        let mut lease = self.phases.lease();
        let root = lease.root();
        lease.dirty(root, LaneBits::from_bits(1 << MEASURE));
    }

    fn set_text(&mut self, label: usize, text: &str) {
        text.clone_into(&mut lock(&self.labels[label].text));
        let node = self.labels[label].node;
        self.phases
            .lease()
            .dirty(node, LaneBits::from_bits(1 << MEASURE));
    }

    fn seen(&self, label: usize) -> std::sync::MutexGuard<'_, Seen> {
        lock(&self.labels[label].seen)
    }

    /// What paint would draw for `label`: the shape at the width it was
    /// measured at, with the shapes that took (0: Measure's shape, a hit).
    fn paint_shape(&mut self, label: usize) -> (Size, Option<i32>, usize, u64) {
        let width = {
            let seen = self.seen(label);
            assert!(seen.paints > 0 && seen.measured, "painted and measured");
            seen.width
        };
        let (text, style, scale) = (
            lock(&self.labels[label].text).clone(),
            self.labels[label].style,
            self.scale,
        );
        let before = self.shapes();
        let shape = self
            .engine()
            .shape(&text, style, width, scale)
            .expect("a known style");
        let runs = shape.displayed_runs();
        let row = runs
            .first()
            .and_then(|run| run.located().next())
            .map(|(_, at)| at[1]);
        let glyphs = runs.iter().map(|run| run.located().len()).sum();
        let size = Size::new(shape.size().width, shape.size().height);
        (size, row, glyphs, self.shapes() - before)
    }

    /// The rows paint's shape draws `label`'s first and last shown lines on.
    fn drawn_rows(&mut self, label: usize) -> (Option<i32>, Option<i32>) {
        let width = self.seen(label).width;
        let (text, style, scale) = (
            lock(&self.labels[label].text).clone(),
            self.labels[label].style,
            self.scale,
        );
        let shape = self
            .engine()
            .shape(&text, style, width, scale)
            .expect("a known style");
        let row = |run: Option<&kui_text::GlyphRun>| {
            run.and_then(|run| run.located().next())
                .map(|(_, at)| at[1])
        };
        let runs = shape.displayed_runs();
        (row(runs.first()), row(runs.last()))
    }

    fn rect(&self, label: usize) -> [f32; 4] {
        self.phases.rect(self.labels[label].node).expect("mounted")
    }
}

const SCALES: [f32; 4] = [1.0, 1.5, 1.75, 2.0];
const LONG: &str = "Fast prices drawn in a few short lines";

/// Measure then Paint of a new string shapes once, for every kind of
/// style, at fractional scales, with a min width that makes the rect
/// wider than the text but narrower than its limit, and with lines hidden
/// or right to left: paint asks at Measure's pixels, not the rect's.
/// Single-line `Visible` text ignores its width: that case is a control.
#[test]
fn measure_then_paint_shapes_a_new_string_once() {
    let cases: [(&str, usize, f32, f32); 8] = [
        (LONG, WRAP, 60.0, 0.0),
        (LONG, WRAP, f32::INFINITY, 0.0),
        (LONG, LINE, 60.0, 0.0),
        (LONG, CUT, 60.0, 0.0),
        (LONG, WRAP, 120.0, 119.0),
        (LONG, TRACK, 60.0, 0.0),
        (LONG, TWO, 50.0, 0.0),
        ("שלום עולם", WRAP, 40.0, 0.0),
    ];
    for scale in SCALES {
        for (text, style, width, min) in cases {
            let mut rig = Rig::new(scale, width, min, &[(text, style)]);
            let before = rig.shapes();
            rig.frame();
            let (size, _, _, shaped) = rig.paint_shape(0);
            let case = format!("{text:?} in style {style} at {width} ({scale})");
            assert_eq!(shaped, 0, "{case}: paint's shape is Measure's");
            // The limit's pixels once the runner snaps it to the grid.
            let limit = text_px(snap(width, scale), scale);
            assert_eq!(rig.seen(0).width, limit, "{case}");
            assert_eq!(rig.shapes() - before, 1, "{case}: one shape");
            let measured = rig.seen(0).size.expect("measured").size;
            assert_eq!(
                measured,
                Size::new(size.width / scale, size.height / scale),
                "{case}: the shape's size, whole pixels"
            );
            let rect = rig.rect(0);
            assert_eq!(rect[2], snap(measured.width.max(min).min(width), scale));
            if min > 0.0 {
                assert!(rect[2] < width, "{case}: the rect is not the limit");
            }
            // A new string: one shape more.
            rig.set_text(0, "Another string");
            rig.frame();
            assert_eq!(
                rig.paint_shape(0).3,
                0,
                "{case}: the new string's paint hits"
            );
            assert_eq!(
                rig.shapes() - before,
                2,
                "{case}: one shape for the new string"
            );
        }
    }
}

/// At 1.75, a single-line ellipsis label exactly as wide as its limit is
/// not cut, at a width whose logical units times the scale fall an ulp
/// short of its pixels: the limit reaches the engine as its own pixels.
#[test]
fn a_label_as_wide_as_its_limit_at_a_fractional_scale_is_not_cut() {
    let scale = 1.75;
    let mut rig = Rig::new(scale, 400.0, 0.0, &[("", CUT)]);
    let style = rig.labels[0].style;
    // A label whose width in pixels comes back short through the units.
    let words = ["a", "e", "i", "m", "x", "0", "items "];
    let (text, px, glyphs) = (1..40)
        .flat_map(|n| words.map(|word| word.repeat(n)))
        .find_map(|text| {
            let shape = rig
                .engine()
                .shape(&text, style, None, scale)
                .expect("known");
            let px = shape.size().width;
            let glyphs = shape.displayed_runs()[0].located().len();
            (snap(px / scale, scale) * scale < px).then_some((text, px, glyphs))
        })
        .expect("a width the scale rounds short");
    let limit = snap(px / scale, scale);
    assert_eq!(text_px(limit, scale), Some(px as u32));
    rig.set_text(0, &text);
    rig.set_width(limit);
    rig.frame();
    let (size, _, drawn, shaped) = rig.paint_shape(0);
    assert_eq!(
        (size.width, drawn, shaped),
        (px, glyphs, 0),
        "{text:?} is not cut"
    );
    assert_eq!(rig.rect(0)[2], limit);
}

/// A single-line ellipsis label wider than its limit is cut, to one
/// prefix that Measure sizes and paint draws, with one shape.
#[test]
fn a_too_wide_ellipsis_label_is_cut_once() {
    for scale in SCALES {
        let mut rig = Rig::new(scale, 60.0, 0.0, &[(LONG, CUT)]);
        let style = rig.labels[0].style;
        let whole = rig.engine().shape(LONG, style, None, scale).expect("known");
        let glyphs = whole.displayed_runs()[0].located().len();
        let before = rig.shapes();
        rig.frame();
        let (size, _, drawn, shaped) = rig.paint_shape(0);
        assert!(
            drawn < glyphs && size.width <= 60.0 * scale,
            "cut at {scale}"
        );
        assert_eq!((shaped, rig.shapes() - before), (0, 1));
    }
}

/// Text measured at new pixels repaints at an unchanged size (its lines
/// may break otherwise); measured again at the same width, or at a width
/// on the same pixels (a commit hit), it does not.
#[test]
fn new_pixels_repaint_a_label_whose_size_did_not_change() {
    let mut rig = Rig::new(1.0, 200.0, 0.0, &[("ab", WRAP)]);
    rig.frame();
    let size = rig.rect(0);
    assert_eq!(rig.seen(0).paints, 1);
    rig.set_width(190.0);
    rig.frame();
    assert_eq!(rig.rect(0), size, "the same size");
    let counts = |rig: &Rig| {
        let seen = rig.seen(0);
        (seen.measures, seen.paints)
    };
    assert_eq!(counts(&rig), (2, 2), "painted again");
    assert_eq!(rig.seen(0).width, Some(190));
    // Measured again at the same width: no paint.
    rig.set_text(0, "ab");
    rig.frame();
    assert_eq!(counts(&rig), (3, 2), "the same width: nothing to paint");
    rig.set_width(190.2);
    rig.frame();
    assert_eq!(rig.seen(0).paints, 2, "the same pixels: nothing to paint");
}

/// Measures its child under its own constraints, except under a width it
/// is told to skip (0: none); always the same size.
struct Gate(Arc<AtomicU32>);

impl Body for Gate {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let skip = c.max.width == f32::from_bits(self.0.load(Ordering::Relaxed));
        if let Some(child) = cx.first_child()
            && !skip
        {
            cx.measure(child, c);
        }
        Size::new(100.0, 40.0)
    }
}

/// A root, a gate under it skipping `skip`, and an `"ab"` label under the
/// gate, laid out at `width`; the label's `Seen` and the gate's node.
fn gated(width: f32, skip: &Arc<AtomicU32>) -> (Rig, Arc<Mutex<Seen>>, NodeId) {
    let mut rig = Rig::new(1.0, width, 0.0, &[]);
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let mut lease = rig.phases.lease();
    let root = lease.root();
    let spec = || MountSpec::new(NodeKind::new(1));
    let gate = lease
        .mount(Some(root), At::End, spec(), Gate(Arc::clone(skip)))
        .expect("a mount");
    let body = Label {
        text: Arc::new(Mutex::new("ab".to_owned())),
        style: declared().1[WRAP],
        seen: Arc::clone(&seen),
    };
    lease
        .mount(Some(gate), At::End, label(), body)
        .expect("a mount");
    (rig, seen, gate)
}

/// A label unmeasured and measured again in one frame, at new pixels and
/// its old size, repaints: its first commit of the frame has no commit
/// before it to compare with. One measured and then unmeasured in one
/// frame does not: it ends with nothing to draw.
#[test]
fn a_label_unmeasured_and_measured_again_in_one_frame_repaints() {
    let counts = |seen: &Mutex<Seen>| {
        let seen = lock(seen);
        (seen.measures, seen.paints, seen.width)
    };
    // The list runs deepest first: the dirty gate runs in place under its
    // old width, then the root commits it under the new one.
    let step = |rig: &mut Rig, gate: NodeId, skip: &AtomicU32, skip_at: f32, to: f32| {
        skip.store(skip_at.to_bits(), Ordering::Relaxed);
        rig.phases
            .lease()
            .dirty(gate, LaneBits::from_bits(1 << MEASURE));
        rig.set_width(to);
        rig.frame();
    };
    // Unmeasured at 200 in place, measured again at 190 by the root.
    let skip = Arc::new(AtomicU32::new(0));
    let (mut rig, seen, gate) = gated(200.0, &skip);
    rig.frame();
    assert_eq!(counts(&seen), (1, 1, Some(200)));
    step(&mut rig, gate, &skip, 200.0, 190.0);
    assert_eq!(
        counts(&seen),
        (2, 2, Some(190)),
        "painted at its new pixels"
    );
    // Unmeasured from the start; measured at 190 in place, then skipped
    // at 200 by the root.
    let skip = Arc::new(AtomicU32::new(190.0_f32.to_bits()));
    let (mut rig, seen, gate) = gated(190.0, &skip);
    rig.frame();
    assert_eq!(counts(&seen), (0, 1, None), "unmeasured, painted once");
    step(&mut rig, gate, &skip, 200.0, 200.0);
    assert_eq!(counts(&seen), (1, 1, None), "measured, then not: no paint");
}

/// Empty text, ellipsis text cut to nothing, and a blank shown line with
/// the rest past `max_lines` are one line of the style with its baseline,
/// and empty text shapes nothing: a label that turns empty keeps its row.
/// A newline alone keeps that first baseline, with its last line one line
/// below, as two lines of text have.
#[test]
fn empty_text_keeps_the_rows_baseline() {
    for scale in [1.0, 1.5] {
        let labels = [
            ("Ag", WRAP),
            ("", WRAP),
            ("\n", WRAP),
            ("Ag\nAg", WRAP),
            ("\nAg", LINE),
        ];
        let mut rig = Rig::new(scale, 300.0, 0.0, &labels);
        rig.frame();
        let size = |rig: &Rig, label| rig.seen(label).size.expect("measured");
        let (ag, empty, newline, two) =
            (size(&rig, 0), size(&rig, 1), size(&rig, 2), size(&rig, 3));
        assert_eq!(
            empty.size,
            Size::new(0.0, ag.size.height),
            "one line, no width"
        );
        assert!(ag.first_baseline.is_some());
        assert_eq!(
            empty.first_baseline, ag.first_baseline,
            "the row's baseline"
        );
        assert_eq!(newline.first_baseline, ag.first_baseline);
        let hidden = size(&rig, 4);
        assert_eq!(
            hidden.first_baseline, ag.first_baseline,
            "its shown line is blank"
        );
        assert_eq!(
            hidden.last_baseline, hidden.first_baseline,
            "one shown line"
        );
        let gap = |size: TextSize| size.last_baseline.unwrap() - size.first_baseline.unwrap();
        assert!(gap(two) > 0.0);
        assert_eq!(gap(newline), gap(two), "its last line one line down");
        // The label turns empty: its baseline stays.
        rig.set_text(0, "");
        rig.frame();
        assert_eq!(size(&rig, 0), empty);
        // A window with only an empty label shapes nothing once the style's
        // line is known.
        let mut rig = Rig::new(scale, 300.0, 0.0, &[("", WRAP)]);
        let style = rig.labels[0].style;
        rig.engine().line_box(style, scale).expect("a known style");
        let shapes = rig.shapes();
        rig.frame();
        assert_eq!(rig.shapes(), shapes, "empty text shapes nothing");
        // Ellipsis text cut to nothing keeps the style's row.
        let mut rig = Rig::new(scale, 0.0, 0.0, &[(LONG, CUT), ("Ag", LINE)]);
        rig.frame();
        assert_eq!(rig.paint_shape(0).2, 0, "cut to nothing: no glyph");
        assert_eq!(size(&rig, 0).first_baseline, size(&rig, 1).first_baseline);
    }
}

/// A label's baseline is the whole-pixel row its glyphs are drawn on, in
/// units, for two sizes and four scales, and its last baseline is its last
/// shown line's row.
#[test]
fn baselines_are_the_rows_glyphs_are_drawn_on() {
    for scale in [1.0, 1.5, 1.75, 2.0] {
        let labels = [("Ag", WRAP), ("Ag", BIG), (LONG, WRAP)];
        let mut rig = Rig::new(scale, 60.0, 0.0, &labels);
        rig.frame();
        for label in 0..3 {
            let size = rig.seen(label).size.expect("measured");
            let (first, last) = rig.drawn_rows(label);
            for (baseline, row) in [(size.first_baseline, first), (size.last_baseline, last)] {
                let row = row.map(|row| row as f32 / scale);
                assert_eq!(baseline, row, "the drawn row at {scale}");
            }
        }
        let wrapped = rig.seen(2).size.expect("measured");
        assert!(wrapped.last_baseline > wrapped.first_baseline, "it wraps");
    }
}

/// A dry query of a text leaf sizes it as a commit at the asked width
/// does and writes nothing: after it, the leaf's commit is a hit, it is
/// not painted again, and paint still shapes at the committed width, a
/// hit.
#[test]
fn a_dry_query_sizes_text_as_a_commit_does() {
    for scale in [1.0, 1.5] {
        let mut rig = Rig::new(scale, 200.0, 0.0, &[(LONG, WRAP)]);
        rig.frame();
        let committed = rig.rect(0);
        rig.ask.store(80.0_f32.to_bits(), Ordering::Relaxed);
        rig.set_width(200.0);
        rig.frame();
        let dry = lock(&rig.asked).expect("asked");
        let mut at_80 = Rig::new(scale, 80.0, 0.0, &[(LONG, WRAP)]);
        at_80.frame();
        let rect = at_80.rect(0);
        assert_eq!(dry, Size::new(rect[2], rect[3]), "the commit's size at 80");
        let counts = {
            let seen = rig.seen(0);
            (seen.measures, seen.paints)
        };
        assert_eq!(counts, (2, 1), "the query ran; the commit hit; no paint");
        assert_eq!(rig.rect(0), committed, "the rect is the commit's");
        assert_eq!(rig.seen(0).width, text_px(200.0, scale));
        assert_eq!(rig.paint_shape(0).3, 0, "paint's shape is the commit's");
    }
}

/// A label its parent does not measure paints unmeasured, with no text
/// width.
#[test]
fn an_unmeasured_label_has_no_text_width() {
    struct Hide;
    impl Body for Hide {
        fn measure(&self, _: &Rd<'_, lane::Measure>, _: &mut MeasureCx<'_>) -> Size {
            Size::ZERO
        }
    }
    let mut rig = Rig::new(1.0, 300.0, 0.0, &[]);
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let mut lease = rig.phases.lease();
    let root = lease.root();
    let spec = || MountSpec::new(NodeKind::new(1));
    let hide = lease
        .mount(Some(root), At::End, spec(), Hide)
        .expect("a mount");
    let body = Label {
        text: Arc::new(Mutex::new("text".to_owned())),
        style: declared().1[WRAP],
        seen: Arc::clone(&seen),
    };
    lease
        .mount(Some(hide), At::End, label(), body)
        .expect("a mount");
    rig.frame();
    let seen = lock(&seen);
    assert_eq!((seen.measures, seen.measured, seen.width), (0, false, None));
    assert!(seen.paints > 0, "painted");
}

/// `text_args` measures what it formats, as `text` does, through the
/// window's bytes (its arguments are read at run time).
#[test]
fn formatted_text_measures_as_its_string() {
    struct Args(StyleId, [u32; 2], Arc<Mutex<Option<TextSize>>>);
    impl Body for Args {
        fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let [whole, tenth] = self.1;
            let size = cx.text_args(format_args!("{whole}.{tenth}%"), self.0);
            *lock(&self.2) = Some(size);
            size.size
        }
    }
    let mut rig = Rig::new(1.5, 300.0, 0.0, &[("12.5%", WRAP)]);
    let got = Arc::default();
    let style = rig.labels[0].style;
    let mut lease = rig.phases.lease();
    let root = lease.root();
    let body = Args(style, std::hint::black_box([12, 5]), Arc::clone(&got));
    lease
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), body)
        .expect("a mount");
    rig.frame();
    assert_eq!(*lock(&got), rig.seen(0).size);
}

/// A text change that keeps a tight label's size runs its Measure only.
#[test]
fn a_text_change_at_the_same_size_stops_at_the_label() {
    let mut rig = Rig::new(1.0, 200.0, 200.0, &[("abc", LINE)]);
    rig.frame();
    let runs = rig.runs.load(Ordering::Relaxed);
    rig.set_text(0, "abd");
    rig.frame();
    assert_eq!(rig.seen(0).measures, 2);
    assert_eq!(
        rig.runs.load(Ordering::Relaxed),
        runs,
        "its parent did not run"
    );
}

/// The shown lines' glyph counts and the size of `LONG`'s shape in `style`
/// at `px` device pixels, scale 1.
fn lines(rig: &mut Rig, style: StyleId, px: u32) -> (Size, Vec<usize>) {
    let shape = rig
        .engine()
        .shape(LONG, style, Some(px), 1.0)
        .expect("a known style");
    let runs = shape.displayed_runs();
    let size = Size::new(shape.size().width, shape.size().height);
    (size, runs.iter().map(|run| run.located().len()).collect())
}

/// A negatively tracked two-line label whose new width re-breaks its lines
/// at an unchanged size re-runs its Paint, which draws the new lines (note
/// §4). cosmic breaks lines by the untracked advances and the size is the
/// tracked one, so a wider limit can take a word onto the first line while
/// every line stays inside the old limit; a min width of the old limit
/// keeps the label's size.
#[test]
fn a_re_break_at_an_unchanged_size_repaints_the_new_lines() {
    let mut search = Rig::new(1.0, 300.0, 0.0, &[]);
    let style = declared().1[TRACK2];
    let mut pair = None;
    'search: for narrow in 60..200 {
        let (at_narrow, before) = lines(&mut search, style, narrow);
        for wide in narrow + 1..narrow + 60 {
            let (at_wide, after) = lines(&mut search, style, wide);
            let fits = at_narrow.width.max(at_wide.width) <= narrow as f32;
            if fits && at_narrow.height == at_wide.height && before != after {
                pair = Some((narrow, wide, before, after));
                break 'search;
            }
        }
    }
    let (narrow, wide, before, after) = pair.expect("a re-break at an unchanged size");
    let mut rig = Rig::new(1.0, narrow as f32, narrow as f32, &[(LONG, TRACK2)]);
    rig.frame();
    let size = rig.rect(0);
    rig.set_width(wide as f32);
    rig.frame();
    assert_eq!(rig.rect(0), size, "{narrow} to {wide}: the same size");
    let counts = {
        let seen = rig.seen(0);
        (seen.measures, seen.paints, seen.width)
    };
    assert_eq!((counts.0, counts.1), (2, 2), "painted again at {wide}");
    // What Paint draws: the shape at the width it was given, which is
    // Measure's (a hit), with the new lines.
    let shapes = rig.shapes();
    let paint = counts.2.expect("a measured label");
    let (_, drawn) = lines(&mut rig, style, paint);
    assert_eq!(rig.shapes(), shapes, "paint's shape is Measure's");
    assert_eq!(drawn, after, "the new lines are drawn");
    assert_ne!(drawn, before);
}

/// Measures its one child, counting its runs: tight to `tight`, or under
/// its own constraints loosened; as big as the child.
struct Wrap {
    tight: Option<Size>,
    runs: Arc<AtomicU32>,
}

impl Body for Wrap {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let inner = self
            .tight
            .map_or_else(|| cx.constraints().loosen(), Constraints::tight);
        cx.first_child()
            .map_or(Size::ZERO, |child| cx.measure(child, inner))
    }
}

/// A label's new size climbs through a loose parent to the first ancestor
/// under tight constraints, which runs and stops the climb (note §4).
#[test]
fn a_width_change_climbs_to_the_first_tight_ancestor() {
    let mut rig = Rig::new(1.0, 300.0, 0.0, &[]);
    let runs: [Arc<AtomicU32>; 3] = Default::default();
    let (text, seen) = (Arc::new(Mutex::new("ab".to_owned())), Arc::default());
    let mut lease = rig.phases.lease();
    let spec = MountSpec::new(NodeKind::new(1));
    // The root's column, then: tight to 150 by 60 below `outer`, loose
    // below `middle` and `inner`.
    let mut parent = lease.root();
    for (runs, tight) in runs.iter().zip([Some(Size::new(150.0, 60.0)), None, None]) {
        let runs = Arc::clone(runs);
        parent = lease
            .mount(Some(parent), At::End, spec, Wrap { tight, runs })
            .expect("a mount");
    }
    let body = Label {
        text: Arc::clone(&text),
        style: declared().1[LINE],
        seen: Arc::clone(&seen),
    };
    let label = lease
        .mount(Some(parent), At::End, label(), body)
        .expect("a mount");
    rig.frame();
    let counts = |rig: &Rig| {
        let [outer, middle, inner] = runs.each_ref().map(|runs| runs.load(Ordering::Relaxed));
        let column = rig.runs.load(Ordering::Relaxed);
        (column, outer, middle, inner, lock(&seen).measures)
    };
    assert_eq!(counts(&rig), (1, 1, 1, 1, 1));
    let width = rig.phases.rect(label).expect("mounted")[2];
    "ab, and more".clone_into(&mut lock(&text));
    rig.phases
        .lease()
        .dirty(label, LaneBits::from_bits(1 << MEASURE));
    rig.frame();
    assert!(rig.phases.rect(label).expect("mounted")[2] > width, "wider");
    assert_eq!(
        counts(&rig),
        (1, 1, 2, 2, 2),
        "the label, its loose parent and the tight one ran; the climb stopped"
    );
}

kui_core::state! {
    /// A price, and the tens it shows.
    struct Price {
        value: Local<u64>,
        shown: Memo<u64>,
    }
}

/// [`Price::shown`]: the price's tens.
fn shown(rd: &Rd<'_, lane::Memo>, price: StateId<Price>) -> u64 {
    *rd.local(&rd.state(price).value) / 10
}

/// A label of a price's shown tens, read in Measure and Paint.
struct PriceTag {
    price: StateId<Price>,
    style: StyleId,
    seen: Arc<Mutex<Seen>>,
}

impl Body for PriceTag {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let shown = *rd.memo(&rd.state(self.price).shown);
        let size = cx.text_args(format_args!("{shown}0 or so"), self.style);
        lock(&self.seen).measures += 1;
        size.size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _: &mut PaintCx<'_>) {
        let _ = rd.memo(&rd.state(self.price).shown);
        lock(&self.seen).paints += 1;
    }
}

/// A price change its label does not show backdates the label's memo:
/// neither its Measure nor its Paint runs, and nothing is shaped. One it
/// shows runs both (note §4).
#[test]
fn a_backdated_memo_runs_neither_measure_nor_paint() {
    let mut rig = Rig::new(1.0, 300.0, 0.0, &[]);
    let seen: Arc<Mutex<Seen>> = Arc::default();
    let mut lease = rig.phases.lease();
    let price = lease.insert_state(|cx| Price {
        value: cx.local(41),
        shown: cx.memo(shown),
    });
    let root = lease.root();
    let body = PriceTag {
        price,
        style: declared().1[LINE],
        seen: Arc::clone(&seen),
    };
    lease
        .mount(Some(root), At::End, label(), body)
        .expect("a mount");
    rig.frame();
    let counts = || {
        let seen = lock(&seen);
        (seen.measures, seen.paints)
    };
    assert_eq!(counts(), (1, 1));
    let set = |rig: &mut Rig, value: u64| {
        rig.phases
            .lease()
            .update(price, |state, marks| state.value.set(marks, value));
        rig.frame();
    };
    let shapes = rig.shapes();
    set(&mut rig, 45);
    assert_eq!(counts(), (1, 1), "41 to 45 shows 40 still: backdated");
    assert_eq!(rig.shapes(), shapes, "nothing shaped");
    set(&mut rig, 52);
    assert_eq!(counts(), (2, 2), "52 shows 50");
    assert_eq!(rig.shapes(), shapes + 1, "the new string shaped once");
}

/// A full relayout (an engine rebuilt over a new font library), and a scale
/// change, measure every label once more and paint it.
#[test]
fn a_full_relayout_measures_every_label_once() {
    let mut rig = Rig::new(1.0, 300.0, 0.0, &[("one", WRAP), ("two", BIG), ("", LINE)]);
    rig.frame();
    rig.phases.relayout_all();
    rig.frame();
    let counts = |rig: &Rig, label: usize| {
        let seen = rig.seen(label);
        (seen.measures, seen.paints)
    };
    for label in 0..3 {
        assert_eq!(counts(&rig, label), (2, 2));
    }
    rig.phases.set_viewport(1600, 1200, 2.0);
    rig.frame();
    for label in 0..3 {
        assert_eq!(counts(&rig, label), (3, 3));
    }
}

/// A style the window's engine does not know measures nothing, for text
/// and for empty text, and each is counted. A debug build stops at the
/// first, so the counts are checked in release builds only.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "does not know"))]
fn an_unknown_style_measures_nothing() {
    let mut other = TextEngine::new(&library());
    let unknown = (0..64)
        .map(|size| other.style(&TextStyle::default().font_size(8.0 + size as f32)))
        .last()
        .expect("styles");
    let mut rig = Rig::new(1.0, 300.0, 0.0, &[("text", WRAP)]);
    let seen: [Arc<Mutex<Seen>>; 2] = Default::default();
    let mut lease = rig.phases.lease();
    let root = lease.root();
    for (text, seen) in ["text", ""].into_iter().zip(&seen) {
        let body = Label {
            text: Arc::new(Mutex::new(text.to_owned())),
            style: unknown,
            seen: Arc::clone(seen),
        };
        lease
            .mount(Some(root), At::End, label(), body)
            .expect("a mount");
    }
    let unknowns = rig.engine().unknown_styles();
    rig.frame();
    for seen in &seen {
        assert_eq!(lock(seen).size, Some(TextSize::NONE));
    }
    assert_eq!(rig.engine().unknown_styles(), unknowns + 2);
}

/// A window with no text engine measures nothing for text and counts it.
/// A debug build stops at it, so the count is checked in release builds
/// only.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "no text engine"))]
fn a_window_without_text_measures_nothing() {
    let (_, ids) = declared();
    let seen = Arc::default();
    let root = Column {
        width: Arc::new(AtomicU32::new(300.0_f32.to_bits())),
        min: 0.0,
        ask: Arc::default(),
        asked: Arc::default(),
        runs: Arc::default(),
    };
    let mut phases = Phases::new(Config::default(), || {}, root);
    phases.set_viewport(800, 600, 1.0);
    let mut lease = phases.lease();
    let parent = lease.root();
    let body = Label {
        text: Arc::new(Mutex::new("text".to_owned())),
        style: ids[WRAP],
        seen: Arc::clone(&seen),
    };
    lease
        .mount(Some(parent), At::End, label(), body)
        .expect("a mount");
    phases.frame(false, &mut FrameDelta::new());
    assert_eq!(lock(&seen).size, Some(TextSize::NONE));
    assert_eq!(phases.textless_measures(), 1);
}
