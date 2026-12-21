//! The figure verbs (`MeasureCx::figure_size`, `PaintCx::figure`): a
//! kui-locale `Figure` measured and drawn in three parts, its body from its
//! numeric style's table and its affixes apart from the window's cache;
//! shaped, with the same geometry, until its table and its marks land.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::sync::{Arc, Barrier};

use kui_core::layout::{Align2, Size};
use kui_core::node::{LaneBits, MountSpec, NodeId, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, Config, FigureSize, MEASURE, MeasureCx, PAINT, PaintCx, Phases, Rd, TextConfig, lane,
};
use kui_core::slots::At;
use kui_counters::alloc::{Counting, Snapshot};
use kui_locale::testing::fixture;
use kui_locale::{
    CivilDate, CivilDateTime, Currency, DateForm, Figure, Fixed, Fmt, Locale, date_figure,
};
use kui_records::{DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, LineRec, Paint, Run, SlotRef};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, MarkStatus, NUMERIC_MARKS, StyleId, TextEngine,
    TextStyle,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations `f` makes on this thread.
fn allocations(f: impl FnOnce()) -> u64 {
    let before = Snapshot::now();
    f();
    Snapshot::now().since(before).allocs()
}

/// A fresh library: each holds its own proofs, so a window on it starts
/// with its tables pending.
fn plex() -> Arc<FontLibrary> {
    Arc::new(kui_text::testing::plex_sans())
}

fn locale(id: &str) -> Locale {
    Locale::from_raw(&fixture(id).raw).0
}

/// A figure of `raw` hundredths in `id`'s money, in `code`.
fn money(id: &str, code: &[u8; 3], raw: i64) -> Figure {
    Fmt::money(Fixed::new(raw, 2), Currency::code(*code)).figure(&locale(id))
}

/// `id`'s number of `raw` tenths.
fn number(id: &str, raw: i64) -> Figure {
    Fmt::number(Fixed::new(raw, 1)).figure(&locale(id))
}

/// `id`'s figure of a date or a time, `seconds` past 2026-12-17 00:00.
fn when(id: &str, form: DateForm, seconds: u32) -> Figure {
    let day = CivilDate::new(2026, 12, 17).unwrap();
    let at = CivilDateTime::new(
        day,
        (seconds / 3600 % 24) as u8,
        (seconds / 60 % 60) as u8,
        (seconds % 60) as u8,
        0,
    )
    .unwrap();
    date_figure(at, form, &locale(id)).unwrap()
}

/// A node that measures and draws its figures one under another.
struct Figures {
    figures: Vec<Figure>,
    style: StyleId,
    sizes: Vec<Cell<FigureSize>>,
}

impl Body for Figures {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let (mut width, mut height) = (0.0_f32, 0.0_f32);
        for (figure, size) in self.figures.iter().zip(&self.sizes) {
            let measured = cx.figure_size(figure, self.style);
            size.set(measured);
            width = width.max(measured.width);
            height += measured.height;
        }
        Size::new(width, height)
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let mut y = 0.0;
        for (figure, size) in self.figures.iter().zip(&self.sizes) {
            cx.figure(
                [0.0, y],
                figure,
                self.style,
                Align2::LEFT_TOP,
                Paint::slot(1),
            );
            y += size.get().height;
        }
    }
}

/// Glyph slots as the deltas assign them.
struct SlotMap(BTreeMap<u32, (u8, GlyphKeyBits)>);

impl SlotMap {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) || delta.flags.contains(DeltaFlags::SLOTS_RESET) {
            self.0.clear();
        }
        for assign in delta.slot_assignments() {
            (self.0).insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> GlyphKey {
        let &(generation, bits) = self.0.get(&slot.index()).expect("an assigned slot");
        assert_eq!(generation, slot.generation());
        GlyphKey::from_bits(bits.words()).expect("a valid key")
    }
}

/// One window with one node of figures.
struct Window {
    library: Arc<FontLibrary>,
    phases: Phases,
    style: StyleId,
    node: NodeId,
    delta: FrameDelta,
}

/// A run a node drew: its glyphs (key and origin) and its class.
type DrawnRun = (Vec<(GlyphKey, [f32; 2])>, u8);

/// What a node drew: each run's glyphs (key and origin) and class, and its
/// lines; with its rect and its figures' sizes.
#[derive(Debug, PartialEq)]
struct Drawn {
    rect: [f32; 4],
    sizes: Vec<FigureSize>,
    runs: Vec<DrawnRun>,
    lines: Vec<LineRec>,
}

/// Mount a node of `figures` in `style` under `phases`' root.
fn mount(phases: &mut Phases, style: StyleId, figures: Vec<Figure>) -> NodeId {
    let root = phases.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.glyph_run(256),
        ..MountSpec::new(NodeKind::new(1)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    };
    let sizes = figures
        .iter()
        .map(|_| Cell::new(FigureSize::NONE))
        .collect();
    let body = Figures {
        figures,
        style,
        sizes,
    };
    (phases.lease().mount(Some(root), At::End, spec, body)).unwrap()
}

/// A node that measures and draws one text as `cx.text` does: a figure
/// written out, to set beside the figure itself.
struct Plain {
    text: String,
    style: StyleId,
}

impl Body for Plain {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.text(&self.text, self.style).size
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let style = self.style;
        cx.text_str(
            [0.0, 0.0],
            &self.text,
            style,
            Align2::LEFT_TOP,
            Paint::slot(1),
        );
    }
}

/// Mount a node of `text` in `style` under `phases`' root.
fn mount_plain(phases: &mut Phases, style: StyleId, text: &str) -> NodeId {
    let root = phases.root();
    let spec = MountSpec {
        reserve: RecordReserve::NONE.glyph_run(256),
        ..MountSpec::new(NodeKind::new(2)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    };
    let body = Plain {
        text: text.to_owned(),
        style,
    };
    (phases.lease().mount(Some(root), At::End, spec, body)).unwrap()
}

impl Window {
    fn new(
        library: &Arc<FontLibrary>,
        style: &TextStyle,
        scale: f32,
        figures: Vec<Figure>,
    ) -> Self {
        let mut styles = DeclaredStyles::new();
        let id = styles.declare(style);
        let mut phases = Phases::new(
            Config {
                nodes: 8,
                ..Config::default()
            }
            .with_text(TextConfig::new(Arc::clone(library), styles)),
            || {},
            (),
        );
        phases.set_viewport(800, 600, scale);
        let node = mount(&mut phases, id, figures);
        Self {
            library: Arc::clone(library),
            phases,
            style: id,
            node,
            delta: FrameDelta::new(),
        }
    }

    fn frame(&mut self) {
        self.delta.reset();
        self.phases.frame(false, &mut self.delta);
    }

    /// Show `figure` as the node's `at`th.
    fn show(&mut self, at: usize, figure: Figure) {
        self.show_in(self.node, at, figure);
    }

    /// Show `figure` as `node`'s `at`th.
    fn show_in(&mut self, node: NodeId, at: usize, figure: Figure) {
        let mut lease = self.phases.lease();
        lease.body_mut::<Figures>(node).unwrap().figures[at] = figure;
        lease.dirty(node, LaneBits::from_bits((1 << MEASURE) | (1 << PAINT)));
    }

    fn engine(&self) -> &TextEngine {
        self.phases.text().unwrap()
    }

    /// Ask for `figures`' marks and wait for the style's table and their
    /// proofs, draining the window's engine.
    fn wait_for_marks(&mut self, figures: &[Figure]) {
        for figure in figures {
            self.phases.prepare_figure(figure, self.style);
        }
        let marks = asked_marks(figures);
        let style = self.style;
        let engine = self.phases.text_mut().unwrap();
        kui_text::testing::wait_for_numeric_worker(
            &self.library,
            || {
                engine.drain_numeric();
                engine.numeric(style)?;
                (marks.iter())
                    .all(|&code| engine.numeric_mark(style, code) != Some(MarkStatus::Pending))
                    .then_some(())
            },
            "the figures' table and marks did not land",
        );
    }

    /// What the node shows, from a replay of the window's records.
    fn drawn(&self) -> Drawn {
        let mut delta = FrameDelta::new();
        self.phases.replay(&mut delta);
        let mut slots = SlotMap(BTreeMap::new());
        slots.apply(&delta);
        let seg = (delta.segments().iter())
            .find(|seg| seg.id.index() == self.node.index())
            .expect("the node drew");
        let mut runs = Vec::new();
        let mut lines = Vec::new();
        for run in delta.runs_of(seg) {
            if let Some(glyphs) = delta.run_records::<GlyphRec>(run) {
                let glyphs = glyphs.iter().map(|g| (slots.resolve(g.slot), g.origin));
                runs.push((glyphs.collect(), run.flags & Run::SLIM));
            } else if let Some(records) = delta.run_records::<LineRec>(run) {
                lines.extend_from_slice(records);
            }
        }
        let body = self.phases.body::<Figures>(self.node).unwrap();
        Drawn {
            rect: self.phases.rect(self.node).unwrap(),
            sizes: body.sizes.iter().map(Cell::get).collect(),
            runs,
            lines,
        }
    }

    /// The lines `node` draws, from a replay, in its own units.
    fn lines_of(&self, node: NodeId) -> Vec<LineRec> {
        let mut delta = FrameDelta::new();
        self.phases.replay(&mut delta);
        let seg = (delta.segments().iter())
            .find(|seg| seg.id.index() == node.index())
            .expect("the node drew");
        (delta.runs_of(seg).iter())
            .filter_map(|run| delta.run_records::<LineRec>(run))
            .flat_map(|records| records.iter().copied())
            .collect()
    }

    /// The bounds of the node's glyph runs, from a replay.
    fn glyph_bounds(&self) -> Vec<[f32; 4]> {
        let mut delta = FrameDelta::new();
        self.phases.replay(&mut delta);
        let seg = (delta.segments().iter())
            .find(|seg| seg.id.index() == self.node.index())
            .expect("the node drew");
        (delta.runs_of(seg).iter())
            .filter(|run| delta.run_records::<GlyphRec>(run).is_some())
            .map(|run| run.bounds)
            .collect()
    }
}

/// Let `library`'s held worker publish (`barrier`,
/// [`kui_text::testing::hold_numeric_proof`]), failing rather than hanging
/// when it never comes to publish. The wait counts active ticks from the
/// proof's start, as the worker's other waits do, so a quiet fence's
/// `SIGSTOP` or a starved worker never fails it by wall clock.
fn release(library: &FontLibrary, barrier: &Arc<Barrier>) {
    let (sent, got) = std::sync::mpsc::channel();
    let barrier = Arc::clone(barrier);
    std::thread::spawn(move || {
        barrier.wait();
        let _ = sent.send(());
    });
    kui_text::testing::wait_for_numeric_worker(
        library,
        || got.try_recv().ok(),
        "the held worker came to no publication",
    );
}

/// Each run's bounds in `drawn` hold the ink of the same run in `shaped`
/// (its shaped glyphs' bounds): a table's run takes its style's ink
/// envelope, which holds every character the table accepts.
fn assert_holds(drawn: &[[f32; 4]], shaped: &[[f32; 4]], what: &str) {
    assert_eq!(drawn.len(), shaped.len(), "{what}: runs");
    for (bounds, ink) in drawn.iter().zip(shaped) {
        assert!(
            bounds[0] <= ink[0]
                && bounds[1] <= ink[1]
                && bounds[2] >= ink[2]
                && bounds[3] >= ink[3],
            "{what}: the bounds {bounds:?} hold the ink {ink:?}"
        );
    }
}

/// The marks a window asks to prove for `figures`: those of their bodies
/// and of each affix that joins one ([`Figure::joins`]), in code order. An
/// affix drawn apart asks for none. The worker proves them in the order the
/// window asks, one publication each ([`marks_landed`]).
fn asked_marks(figures: &[Figure]) -> Vec<u8> {
    let joined = |figure: &Figure, code: u8| {
        let [prefix, suffix] = figure.joins();
        figure.body().contains(&code)
            || [(figure.prefix(), prefix), (figure.suffix(), suffix)]
                .iter()
                .any(|&(text, joins)| {
                    joins && text.chars().any(|c| kui_locale::codes::of(c) == Some(code))
                })
    };
    (NUMERIC_MARKS.iter())
        .map(|&(code, _)| code)
        .filter(|&code| figures.iter().any(|figure| joined(figure, code)))
        .collect()
}

fn figure_style() -> TextStyle {
    TextStyle::default().font_size(13.0).numeric().max_lines(1)
}

/// A case: its name and the figure it shows for a raw value.
type Case = (&'static str, fn(i64) -> Figure);

/// Test 13: once warm, a figure that changes every frame (its sign too)
/// draws with no allocation and no shape, in one run: en_DE money (its
/// currency apart), fr_FR money (NNBSP grouping, a mark proved on first
/// use) and en_US's time with seconds (its day period apart), at 1x and
/// 2x. The measured frames show values the warm-up never did: only their
/// affixes are warm.
#[test]
fn a_changed_figure_costs_nothing() {
    let cases: [Case; 3] = [
        ("en_DE", |raw| money("en_DE", b"EUR", raw)),
        ("fr_FR", |raw| money("fr_FR", b"EUR", raw)),
        ("en_US time", |raw| {
            when("en_US", DateForm::TimeSeconds, raw.unsigned_abs() as u32)
        }),
    ];
    for scale in [1.0, 2.0] {
        for (what, make) in cases {
            let values: Vec<Figure> = (0..48_i64).map(|k| make(k * 7_919 - 150_000)).collect();
            let fresh: Vec<Figure> = (0..48_i64).map(|k| make(k * 7_919 - 149_997)).collect();
            let mut window = Window::new(&plex(), &figure_style(), scale, vec![values[0]]);
            window.wait_for_marks(&[values.as_slice(), &fresh].concat());
            for _ in 0..2 {
                for value in &values {
                    window.show(0, *value);
                    window.frame();
                }
            }
            let shapes = window.engine().shape_invocations();
            let probes = window.engine().table_probes();
            let made = allocations(|| {
                for value in &fresh {
                    window.show(0, *value);
                    window.frame();
                }
            });
            assert_eq!(made, 0, "{what} at {scale}x: allocations");
            assert_eq!(
                window.engine().shape_invocations(),
                shapes,
                "{what} at {scale}x: shapes"
            );
            assert_eq!(
                window.engine().table_probes(),
                probes,
                "{what} at {scale}x: probes"
            );
            let drawn = window.drawn();
            assert_eq!(drawn.runs.len(), 1, "{what} at {scale}x: one run");
            assert_ne!(drawn.runs[0].1, 0, "{what}: the plain pipeline's run");
            assert_eq!(window.phases.recheck_paint(), []);
        }
    }
}

/// Test 14: twelve money figures in one node, each changed every frame,
/// probe the engine's shape cache not once: their affixes come from the
/// window's cache, never through the node's shape slots.
#[test]
fn many_figures_in_one_node() {
    let library = plex();
    let figures: Vec<Figure> = (0..12)
        .map(|k| money("en_DE", b"EUR", 100 + k * 1_234))
        .collect();
    let mut window = Window::new(&library, &figure_style(), 2.0, figures.clone());
    window.wait_for_marks(&figures);
    window.frame();
    window.frame();
    let (shapes, probes) = (
        window.engine().shape_invocations(),
        window.engine().table_probes(),
    );
    for tick in 0..8 {
        for at in 0..12 {
            window.show(
                at,
                money("en_DE", b"EUR", 100 + at as i64 * 1_234 + tick % 2),
            );
        }
        window.frame();
        assert_eq!(
            window.engine().table_probes(),
            probes,
            "tick {tick}: probes"
        );
    }
    assert_eq!(window.engine().shape_invocations(), shapes);
    let glyphs: usize = figures
        .iter()
        .map(|figure| figure.to_string().chars().count())
        .sum();
    assert_eq!(
        window
            .drawn()
            .runs
            .iter()
            .map(|run| run.0.len())
            .sum::<usize>(),
        glyphs
    );
}

/// Test 30: digits that are not Latin take the shaper, never the table's
/// Latin glyphs: ar_EG's figure draws its own digits.
#[test]
fn non_latin_digits_take_the_shaper() {
    let library = plex();
    let arabic = number("ar_EG", 12_345);
    let latin = number("en_US", 12_345);
    let mut window = Window::new(&library, &figure_style(), 2.0, vec![latin]);
    window.wait_for_marks(&[latin]);
    window.frame();
    let latin_keys: Vec<GlyphKey> = window.drawn().runs[0].0.iter().map(|g| g.0).collect();
    let shapes = window.engine().shape_invocations();
    window.show(0, arabic);
    window.frame();
    assert!(
        window.engine().shape_invocations() > shapes,
        "ar_EG's figure is shaped"
    );
    let drawn = window.drawn();
    let keys: Vec<GlyphKey> = drawn
        .runs
        .iter()
        .flat_map(|run| run.0.iter().map(|g| g.0))
        .collect();
    assert!(!keys.is_empty());
    assert!(
        keys.iter().all(|key| !latin_keys.contains(key)),
        "{arabic}: {keys:?}"
    );
    assert_eq!(window.phases.recheck_paint(), []);
}

/// The figure of each fixture the geometry rule is pinned on (B1 ruling
/// (5)): fr_FR's NNBSP grouping and its currency apart, sv_SE's U+2212
/// sign (joined) and NBSP grouping, de_CH's U+2019 grouping, en_US's date
/// (its `/` a mark) and its time with seconds (its day period apart); and
/// a prefix apart: en_US's `-$` and de_CH's `CHF `.
fn pinned() -> [(&'static str, Figure); 7] {
    [
        ("fr_FR", money("fr_FR", b"EUR", 123_456_789)),
        ("sv_SE", number("sv_SE", -1_234_567)),
        ("de_CH", number("de_CH", 12_345_678)),
        ("en_US date", when("en_US", DateForm::Numeric, 3_600)),
        ("en_US time", when("en_US", DateForm::TimeSeconds, 45_296)),
        ("en_US USD", money("en_US", b"USD", -123_456)),
        ("de_CH CHF", money("de_CH", b"CHF", 123_456)),
    ]
}

/// Test 31: a figure the shaper draws (its table, or a mark it holds, not
/// landed) and the same figure drawn from its table are the same figure,
/// at 1x, 1.25x and 2x: its rect and size, baseline and decimal position,
/// and each glyph's key (its x bin too) and position, its lines as well;
/// across its table's landing and then each mark's, which move nothing
/// and wake the node: the landing frame measures and paints it, with no
/// frame asked for. The table's run bounds (its ink envelope) hold the
/// shaped run's ink.
#[test]
fn fallback_geometry_matches() {
    for scale in [1.0, 1.25, 2.0] {
        for (what, figure) in pinned() {
            for style in [figure_style(), figure_style().underline().strikethrough()] {
                let library = plex();
                let barrier = Arc::new(Barrier::new(2));
                kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));
                let mut window = Window::new(&library, &style, scale, vec![figure]);
                window.frame();
                let shaped = window.drawn();
                let shaped_bounds = window.glyph_bounds();
                assert!(
                    window.engine().numeric(window.style).is_none(),
                    "{what}: pending"
                );
                // The table lands; the figure's marks are proved after it,
                // one publication each.
                let marks = asked_marks(&[figure]);
                release(&library, &barrier);
                let woke = land(&mut window, |engine, style| engine.numeric(style).is_some());
                assert!(
                    !woke.contains(&0),
                    "{what} at {scale}x: the table wakes it: {woke:?}"
                );
                assert_eq!(
                    window.drawn(),
                    shaped,
                    "{what} at {scale}x: its table landed"
                );
                for landed in 1..=marks.len() {
                    release(&library, &barrier);
                    let woke = land(&mut window, |engine, style| {
                        marks_landed(engine, style, &marks) == landed
                    });
                    assert!(
                        !woke.contains(&0),
                        "{what} at {scale}x: mark {landed} of {marks:x?} wakes it: {woke:?}"
                    );
                    assert_eq!(
                        window.drawn(),
                        shaped,
                        "{what} at {scale}x: mark {landed} of {marks:x?} landed"
                    );
                }
                kui_text::testing::hold_numeric_proof(&library, None);
                let table = window.engine().numeric(window.style).unwrap();
                assert!(
                    marks
                        .iter()
                        .all(|&code| table.mark(code) == MarkStatus::Accepted),
                    "{what}: Plex proves its marks"
                );
                let invocations = window.engine().shape_invocations();
                window.show(0, figure);
                window.frame();
                assert_eq!(
                    window.engine().shape_invocations(),
                    invocations,
                    "{what} at {scale}x: drawn from the table"
                );
                assert_eq!(window.drawn(), shaped, "{what} at {scale}x, {style:?}");
                assert_holds(
                    &window.glyph_bounds(),
                    &shaped_bounds,
                    &format!("{what} at {scale}x"),
                );
                assert_eq!(window.phases.recheck_paint(), []);
            }
        }
    }
}

/// How many of `marks` the style's table has proved (accepted or refused):
/// a held worker lands them one publication at a time, in the order the
/// window asked, which for several figures is not code order.
fn marks_landed(engine: &TextEngine, style: StyleId, marks: &[u8]) -> usize {
    engine.numeric(style).map_or(0, |table| {
        (marks.iter())
            .filter(|&&code| table.mark(code) != MarkStatus::Pending)
            .count()
    })
}

/// Run frames until `landed` holds of the window's engine after one.
/// Returns that frame's Measure and Paint visits: a landing's own wake
/// measures and paints the node in the frame that drains it.
fn land(window: &mut Window, landed: impl Fn(&TextEngine, StyleId) -> bool) -> [u64; 2] {
    let library = Arc::clone(&window.library);
    kui_text::testing::wait_for_numeric_worker(
        &library,
        || {
            let before = window.phases.visits();
            window.frame();
            let visits = window.phases.visits().since(before);
            (landed(window.engine(), window.style))
                .then(|| [visits.lane(MEASURE), visits.lane(PAINT)])
        },
        "a table did not land",
    )
}

/// Test 32: a figure's decimal position is where its decimal glyph is
/// drawn (within the device pixel its x bin keeps): past a prefix apart
/// (`$`, `CHF `), its joined sign, and for ar_EG's shaped figure, its
/// Arabic decimal mark's cluster.
#[test]
fn decimal_x_reported() {
    let cases = [
        (money("en_US", b"USD", -123_456), '.'),
        (money("de_CH", b"CHF", 123_456), '.'),
        (number("sv_SE", -12_345), ','),
        (number("ar_EG", 12_345), '\u{66b}'),
    ];
    for scale in [1.0, 2.0] {
        for (figure, decimal) in cases {
            let library = plex();
            let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
            window.wait_for_marks(&[figure]);
            window.frame();
            window.show(0, figure);
            window.frame();
            let drawn = window.drawn();
            let size = drawn.sizes[0];
            let text = figure.to_string();
            let at = text.chars().position(|c| c == decimal).unwrap();
            let glyphs: Vec<_> = drawn.runs.iter().flat_map(|run| run.0.iter()).collect();
            assert_eq!(
                glyphs.len(),
                text.chars().count(),
                "{text:?}: a glyph a character"
            );
            // Node-local, as the size is: the node is its segment's root.
            let x = glyphs[at].1[0];
            assert!(
                (size.decimal_x - x).abs() < 1.0 / scale,
                "{text:?} at {scale}x: decimal at {} drawn at {x}",
                size.decimal_x
            );
            assert!(size.decimal_x > 0.0 && size.decimal_x < size.width);
        }
    }
}

/// `id`'s percent of `raw` hundredths of a ratio (`-1_234` is -12.34 %).
fn percent(id: &str, raw: i64) -> Figure {
    Fmt::percent(Fixed::new(raw, 4)).figure(&locale(id))
}

/// ar_EG's facts with Latin digits and marks, as the Maghreb's Arabic
/// locales write numbers: its affixes still hold right-to-left text, and
/// its body is one the table could draw.
fn arabic_latin() -> Locale {
    arabic_latin_grouped(',')
}

/// [`arabic_latin`], grouping its digits by `grouping`.
fn arabic_latin_grouped(grouping: char) -> Locale {
    let mut raw = fixture("ar_EG").raw;
    raw.digits = std::array::from_fn(|n| n.to_string());
    (raw.decimal, raw.grouping) = (".".into(), grouping.into());
    (raw.currency_decimal, raw.currency_grouping) = (".".into(), grouping.into());
    let (locale, _) = Locale::from_raw(&raw);
    assert!(locale.digits().is_latin(), "{:?}", locale.digits());
    locale
}

/// de_DE's facts with N'Ko digits: its affixes hold no right-to-left text,
/// but its digits are right-to-left (Bidi_Class R), so a figure of them
/// is one right-to-left line: its currency, a suffix, sits left of them.
fn nko() -> Locale {
    let mut raw = fixture("de_DE").raw;
    raw.digits = std::array::from_fn(|n| char::from_u32(0x7c0 + n as u32).unwrap().to_string());
    let (locale, _) = Locale::from_raw(&raw);
    assert!(locale.digits().is_rtl(), "{:?}", locale.digits());
    locale
}

/// The figures the bidi algorithm orders: ar_EG's and ar_SA's sign
/// (`ALM -`), percent sign (`٪ ALM`), money (an RLM before the body, the
/// currency after an NBSP: Arabic letters, or Latin ones in an RTL line)
/// and day period (an Arabic letter); ar_EG's with Latin digits; and
/// de_DE's money in N'Ko digits.
fn right_to_left() -> [(&'static str, Figure); 13] {
    let latin = arabic_latin();
    [
        ("ar_EG negative", number("ar_EG", -12_345)),
        ("ar_SA negative", number("ar_SA", -12_345)),
        ("ar_EG percent", percent("ar_EG", 1_234)),
        ("ar_EG negative percent", percent("ar_EG", -1_234)),
        ("ar_EG EGP", money("ar_EG", b"EGP", -123_456)),
        ("ar_EG CHF", money("ar_EG", b"CHF", 123_456)),
        ("ar_SA SAR", money("ar_SA", b"SAR", 123_456)),
        ("ar_EG time", when("ar_EG", DateForm::TimeSeconds, 45_296)),
        (
            "Latin negative",
            Fmt::number(Fixed::new(-12_345, 1)).figure(&latin),
        ),
        (
            "Latin percent",
            Fmt::percent(Fixed::new(-1_200, 4)).figure(&latin),
        ),
        (
            "Latin EGP",
            Fmt::money(Fixed::new(-123_456, 2), Currency::code(*b"EGP")).figure(&latin),
        ),
        (
            "Latin CHF",
            Fmt::money(Fixed::new(123_456, 2), Currency::code(*b"CHF")).figure(&latin),
        ),
        (
            "N'Ko EUR",
            Fmt::money(Fixed::new(-123_456, 2), Currency::code(*b"EUR")).figure(&nko()),
        ),
    ]
}

/// The glyphs `text` shapes to as one run in `style` at `scale`, as a node
/// at the origin draws them: each key and its origin, in points, left to
/// right.
fn shaped_whole(window: &mut Window, text: &str, scale: f32) -> Vec<(GlyphKey, [f32; 2])> {
    let style = window.style;
    let engine = window.phases.text_mut().unwrap();
    let shaped = engine.shape(text, style, None, scale).expect("declared");
    let mut glyphs: Vec<(GlyphKey, [f32; 2])> = (shaped.displayed_runs().iter())
        .flat_map(kui_text::GlyphRun::located)
        .map(|(key, [x, y])| (key, [x as f32 / scale, y as f32 / scale]))
        .collect();
    glyphs.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
    glyphs
}

/// Test 33: a figure the bidi algorithm orders draws as its whole text
/// (UAX #9 orders its parts: ar_EG's minus right of the digits, its
/// percent sign, currency and day period left of them; the currency left
/// of N'Ko digits), not prefix, body and suffix from the left: each
/// glyph's key and position match the whole text shaped as one run, and
/// so does the width; its lines are those `cx.text` draws for the text.
/// At 1x and 2x, in a numeric style, a decorated one, and a style with no
/// table (whose figures the shaper draws in parts).
#[test]
fn a_right_to_left_figure_draws_as_its_whole_text() {
    let mut wrong = Vec::new();
    let plain = TextStyle::default().font_size(13.0).max_lines(1);
    let styles = [
        (figure_style(), true),
        (figure_style().underline().strikethrough(), true),
        (plain.underline(), false),
    ];
    for (scale, (style, numeric)) in [1.0, 2.0]
        .into_iter()
        .flat_map(|s| styles.iter().map(move |t| (s, t)))
    {
        let decorated = style.decoration != kui_text::TextDecoration::NONE;
        for (what, figure) in right_to_left() {
            let library = plex();
            let mut window = Window::new(&library, style, scale, vec![figure]);
            if *numeric {
                window.wait_for_marks(&[figure]);
            }
            window.frame();
            window.show(0, figure);
            window.frame();
            let drawn = window.drawn();
            let mut glyphs: Vec<(GlyphKey, [f32; 2])> = (drawn.runs.iter())
                .flat_map(|run| run.0.iter().copied())
                .collect();
            glyphs.sort_by(|a, b| a.1[0].total_cmp(&b.1[0]));
            let mut out = [0; kui_locale::UTF8_MAX];
            let text = figure.write_utf8(&mut out);
            let whole = shaped_whole(&mut window, text, scale);
            if glyphs != whole {
                wrong.push(format!(
                    "{what} {text:?} at {scale}x: drew {glyphs:?}, its whole text {whole:?}"
                ));
            }
            let id = window.style;
            let engine = window.phases.text_mut().unwrap();
            let width = engine.shape(text, id, None, scale).unwrap().width();
            let drawn_width = drawn.sizes[0].width * scale;
            if (drawn_width - width.ceil()).abs() >= 1.0 {
                wrong.push(format!(
                    "{what} {text:?} at {scale}x: width {drawn_width} px, its whole text {width}"
                ));
            }
            // An underline cut by the ink (and a strike), as `cx.text` draws
            // them for the text.
            let written = mount_plain(&mut window.phases, id, text);
            window.frame();
            let lines = window.lines_of(written);
            // The same lines, to float noise: the text's run measures its
            // left edge back from its right one.
            let same = |a: &LineRec, b: &LineRec| {
                let mut moved = *a;
                moved.ab = b.ab;
                moved == *b && a.ab.iter().zip(b.ab).all(|(x, y)| (x - y).abs() < 1e-3)
            };
            let matched = drawn.lines.len() == lines.len()
                && drawn.lines.iter().zip(&lines).all(|(a, b)| same(a, b));
            if !matched || (decorated && lines.is_empty()) {
                wrong.push(format!(
                    "{what} {text:?} at {scale}x: lines {:?}, the text's {lines:?}",
                    drawn.lines
                ));
            }
            assert_eq!(window.phases.recheck_paint(), [], "{what} at {scale}x");
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Test 34: a right-to-left figure's decimal position is its decimal mark's
/// left edge, or its body's right edge when it has none, though its affixes
/// sit either side: the whole text's caret before the mark (its body's
/// digits run left to right). The glyphs say it alone where they can: with
/// Latin digits, the `.` drawn there, or the minus, or the percent sign
/// right of the digits (after Latin digits a percent sign joins their run,
/// UAX #9 W5, unless an AL before them, ar_EG's sign `ALM -`, makes them
/// AN by W2: then it sits left of them, as after Arabic-Indic digits); and
/// ar_EG's minus right of Arabic-Indic digits. A figure whose body comes
/// first and has no decimal mark, ar_EG's percent and time, ends at it.
#[test]
fn a_right_to_left_figure_reports_its_decimal_x() {
    let latin = arabic_latin();
    let minus = Fmt::number(Fixed::new(-12, 0)).figure(&latin);
    let ratio = Fmt::percent(Fixed::new(12, 2)).figure(&latin);
    let arabic_minus = Fmt::number(Fixed::new(-12, 0)).figure(&locale("ar_EG"));
    let arabic_ratio = Fmt::percent(Fixed::new(12, 2)).figure(&locale("ar_EG"));
    let time = right_to_left()[7].1;
    let mut wrong = Vec::new();
    for scale in [1.0, 2.0] {
        let mut cases: Vec<(&str, Figure)> = right_to_left().to_vec();
        cases.extend([
            ("Latin -12", minus),
            ("Latin 12%", ratio),
            ("ar_EG -12", arabic_minus),
            ("ar_EG 12%", arabic_ratio),
        ]);
        for (what, figure) in cases {
            let library = plex();
            let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
            window.wait_for_marks(&[figure]);
            window.frame();
            let size = window.drawn().sizes[0];
            let mut out = [0; kui_locale::UTF8_MAX];
            let text = figure.write_utf8(&mut out);
            let style = window.style;
            let engine = window.phases.text_mut().unwrap();
            let shaped = engine.shape(text, style, None, scale).unwrap();
            let (mut stops, mut bytes) = (Vec::new(), Vec::new());
            shaped.caret_stops(text, &mut stops, &mut bytes);
            let at = bytes
                .iter()
                .position(|&b| b as usize == figure.decimal_byte());
            let caret = stops[at.expect("a stop at the decimal mark")] / scale;
            if (size.decimal_x - caret).abs() >= 1.0 / scale {
                wrong.push(format!(
                    "{what} {text:?} at {scale}x: decimal at {}, the caret at {caret}",
                    size.decimal_x
                ));
            }
            if !(size.decimal_x > 0.0 && size.decimal_x <= size.width) {
                wrong.push(format!("{what} at {scale}x: {size:?}"));
            }
        }
        // The glyphs alone: the mark's glyph is drawn at the decimal x.
        let glyph = |window: &mut Window, c: &str| {
            let style = window.style;
            let engine = window.phases.text_mut().unwrap();
            let shaped = engine.shape(c, style, None, scale).unwrap();
            let id = shaped.displayed_runs()[0].located().next().unwrap().0;
            id.to_bits()[1]
        };
        for (what, figure, mark) in [
            ("Latin EGP", right_to_left()[10].1, "."),
            ("Latin CHF", right_to_left()[11].1, "."),
            ("Latin negative", right_to_left()[8].1, "."),
            ("Latin -12", minus, "-"),
            ("Latin 12%", ratio, "\u{66a}"),
            ("ar_EG -12", arabic_minus, "-"),
        ] {
            let library = plex();
            let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
            window.wait_for_marks(&[figure]);
            window.frame();
            let drawn = window.drawn();
            let id = glyph(&mut window, mark);
            let xs: Vec<f32> = (drawn.runs.iter().flat_map(|run| run.0.iter()))
                .filter(|glyph| glyph.0.to_bits()[1] == id)
                .map(|glyph| glyph.1[0])
                .collect();
            let decimal_x = drawn.sizes[0].decimal_x;
            // EGP's currency has dots of its own.
            if !xs.iter().any(|x| (x - decimal_x).abs() < 1.0 / scale) {
                wrong.push(format!(
                    "{what} {figure} at {scale}x: decimal at {decimal_x}, {mark:?} drawn at {xs:?}"
                ));
            }
        }
        // A body that comes first ends the line: the figure's right edge.
        for (what, figure) in [("ar_EG 12%", arabic_ratio), ("ar_EG time", time)] {
            let library = plex();
            let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
            window.wait_for_marks(&[figure]);
            window.frame();
            let size = window.drawn().sizes[0];
            if (size.decimal_x - size.width).abs() >= 1.0 / scale {
                wrong.push(format!("{what} {figure} at {scale}x: {size:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Test 35: a right-to-left figure takes no table, Latin digits too: its
/// style's table landing does not wake it and moves nothing, and drawn
/// again after it, the figure is its node's shape, not the table's.
#[test]
fn a_right_to_left_figure_waits_for_no_table() {
    let cases = right_to_left();
    for (what, figure) in [cases[0], cases[8], cases[10]] {
        let library = plex();
        let barrier = Arc::new(Barrier::new(2));
        kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));
        let mut window = Window::new(&library, &figure_style(), 1.0, vec![figure]);
        window.frame();
        let before = window.drawn();
        assert!(window.engine().numeric(window.style).is_none(), "{what}");
        release(&library, &barrier);
        let woke = land(&mut window, |engine, style| engine.numeric(style).is_some());
        kui_text::testing::hold_numeric_proof(&library, None);
        assert_eq!(woke, [0, 0], "{what}: the table's landing wakes it");
        assert_eq!(window.drawn(), before, "{what}: the table landed");
        let shapes = window.engine().shape_invocations();
        window.show(0, figure);
        window.frame();
        assert_eq!(window.drawn(), before, "{what}: drawn again");
        assert_eq!(
            window.engine().shape_invocations(),
            shapes,
            "{what}: its node's shape again"
        );
        assert_eq!(window.phases.recheck_paint(), []);
    }
}

/// A figure's parts share one row: an affix's glyphs, from the face of the
/// style or another, sit on the body's baseline.
#[test]
fn an_affix_sits_on_the_body_s_row() {
    for scale in [1.0, 2.0] {
        for figure in [
            money("en_US", b"USD", 123_456),
            money("fr_FR", b"EUR", -123_456),
        ] {
            let library = plex();
            let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
            window.wait_for_marks(&[figure]);
            window.frame();
            let drawn = window.drawn();
            let ys: Vec<f32> = drawn.runs[0].0.iter().map(|g| g.1[1]).collect();
            assert!(
                ys.windows(2).all(|pair| pair[0] == pair[1]),
                "{figure}: {ys:?}"
            );
            assert_eq!(ys[0], drawn.sizes[0].baseline, "{figure} at {scale}x");
        }
    }
}

/// A window that asks for a figure's marks before laying it out draws its
/// first figure from the table: the marks are proved while it waits.
#[test]
fn a_prepared_figure_draws_from_its_table_at_once() {
    let library = plex();
    let figure = money("fr_FR", b"EUR", 123_456_789);
    let mut window = Window::new(&library, &figure_style(), 2.0, vec![figure]);
    window.wait_for_marks(&[figure]);
    let shapes = window.engine().shape_invocations();
    window.frame();
    // Only the currency, apart, is shaped: once, into the cache.
    assert_eq!(window.engine().shape_invocations(), shapes + 1);
    assert_eq!(window.drawn().runs.len(), 1);
}

/// Preparing a figure the bidi algorithm orders proves none of its marks:
/// it is shaped whole and takes no table, so the worker is left to the
/// figures that do. The worker proves in the order it is asked, so a mark
/// asked for after it that lands first shows its own was never asked for;
/// a left-to-right figure holding the same mark does have it proved.
#[test]
fn preparing_a_right_to_left_figure_proves_no_mark() {
    let quote = kui_locale::codes::of('\'').expect("a mark");
    let chf = |locale: &Locale| {
        Fmt::money(Fixed::new(123_456_789, 2), Currency::code(*b"CHF")).figure(locale)
    };
    let whole = chf(&arabic_latin_grouped('\''));
    assert!(whole.has_rtl_affix() && whole.body().contains(&quote));
    let swiss = chf(&locale("de_CH"));
    assert!(!swiss.has_rtl_affix() && swiss.body().contains(&quote));
    let french = money("fr_FR", b"EUR", 123_456_789);
    assert!(!french.body().contains(&quote), "another mark");

    let library = plex();
    let mut window = Window::new(&library, &figure_style(), 1.0, vec![]);
    window.phases.prepare_figure(&whole, window.style);
    window.wait_for_marks(&[french]);
    let mark = |window: &Window| window.engine().numeric(window.style).unwrap().mark(quote);
    assert_eq!(mark(&window), MarkStatus::Pending, "asked for");
    window.wait_for_marks(&[swiss]);
    assert_ne!(mark(&window), MarkStatus::Pending, "the control");
}

/// A landing frame moves nothing at 1x: figures in a row keep their
/// rects, their siblings' too, as each figure's table and then its mark
/// land. A figure that draws from its table while a later mark lands for
/// another takes the style's ink envelope as it stands after each
/// landing: its run's bounds hold its shaped ink.
#[test]
fn a_landing_moves_no_figure() {
    let figures = vec![
        money("fr_FR", b"EUR", 123_456_789),
        number("sv_SE", -1_234_567),
        number("de_CH", 12_345_678),
    ];
    let library = plex();
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&library, Some(Arc::clone(&barrier)));
    let mut window = Window::new(&library, &figure_style(), 1.0, figures.clone());
    window.frame();
    let before = window.drawn();
    let shaped_bounds = window.glyph_bounds();
    release(&library, &barrier);
    land(&mut window, |engine, style| engine.numeric(style).is_some());
    let landed = window.drawn();
    assert_eq!((landed.rect, &landed.sizes), (before.rect, &before.sizes));
    assert_holds(&window.glyph_bounds(), &shaped_bounds, "the table");
    // The marks (NBSP, NNBSP, U+2019, U+2212), each its own publication.
    let marks = asked_marks(&figures);
    assert_eq!(marks.len(), 4, "{marks:x?}");
    for count in 1..=marks.len() {
        release(&library, &barrier);
        land(&mut window, |engine, style| {
            marks_landed(engine, style, &marks) == count
        });
        let landed = window.drawn();
        assert_eq!(
            (landed.rect, &landed.sizes),
            (before.rect, &before.sizes),
            "mark {count} of {marks:x?}"
        );
        assert_holds(
            &window.glyph_bounds(),
            &shaped_bounds,
            &format!("mark {count} of {marks:x?}"),
        );
    }
    kui_text::testing::hold_numeric_proof(&library, None);
    assert_eq!(window.drawn(), before);
}

/// A recheck draws what the paint drew, though the window's affix list
/// lost the affix since: another node's 70 currencies (each its own
/// prefix apart) clear the list of 64 while the first node keeps its `$`
/// and does not paint again. The recheck shapes `$` again, as the paint
/// did, and finds no node that differs.
#[test]
fn a_recheck_after_the_affixes_cleared_finds_no_difference() {
    let library = plex();
    let figure = money("en_US", b"USD", 123_456);
    let mut window = Window::new(&library, &figure_style(), 1.0, vec![figure]);
    window.wait_for_marks(&[figure]);
    window.show(0, figure);
    window.frame();
    let other = mount(&mut window.phases, window.style, vec![figure]);
    for n in 0..70_u8 {
        let code = [b'Q', b'A' + n / 26, b'A' + n % 26];
        window.show_in(other, 0, money("en_US", &code, 123_456));
        window.frame();
    }
    assert_eq!(window.phases.recheck_paint(), []);
}

/// The width boundary kerning takes, recorded (run with `--nocapture`),
/// not gated: each fixture's money, -1,234.56 in its own currency, USD
/// and EUR, at 1x and 2x. `figure_size`'s width against the whole figure
/// written out and shaped as one run in the same style, in device pixels,
/// beside the affixes drawn apart: no kerning crosses into or out of one.
/// At 2x neither path puts advances on the digit pitch, so the two differ
/// only by each part's whole-pixel width (under a pixel each, the body's
/// too) and a boundary's kerning: a sanity bound of a pixel for each.
#[test]
fn boundary_kerning_widths_recorded() {
    let library = plex();
    for scale in [1.0_f32, 2.0] {
        for id in kui_locale::testing::FIXTURE_IDS {
            let own = locale(id).currency().letters();
            for code in [own, *b"USD", *b"EUR"] {
                let figure = money(id, &code, -123_456);
                let mut window = Window::new(&library, &figure_style(), scale, vec![figure]);
                window.wait_for_marks(&[figure]);
                window.show(0, figure);
                window.frame();
                let width = window.drawn().sizes[0].width * scale;
                let mut out = [0; kui_locale::UTF8_MAX];
                let text = figure.write_utf8(&mut out);
                let style = window.style;
                let engine = window.phases.text_mut().unwrap();
                let whole = engine
                    .shape(text, style, None, scale)
                    .expect("declared")
                    .width();
                let apart = (figure.joins().iter())
                    .zip([figure.prefix_bytes(), figure.suffix_bytes()])
                    .filter(|(joined, bytes)| !**joined && !bytes.is_empty())
                    .count();
                let gap = width - whole;
                let code = String::from_utf8_lossy(&code);
                println!(
                    "kerning-width {id} {code} {scale}x {text:?}: figure {width} px, \
                     whole {whole} px, gap {gap:+.2} px, {apart} apart"
                );
                if scale > 1.5 {
                    #[allow(clippy::cast_precision_loss)]
                    let bound = (2 * apart + 1) as f32;
                    assert!(
                        gap.abs() <= bound,
                        "{id} {code} at {scale}x {text:?}: {gap:+.2} px past {bound}"
                    );
                }
            }
        }
    }
}
