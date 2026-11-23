//! Measure's text verbs (F-211a): a label's size and baselines from the
//! window's engine at the device scale, shaped once and drawn from the
//! same shape, at whole-pixel widths, and laid out again when its pixels
//! or the engine change.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use kui_core::layout::{Constraints, Size, snap, text_px};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind};
use kui_core::phase::{
    Body, Config, MEASURE, MeasureCx, PaintCx, Phases, Rd, TextConfig, TextSize, lane,
};
use kui_core::slots::At;
use kui_records::FrameDelta;
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextEngine, TextOverflow, TextStyle};

fn library() -> Arc<FontLibrary> {
    static LIBRARY: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIBRARY.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The declared styles, by index.
const WRAP: usize = 0;
const LINE: usize = 1;
const CUT: usize = 2;
const BIG: usize = 3;
const TRACK: usize = 4;
const TWO: usize = 5;

fn declared() -> (DeclaredStyles, Vec<StyleId>) {
    let base = TextStyle::default().font_size(14.0);
    let mut declared = DeclaredStyles::new();
    let ids = [
        base,
        base.single_line(),
        base.single_line().overflow(TextOverflow::Ellipsis),
        TextStyle::default().font_size(21.0),
        base.letter_spacing(-0.6),
        base.max_lines(2),
    ]
    .iter()
    .map(|style| declared.declare(style))
    .collect();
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

/// The root: its children in a column, each under a width it is told.
struct Column {
    width: Arc<AtomicU32>,
    tight: bool,
    runs: Arc<AtomicU32>,
}

impl Body for Column {
    fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.runs.fetch_add(1, Ordering::Relaxed);
        let width = f32::from_bits(self.width.load(Ordering::Relaxed));
        let max = Size::new(width, f32::INFINITY);
        let min = Size::new(if self.tight { width } else { 0.0 }, 0.0);
        let mut child = cx.first_child();
        while let Some(at) = child {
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
    runs: Arc<AtomicU32>,
    scale: f32,
}

impl Rig {
    fn new(scale: f32, width: f32, tight: bool, labels: &[(&str, usize)]) -> Self {
        let (styles, ids) = declared();
        let config = Config::default().with_text(TextConfig::new(library(), styles));
        let (width, runs) = (Arc::new(AtomicU32::new(width.to_bits())), Arc::default());
        let root = Column {
            width: Arc::clone(&width),
            tight,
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
                let spec = MountSpec::new(NodeKind::new(1));
                let node = lease
                    .mount(Some(parent), At::End, spec, body)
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
        self.engine().counters().shape_invocations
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

    fn rect(&self, label: usize) -> [f32; 4] {
        self.phases.rect(self.labels[label].node).expect("mounted")
    }
}

const SCALES: [f32; 4] = [1.0, 1.5, 1.75, 2.0];
const LONG: &str = "Fast prices drawn in a few short lines";

/// Measure then Paint of a new string shapes once, for every kind of
/// style, at fractional scales, with a min width wider than the text, and
/// with lines hidden or right to left: paint asks at Measure's pixels.
#[test]
fn measure_then_paint_shapes_a_new_string_once() {
    let cases: [(&str, usize, f32, bool); 7] = [
        (LONG, WRAP, 60.0, false),
        (LONG, LINE, 60.0, false),
        (LONG, CUT, 60.0, false),
        ("short", WRAP, 300.0, true),
        (LONG, TRACK, 60.0, false),
        (LONG, TWO, 50.0, false),
        ("שלום עולם", WRAP, 40.0, false),
    ];
    for scale in SCALES {
        for (text, style, width, tight) in cases {
            let mut rig = Rig::new(scale, width, tight, &[(text, style)]);
            let before = rig.shapes();
            rig.frame();
            let (size, _, _, shaped) = rig.paint_shape(0);
            let case = format!("{text:?} in style {style} at {width} ({scale})");
            assert_eq!(shaped, 0, "{case}: paint's shape is Measure's");
            assert_eq!(rig.shapes() - before, 1, "{case}: one shape");
            let measured = rig.seen(0).size.expect("measured").size;
            assert_eq!(
                measured,
                Size::new(size.width / scale, size.height / scale),
                "{case}: the shape's size, whole pixels"
            );
            let rect = rig.rect(0);
            let tight_width = if tight { width } else { 0.0 };
            assert_eq!(
                rect[2],
                snap(measured.width.max(tight_width).min(width), scale)
            );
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
    let mut rig = Rig::new(scale, 400.0, false, &[("", CUT)]);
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
        let mut rig = Rig::new(scale, 60.0, false, &[(LONG, CUT)]);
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
/// may break otherwise); a width that rounds to the same pixels does not.
#[test]
fn new_pixels_repaint_a_label_whose_size_did_not_change() {
    let mut rig = Rig::new(1.0, 200.0, false, &[("ab", WRAP)]);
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
    rig.set_width(190.2);
    rig.frame();
    assert_eq!(rig.seen(0).paints, 2, "the same pixels: nothing to paint");
}

/// Empty text, and a newline alone, are one line of the style with its
/// baseline: a label that turns empty keeps its row.
#[test]
fn empty_text_keeps_the_rows_baseline() {
    for scale in [1.0, 1.5] {
        let mut rig = Rig::new(
            scale,
            300.0,
            false,
            &[("Ag", WRAP), ("", WRAP), ("\n", WRAP)],
        );
        rig.frame();
        let ag = rig.seen(0).size.expect("measured");
        let empty = rig.seen(1).size.expect("measured");
        let newline = rig.seen(2).size.expect("measured");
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
        // The label turns empty: its baseline stays, and nothing is shaped.
        let shapes = rig.shapes();
        rig.set_text(0, "");
        rig.frame();
        assert_eq!(rig.seen(0).size.expect("measured"), empty);
        assert_eq!(rig.shapes(), shapes, "empty text shapes nothing");
    }
}

/// A label's baseline is the row its glyphs are drawn on, a whole pixel:
/// labels of two sizes aligned on it share one drawn row.
#[test]
fn baselines_are_the_rows_glyphs_are_drawn_on() {
    for scale in [1.0, 1.5, 1.75, 2.0] {
        let mut rig = Rig::new(scale, 300.0, false, &[("Ag", WRAP), ("Ag", BIG)]);
        rig.frame();
        for label in 0..2 {
            let baseline = rig
                .seen(label)
                .size
                .expect("measured")
                .first_baseline
                .unwrap();
            let pixels = baseline * scale;
            let (_, row, _, _) = rig.paint_shape(label);
            assert_eq!(pixels, pixels.round(), "on the grid at {scale}");
            assert_eq!(Some(pixels as i32), row, "the drawn row at {scale}");
        }
    }
}

/// `text_args` measures what it formats, as `text` does.
#[test]
fn formatted_text_measures_as_its_string() {
    struct Args(StyleId, Arc<Mutex<Option<TextSize>>>);
    impl Body for Args {
        fn measure(&self, _: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let size = cx.text_args(format_args!("{}.{}%", 12, 5), self.0);
            *lock(&self.1) = Some(size);
            size.size
        }
    }
    let mut rig = Rig::new(1.5, 300.0, false, &[("12.5%", WRAP)]);
    let got = Arc::default();
    let style = rig.labels[0].style;
    let mut lease = rig.phases.lease();
    let root = lease.root();
    lease
        .mount(
            Some(root),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            Args(style, Arc::clone(&got)),
        )
        .expect("a mount");
    rig.frame();
    assert_eq!(*lock(&got), rig.seen(0).size);
}

/// A text change that keeps a tight label's size runs its Measure only.
#[test]
fn a_text_change_at_the_same_size_stops_at_the_label() {
    let mut rig = Rig::new(1.0, 200.0, true, &[("abc", LINE)]);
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

/// A full relayout (an engine rebuilt after a font load), and a scale
/// change, measure every label once more and paint it.
#[test]
fn a_full_relayout_measures_every_label_once() {
    let mut rig = Rig::new(
        1.0,
        300.0,
        false,
        &[("one", WRAP), ("two", BIG), ("", LINE)],
    );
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

/// A style the window's engine does not know measures nothing and is
/// counted; a debug build stops at it.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "does not know"))]
fn an_unknown_style_measures_nothing() {
    let mut other = TextEngine::new(&library());
    let unknown = (0..64)
        .map(|size| other.style(&TextStyle::default().font_size(8.0 + size as f32)))
        .last()
        .expect("styles");
    let mut rig = Rig::new(1.0, 300.0, false, &[("text", WRAP)]);
    let seen = Arc::default();
    let mut lease = rig.phases.lease();
    let root = lease.root();
    let body = Label {
        text: Arc::new(Mutex::new("text".to_owned())),
        style: unknown,
        seen: Arc::clone(&seen),
    };
    lease
        .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), body)
        .expect("a mount");
    let unknowns = rig.engine().unknown_styles();
    rig.frame();
    assert_eq!(lock(&seen).size, Some(TextSize::NONE));
    assert_eq!(rig.engine().unknown_styles(), unknowns + 1);
}

/// A window with no text engine measures nothing for text and counts it;
/// a debug build stops at it.
#[test]
#[cfg_attr(debug_assertions, should_panic(expected = "no text engine"))]
fn a_window_without_text_measures_nothing() {
    let (_, ids) = declared();
    let seen = Arc::default();
    let root = Column {
        width: Arc::new(AtomicU32::new(300.0_f32.to_bits())),
        tight: false,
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
        .mount(
            Some(parent),
            At::End,
            MountSpec::new(NodeKind::new(1)),
            body,
        )
        .expect("a mount");
    phases.frame(false, &mut FrameDelta::new());
    assert_eq!(lock(&seen).size, Some(TextSize::NONE));
    assert_eq!(phases.textless_measures(), 1);
}
