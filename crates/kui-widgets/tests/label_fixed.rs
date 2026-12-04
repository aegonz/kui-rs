//! Fixed slots and element lenses in the widgets: `Label::fixed_chars` (a
//! live figure reads in Paint only, a value that fits draws whole even in a
//! parent narrower than it, and a value too long for its slot, of any type
//! KUI checks, draws the overflow mark, whole, in a slot that holds it), a
//! label bound to one element of an array of cells (`LensAt`), and a text
//! field written through a `LensAtMut` (and a debug mount that stops when a
//! `Lens` or `LensAtMut` reads and writes two different fields). A value the
//! numeric table places fits its slot by width too, and slotted ticks
//! allocate nothing (counted by `kui-counters`' allocator for this thread).

use std::sync::{Arc, Barrier, OnceLock};

use kui_counters::alloc::{Counting, Snapshot};

use kui_core::cells::Local;
use kui_core::layout::{Align2, Cross, Flex};
use kui_core::node::NodeId;
use kui_core::numeric::{Fixed, Num, NumBuf};
use kui_core::phase::{
    BUILD, Body, Config, Lens, LensAt, LensAtMut, MEASURE, Marks, MeasureCx, PAINT, PLACE, PaintCx,
    Phases, Rd, StateId, TextConfig, TextSize, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint, Paint32, SlotRef};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphPlace, NumericStatus, StyleId, SystemFonts, TextOverflow,
    TextStyle,
};
use kui_widgets::{
    Component, FieldSource, FieldState, Label, LabelBody, LabelSlot, LabelValue, Text, TextField,
    Theme, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = kui_widgets::probe::THEME;

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 256 << 10,
    segments: 128,
    runs: 512,
    edits: 128,
    ids: 256,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

/// The numeric style, and a single-line text style for the field.
fn config() -> (Config, StyleId, StyleId) {
    config_on(library())
}

/// [`config`] on `fonts`.
fn config_on(fonts: Arc<FontLibrary>) -> (Config, StyleId, StyleId) {
    let mut declared = DeclaredStyles::new();
    let base = TextStyle::default().font_size(14.0);
    let numeric = declared.declare(&base.numeric().single_line());
    let line = declared.declare(&base.max_lines(1).overflow(TextOverflow::Visible));
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(fonts, declared));
    (cfg, numeric, line)
}

/// Drain `phases` until `style`'s numeric table lands, so every frame
/// after it draws figures from the table.
fn wait_for_numeric(phases: &mut Phases, style: StyleId) {
    wait_for_numeric_on(&library(), phases, style);
}

/// [`wait_for_numeric`] for a window on `fonts`.
fn wait_for_numeric_on(fonts: &FontLibrary, phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        fonts,
        || {
            engine.drain_numeric();
            engine.numeric(style).map(|_| ())
        },
        "numeric table did not land",
    );
}

fn step(phases: &mut Phases, delta: &mut FrameDelta) -> Visits {
    delta.reset();
    let before = phases.visits();
    phases.frame(false, delta);
    phases.visits().since(before)
}

fn lanes(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
}

/// Every node with body `B`, in tree order.
fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            out.push(node);
        }
        let kids: Vec<NodeId> = nodes.children(node).expect("mounted").iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    out
}

/// `node`'s glyphs as the replay holds them: each one's slot and ink.
fn glyphs(phases: &Phases, node: NodeId) -> Vec<(SlotRef, Paint32)> {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let Some(write) = delta
        .segments()
        .iter()
        .find(|seg| seg.id.index() == node.index())
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for run in delta.runs_of(write) {
        if let Some(records) = delta.run_records::<GlyphRec>(run) {
            out.extend(records.iter().map(|g| (g.slot, g.color())));
        }
    }
    out
}

/// `node`'s glyphs as their keys and inks: a slot is an index into one
/// window's table, so two windows' glyphs compare by key.
fn keyed_glyphs(phases: &Phases, node: NodeId) -> Vec<(GlyphKeyBits, Paint32)> {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let key = |slot: SlotRef| {
        delta
            .slot_assignments()
            .iter()
            .find(|a| a.slot == slot)
            .map(|a| a.key)
            .expect("a live glyph's slot is assigned")
    };
    glyphs(phases, node)
        .into_iter()
        .map(|(slot, ink)| (key(slot), ink))
        .collect()
}

const fn fx(raw: i64, scale: u8) -> Fixed {
    Fixed::new(raw, scale)
}

kui_core::state! {
    struct Quote {
        /// Drawn in a slot of 8 figures.
        slotted: Local<Fixed>,
        /// Drawn as measured: the control.
        measured: Local<Fixed>,
        /// One price per row.
        #[cells(rows_at)]
        rows: [Local<Fixed>; 3],
        /// Which row the bound label shows.
        pick: Local<u32>,
        /// The slotted labels' `fixed_chars`.
        slot: Local<u8>,
        /// Read by the view only to run its Build again.
        epoch: Local<u32>,
    }
}

#[derive(PartialEq)]
struct QuoteView {
    st: StateId<Quote>,
    numeric: StyleId,
}

impl Component for QuoteView {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let st = self.st;
        let pick = *rd.local(&rd.state(st).pick);
        let chars = *rd.local(&rd.state(st).slot);
        let _ = rd.local(&rd.state(st).epoch);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(Label::of(Quote::slotted(st), self.numeric).fixed_chars(chars));
            ui.add(Label::of(Quote::measured(st), self.numeric));
            for i in 0..3 {
                ui.key(u64::from(i))
                    .add(Label::of(Quote::rows_at(st, i), self.numeric).fixed_chars(chars));
            }
            ui.add(Label::of(Quote::rows_at(st, pick), self.numeric).fixed_chars(chars));
            // The mark as a plain label draws it: the reference.
            ui.add(Label::text(Text::from("####"), self.numeric).ink(Token::Warning));
        });
    }
}

struct Window {
    phases: Phases,
    st: StateId<Quote>,
    delta: FrameDelta,
    /// The slotted label, the measured one, the three row labels, the
    /// picked row's label.
    slotted: NodeId,
    measured: NodeId,
    rows: [NodeId; 3],
    picked: NodeId,
    mark: NodeId,
}

type FixedLabel = LabelBody<Lens<Quote, Local<Fixed>>>;
type RowLabel = LabelBody<LensAt<Quote, Local<Fixed>>>;

fn window(chars: u8) -> Window {
    window_from(chars, fx(12_345, 2), [fx(100, 2), fx(200, 2), fx(300, 2)])
}

/// [`window`] with the slotted label's first value and the rows'.
fn window_from(chars: u8, slotted: Fixed, rows: [Fixed; 3]) -> Window {
    window_in(400, chars, slotted, rows)
}

/// [`window_from`] in a window `width` points wide: every label's parent.
fn window_in(width: u32, chars: u8, slotted: Fixed, rows: [Fixed; 3]) -> Window {
    let (cfg, numeric, _) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(width, 300, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Quote {
            slotted: cx.local(slotted),
            measured: cx.local(fx(12_345, 2)),
            rows: rows.map(|row| cx.local(row)),
            pick: cx.local(1),
            slot: cx.local(chars),
            epoch: cx.local(0),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(QuoteView { st, numeric }));
    wait_for_numeric(&mut phases, numeric);
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
    let fixed = nodes_of::<FixedLabel>(&phases);
    let rows = nodes_of::<RowLabel>(&phases);
    let mark = nodes_of::<LabelBody<Text>>(&phases)[0];
    Window {
        st,
        slotted: fixed[0],
        measured: fixed[1],
        rows: [rows[0], rows[1], rows[2]],
        picked: rows[3],
        mark,
        phases,
        delta,
    }
}

impl Window {
    fn write(&mut self, write: impl FnOnce(&mut Quote, &mut Marks)) -> Visits {
        self.phases.lease().update(self.st, write);
        step(&mut self.phases, &mut self.delta)
    }

    /// The source ids of the cells `pick` names.
    fn src(&mut self, pick: impl FnOnce(&Quote) -> u32) -> u32 {
        let lease = self.phases.lease();
        pick(lease.state(self.st).expect("inserted"))
    }
}

/// A live figure in a fixed slot reads in Paint only: its ticks run no
/// Build, Measure or Place, and its Measure read nothing of the cell. The
/// same label measured from its value (the control) runs Measure on a tick.
#[test]
fn a_live_figure_in_a_slot_ticks_in_paint_only() {
    let mut w = window(8);
    let slotted = w.src(|q| q.slotted.src());
    let measured = w.src(|q| q.measured.src());
    assert!(!w.phases.reads(w.slotted, MEASURE).any(|s| s == slotted));
    assert!(w.phases.reads(w.measured, MEASURE).any(|s| s == measured));
    assert!(w.phases.reads(w.slotted, PAINT).any(|s| s == slotted));
    for k in 1..=50 {
        let v = w.write(|q, marks| {
            q.slotted.set(marks, fx(12_345 + k, 2));
        });
        assert_eq!(lanes(v), [0, 0, 0, 1], "tick {k}");
    }
    let v = w.write(|q, marks| {
        q.measured.set(marks, fx(99_999, 2));
    });
    assert_eq!(lanes(v)[0], 0);
    assert_eq!(lanes(v)[1], 1, "the control measures its value");
    assert_eq!(w.phases.recheck_paint(), []);
}

/// A value of more characters than its slot draws the overflow mark, glyph
/// for glyph the reference `####` in Warning ink, and goes back to its
/// figures when it fits again. (That the slot's Measure shapes the mark is
/// `a_narrow_slot_cuts_the_mark`'s: here the reference label's own Measure
/// shapes `####` too.)
#[test]
fn overflow_draws_the_mark_in_warning_ink() {
    let mut w = window(6);
    let reference = glyphs(&w.phases, w.mark);
    assert_eq!(reference.len(), 4);
    let figures = glyphs(&w.phases, w.slotted);
    assert_eq!(figures.len(), 6, "123.45 fits six");
    assert_ne!(figures[0].1, reference[0].1, "figures in Text ink");

    let v = w.write(|q, marks| {
        q.slotted.set(marks, fx(123_456, 2));
    });
    assert_eq!(lanes(v), [0, 0, 0, 1]);
    assert_eq!(glyphs(&w.phases, w.slotted), reference, "1234.56 overflows");

    // The control: the measured label draws the same value whole.
    w.write(|q, marks| {
        q.measured.set(marks, fx(123_456, 2));
    });
    assert_eq!(glyphs(&w.phases, w.measured).len(), 7);

    w.write(|q, marks| {
        q.slotted.set(marks, fx(-12_345, 3));
    });
    assert_eq!(
        glyphs(&w.phases, w.slotted),
        reference,
        "-12.345 overflows too"
    );
    w.write(|q, marks| {
        q.slotted.set(marks, fx(-1_234, 2));
    });
    let back = glyphs(&w.phases, w.slotted);
    assert_eq!(back.len(), 6, "-12.34 fits again");
    assert_eq!(back[0].1, figures[0].1);
    assert_eq!(w.phases.recheck_paint(), []);
}

/// A slot narrower than the mark draws the mark cut to it, shaped at
/// Measure: every value fits until the write and no other label shows
/// `##`, so no Paint drew it before, and the cache holds it only because
/// the slot's Measure put it there.
#[test]
fn a_narrow_slot_cuts_the_mark() {
    let mut w = window_from(2, fx(7, 0), [fx(1, 0), fx(2, 0), fx(3, 0)]);
    assert_eq!(glyphs(&w.phases, w.slotted).len(), 1, "7 fits");
    let shapes = w.phases.text().expect("text").shape_invocations();
    w.write(|q, marks| {
        q.slotted.set(marks, fx(123, 0));
    });
    assert_eq!(w.phases.text().expect("text").shape_invocations(), shapes);
    let mark = glyphs(&w.phases, w.mark);
    assert_eq!(glyphs(&w.phases, w.slotted), mark[..2]);
}

/// The slot is as wide as its figures or the mark, whichever is wider: `#`
/// is wider than `0` in the test face, so a slot of four is the mark's width
/// and a slot of eight its zeros'.
#[test]
fn the_slot_holds_the_mark() {
    let w = window(4);
    let width = |node| w.phases.rect(node).expect("mounted")[2];
    let mark = width(w.mark);
    assert!(mark > 0.0);
    assert_eq!(width(w.slotted), mark, "a slot of four holds `####`");
    let w8 = window(8);
    let width8 = |node| w8.phases.rect(node).expect("mounted")[2];
    assert!(
        width8(w8.slotted) > width8(w8.mark),
        "eight zeros are wider than the mark"
    );
}

/// In a parent narrower than the mark, the mark still draws whole: four `#`
/// in Warning ink, never ellipsized. The control: the reference `####`,
/// drawn as text bounded by the same parent, is cut.
#[test]
fn a_squeezed_slot_draws_the_mark_whole() {
    let mut wide = window(4);
    let hash = glyphs(&wide.phases, wide.mark);
    assert_eq!(hash.len(), 4);
    let _ = wide.write(|q, marks| {
        q.slotted.set(marks, fx(123_456, 2));
    });
    assert_eq!(glyphs(&wide.phases, wide.slotted), hash);

    let mark_w = wide.phases.rect(wide.mark).expect("mounted")[2];
    let w8 = window(8);
    let zeros_w = w8.phases.rect(w8.slotted).expect("mounted")[2] / 2.0;
    assert!(zeros_w < mark_w, "the face's `####` is wider than `0000`");
    // A parent between four zeros and the mark.
    let parent = (1..400_u16)
        .find(|&p| f32::from(p) > zeros_w && f32::from(p) < mark_w)
        .expect("a whole point between the two");
    let parent = u32::from(parent);
    let mut w = window_in(parent, 4, fx(12, 0), [fx(1, 0), fx(2, 0), fx(3, 0)]);
    let _ = w.write(|q, marks| {
        q.slotted.set(marks, fx(123_456, 2));
    });
    let drawn = glyphs(&w.phases, w.slotted);
    assert_eq!(drawn.len(), 4, "the mark whole, in a {parent} pt parent");
    assert!(drawn.iter().all(|g| *g == drawn[0]), "four of one glyph");
    assert_eq!(drawn[0].1, hash[0].1, "in Warning ink");
    assert_ne!(
        glyphs(&w.phases, w.mark),
        drawn,
        "the control: `####` drawn as bounded text is cut"
    );
}

/// A value that fits its slot draws whole in a parent narrower than it:
/// its four figures from the numeric table, never cut by the ellipsizing
/// style, and no tick shapes. The control: the same value drawn as measured
/// text, bounded by the same parent, is cut.
#[test]
fn a_fitting_value_draws_whole_in_a_squeezed_parent() {
    let rows = [fx(1, 0), fx(2, 0), fx(3, 0)];
    let wide = window_from(4, fx(1_234, 0), rows);
    let whole = keyed_glyphs(&wide.phases, wide.slotted);
    assert_eq!(whole.len(), 4, "1234 in a wide parent");
    let w8 = window(8);
    let four_figures = w8.phases.rect(w8.slotted).expect("mounted")[2] / 2.0;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "half of four figures: a few dozen points"
    )]
    let parent = (four_figures / 2.0) as u32;
    let mut w = window_in(parent, 4, fx(1_234, 0), rows);
    assert!(w.phases.rect(w.slotted).expect("mounted")[2] < four_figures);
    assert_eq!(
        keyed_glyphs(&w.phases, w.slotted),
        whole,
        "1234 whole in a {parent} pt parent"
    );
    let shapes = w.phases.text().expect("text").shape_invocations();
    for k in 1..=20 {
        let v = w.write(|q, marks| {
            q.slotted.set(marks, fx(1_234 + k, 0));
        });
        assert_eq!(lanes(v), [0, 0, 0, 1], "tick {k}");
        assert_eq!(glyphs(&w.phases, w.slotted).len(), 4, "tick {k}");
    }
    assert_eq!(
        w.phases.text().expect("text").shape_invocations(),
        shapes,
        "no tick shapes"
    );
    let _ = w.write(|q, marks| {
        q.slotted.set(marks, fx(1_234, 0));
        q.measured.set(marks, fx(1_234, 0));
    });
    assert_eq!(keyed_glyphs(&w.phases, w.slotted), whole);
    assert_ne!(
        keyed_glyphs(&w.phases, w.measured),
        whole,
        "the control: measured text bounded by the parent is cut"
    );
}

kui_core::state! {
    struct Mixed {
        /// In a slot of 4.
        count: Local<u32>,
        /// In a slot of 6.
        ratio: Local<f64>,
        /// In a slot of 3.
        name: Local<Text>,
        /// In a slot of 1 and one of 3.
        price: Local<Fixed>,
        /// In a slot of 49, which holds 48.
        long: Local<Text>,
        /// In a slot of 5: a figure with `%`, wider than a figure.
        pct: Local<Text>,
        /// In a slot of 5: a signed percent, KUI's own number, through
        /// `NumBuf`'s slot path.
        num: Local<Num>,
    }
}

#[derive(PartialEq)]
struct MixedView {
    st: StateId<Mixed>,
    numeric: StyleId,
}

impl Component for MixedView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let (st, n) = (self.st, self.numeric);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(Label::of(Mixed::count(st), n).fixed_chars(4));
            ui.add(Label::of(Mixed::ratio(st), n).fixed_chars(6));
            ui.add(Label::of(Mixed::name(st), n).fixed_chars(3));
            ui.add(Label::of(Mixed::price(st), n).fixed_chars(1));
            ui.add(Label::of(Mixed::price(st), n).fixed_chars(3));
            ui.add(Label::of(Mixed::long(st), n).fixed_chars(49));
            ui.add(Label::of(Mixed::pct(st), n).fixed_chars(5));
            ui.add(Label::of(Mixed::num(st), n).fixed_chars(5));
            ui.add(Label::text(Text::from("####"), n).ink(Token::Warning));
        });
    }
}

/// `n` ones, at most 49.
fn ones(n: usize) -> Text {
    const ONES: &str = "1111111111111111111111111111111111111111111111111";
    Text::from(&ONES[..n])
}

/// The [`MixedView`] window: its state and each label's node.
struct MixedWindow {
    phases: Phases,
    st: StateId<Mixed>,
    delta: FrameDelta,
    count: NodeId,
    ratio: NodeId,
    name: NodeId,
    /// The price in a slot of 1, then in a slot of 3.
    one: NodeId,
    three: NodeId,
    long: NodeId,
    pct: NodeId,
    num: NodeId,
    /// The reference `####`, drawn as text.
    mark: NodeId,
    numeric: StyleId,
}

/// [`MixedView`] in a window `width` points wide (every label's parent),
/// each value fitting its slot, after its first frame.
fn mixed_window(width: u32) -> MixedWindow {
    mixed_window_on(width, library(), true)
}

/// [`mixed_window`] on `fonts`; its first frame waits for the numeric
/// table to land only when `land`.
fn mixed_window_on(width: u32, fonts: Arc<FontLibrary>, land: bool) -> MixedWindow {
    let (cfg, numeric, _) = config_on(Arc::clone(&fonts));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(width, 400, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Mixed {
            count: cx.local(1_234),
            ratio: cx.local(1.5),
            name: cx.local(Text::from("AB")),
            price: cx.local(fx(7, 0)),
            long: cx.local(ones(48)),
            pct: cx.local(Text::from("+1234")),
            num: cx.local(Num::signed_percent(12.0, 0)),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(MixedView { st, numeric }));
    if land {
        wait_for_numeric_on(&fonts, &mut phases, numeric);
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
    let texts = nodes_of::<LabelBody<Lens<Mixed, Local<Text>>>>(&phases);
    let prices = nodes_of::<LabelBody<Lens<Mixed, Local<Fixed>>>>(&phases);
    MixedWindow {
        count: nodes_of::<LabelBody<Lens<Mixed, Local<u32>>>>(&phases)[0],
        ratio: nodes_of::<LabelBody<Lens<Mixed, Local<f64>>>>(&phases)[0],
        name: texts[0],
        long: texts[1],
        pct: texts[2],
        num: nodes_of::<LabelBody<Lens<Mixed, Local<Num>>>>(&phases)[0],
        one: prices[0],
        three: prices[1],
        mark: nodes_of::<LabelBody<Text>>(&phases)[0],
        numeric,
        st,
        phases,
        delta,
    }
}

impl MixedWindow {
    fn write(&mut self, write: impl FnOnce(&mut Mixed, &mut Marks)) -> Visits {
        self.phases.lease().update(self.st, write);
        step(&mut self.phases, &mut self.delta)
    }

    /// Every slotted label's glyphs by key, in the view's order.
    fn slotted(&self) -> [Vec<(GlyphKeyBits, Paint32)>; 6] {
        [
            self.count, self.ratio, self.name, self.one, self.three, self.long,
        ]
        .map(|node| keyed_glyphs(&self.phases, node))
    }
}

/// Each value type KUI checks draws the overflow mark, glyph for glyph the
/// reference `####` in Warning ink (cut to a slot of fewer than four), when
/// it is too long for its slot, and its own glyphs when it fits: an
/// integer, an `f64` (through its `Display`), a text, a `Fixed` in slots of
/// one and three, and a text in a slot of 49, which holds 48.
#[test]
fn every_checked_value_draws_the_mark_when_too_long() {
    let mut w = mixed_window(800);
    let reference = glyphs(&w.phases, w.mark);
    assert_eq!(reference.len(), 4);
    let warning = reference[0].1;
    let fits = |w: &MixedWindow, node, n: usize, what: &str| {
        let drawn = glyphs(&w.phases, node);
        assert_eq!(drawn.len(), n, "{what} fits");
        assert!(
            drawn.iter().all(|g| g.1 != warning),
            "{what} in its own ink"
        );
    };
    fits(&w, w.count, 4, "1234 in 4");
    fits(&w, w.ratio, 3, "1.5 in 6");
    fits(&w, w.name, 2, "AB in 3");
    fits(&w, w.one, 1, "7 in 1");
    fits(&w, w.three, 1, "7 in 3");
    fits(&w, w.long, 48, "48 ones in 48");

    let _ = w.write(|m, marks| {
        m.count.set(marks, 12_345);
        m.ratio.set(marks, 1_234.567_8);
        m.name.set(marks, Text::from("ABCD"));
        m.price.set(marks, fx(125, 1));
        m.long.set(marks, ones(49));
    });
    assert_eq!(glyphs(&w.phases, w.count), reference, "12345 in 4");
    assert_eq!(glyphs(&w.phases, w.ratio), reference, "1234.5678 in 6");
    assert_eq!(glyphs(&w.phases, w.name), reference[..3], "ABCD in 3");
    assert_eq!(glyphs(&w.phases, w.one), reference[..1], "12.5 in 1");
    assert_eq!(glyphs(&w.phases, w.three), reference[..3], "12.5 in 3");
    assert_eq!(glyphs(&w.phases, w.long), reference, "49 ones in 48");

    let _ = w.write(|m, marks| {
        m.count.set(marks, 9_999);
        m.price.set(marks, fx(15, 1));
    });
    fits(&w, w.count, 4, "9999 in 4, again");
    assert_eq!(glyphs(&w.phases, w.one), reference[..1], "1.5 in 1");
    fits(&w, w.three, 3, "1.5 in 3");
    assert_eq!(w.phases.recheck_paint(), []);
}

/// In a parent narrower than any of them, every value that fits its slot
/// draws whole, glyph for glyph as in a wide window: an integer and a
/// `Fixed` through the numeric path, an `f64` and a text through the text
/// path. Ticks of an integer and an `f64` (figures, in the table) run Paint
/// alone and shape nothing. The control: the reference `####`, drawn as
/// bounded text, is cut.
#[test]
fn every_checked_value_that_fits_draws_whole_in_a_squeezed_parent() {
    let wide = mixed_window(800);
    let mut narrow = mixed_window(6);
    assert_eq!(narrow.slotted(), wide.slotted());
    assert_ne!(
        keyed_glyphs(&narrow.phases, narrow.mark),
        keyed_glyphs(&wide.phases, wide.mark),
        "the control: `####` drawn as bounded text is cut"
    );
    let shapes = narrow.phases.text().expect("text").shape_invocations();
    // 3.5 to 8.5: each a new value of three characters.
    for k in 1..=6_u32 {
        let v = narrow.write(|m, marks| {
            m.count.set(marks, 4_321 + k);
            m.ratio.set(marks, f64::from(k) + 2.5);
        });
        assert_eq!(lanes(v), [0, 0, 0, 2], "tick {k}");
        let drawn = narrow.slotted();
        assert_eq!((drawn[0].len(), drawn[1].len()), (4, 3), "tick {k}");
    }
    assert_eq!(
        narrow.phases.text().expect("text").shape_invocations(),
        shapes,
        "no tick shapes"
    );
    let _ = narrow.write(|m, marks| {
        m.count.set(marks, 4_321);
        m.ratio.set(marks, -0.25);
        m.name.set(marks, Text::from("XYZ"));
        m.price.set(marks, fx(9, 0));
    });
    let drawn = narrow.slotted();
    let lens: Vec<usize> = drawn.iter().map(Vec::len).collect();
    assert_eq!(lens, [4, 5, 3, 1, 1, 48]);
}

/// A value the numeric table places fits its slot by width as well as by
/// count, so a value with `%` no longer spills past its slot: `+123%` has
/// the five characters a slot of five holds, but `%` is wider than a
/// figure, so it passes the slot and draws the mark, glyph for glyph the
/// reference `####`, in a wide parent and in a squeezed one. `+1234`, as
/// wide as the slot, draws, and so does `+12%`. KUI's own signed percent
/// (`Num::signed_percent`, drawn through `NumBuf`'s slot path) fits by
/// width the same way: `+123%` draws the mark, `+12%` its figures. The
/// control: a shaped text fits by count alone (`XYZ` in a slot of 3,
/// though `X` is wider than a figure).
#[test]
fn a_table_figure_wider_than_its_slot_draws_the_mark() {
    let reference = {
        let w = mixed_window(800);
        keyed_glyphs(&w.phases, w.mark)
    };
    assert_eq!(reference.len(), 4);
    for width in [800, 6] {
        let mut w = mixed_window(width);
        assert_eq!(
            keyed_glyphs(&w.phases, w.pct).len(),
            5,
            "+1234 in 5, {width} pt"
        );
        assert_eq!(
            keyed_glyphs(&w.phases, w.num).len(),
            4,
            "the number +12% in 5, {width} pt"
        );
        let _ = w.write(|m, marks| {
            m.pct.set(marks, Text::from("+123%"));
            m.num.set(marks, Num::signed_percent(123.0, 0));
        });
        assert_eq!(
            keyed_glyphs(&w.phases, w.pct),
            reference,
            "+123% in 5, {width} pt"
        );
        assert_eq!(
            keyed_glyphs(&w.phases, w.num),
            reference,
            "the number +123% in 5, {width} pt"
        );
        let _ = w.write(|m, marks| {
            m.pct.set(marks, Text::from("+12%"));
            m.num.set(marks, Num::signed_percent(12.0, 0));
            m.name.set(marks, Text::from("XYZ"));
        });
        for node in [w.pct, w.num] {
            let drawn = keyed_glyphs(&w.phases, node);
            assert_eq!(drawn.len(), 4, "+12% in 5, {width} pt");
            assert!(
                drawn.iter().all(|g| g.1 != reference[0].1),
                "in its own ink"
            );
        }
        assert_eq!(
            keyed_glyphs(&w.phases, w.name).len(),
            3,
            "XYZ in 3, {width} pt"
        );
        assert_eq!(w.phases.recheck_paint(), []);
    }
}

/// A slot drawn before its style's numeric table lands fits by count (the
/// value is shaped, its width unknown): `+123%` draws its five glyphs. The
/// landing measures and paints the label again, and the width rule then
/// draws the mark, glyph for glyph the window's reference `####`. The
/// table's worker is held on a barrier until the first frames ran, on a
/// font library of this test's own.
#[test]
fn a_slot_drawn_before_its_table_lands_fits_by_count_then_by_width() {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&fonts, Some(Arc::clone(&barrier)));
    let mut w = mixed_window_on(800, Arc::clone(&fonts), false);
    let _ = w.write(|m, marks| {
        m.pct.set(marks, Text::from("+123%"));
    });
    let numeric = w.numeric;
    let landed = |w: &MixedWindow| {
        w.phases
            .text()
            .expect("text")
            .numeric_status(numeric)
            .is_some_and(|(_, status)| matches!(status, NumericStatus::Ready(_)))
    };
    assert!(!landed(&w), "held: the table has not landed");
    let shaped = keyed_glyphs(&w.phases, w.pct);
    assert_eq!(shaped.len(), 5, "+123% shaped, fitting by count");
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&fonts, None);
    wait_for_numeric_on(&fonts, &mut w.phases, numeric);
    let _ = step(&mut w.phases, &mut w.delta);
    assert!(landed(&w));
    assert_eq!(
        keyed_glyphs(&w.phases, w.pct),
        keyed_glyphs(&w.phases, w.mark),
        "+123% in 5 once the table landed: the mark"
    );
    assert_eq!(w.phases.recheck_paint(), []);
}

/// Slotted ticks in a parent narrower than every slot allocate nothing and
/// shape nothing: an integer, an `f64` (written through its `Display`), a
/// `Fixed` in slots of one and three, a percent text and a signed percent
/// number, drawing their figures whole or, on every fourth tick, the
/// overflow mark whole, both unbounded (the percents too wide for their
/// slots, the others too long). Each tick runs the labels' Paint alone;
/// the frames are counted by this thread's allocator, the glyphs checked
/// after each.
#[test]
fn slotted_ticks_in_a_squeezed_parent_allocate_and_shape_nothing() {
    let warning = {
        let w = mixed_window(800);
        glyphs(&w.phases, w.mark)[0].1
    };
    let mut w = mixed_window(6);
    let values = |k: u32| {
        if k % 4 == 3 {
            (10_000 + k, 1_234.567_8, fx(125, 1), "+123%", 123.0)
        } else {
            (
                1_000 + k,
                f64::from(k) + 0.25,
                fx(i64::from(k % 10), 0),
                "+1234",
                f64::from(k),
            )
        }
    };
    let tick = |w: &mut MixedWindow, k: u32| {
        let (count, ratio, price, pct, num) = values(k);
        let before = Snapshot::now();
        let v = w.write(|m, marks| {
            m.count.set(marks, count);
            m.ratio.set(marks, ratio);
            m.price.set(marks, price);
            m.pct.set(marks, Text::from(pct));
            m.num.set(marks, Num::signed_percent(num, 0));
        });
        (Snapshot::now().since(before).allocs(), v)
    };
    for k in 0..8 {
        let _ = tick(&mut w, k);
    }
    let shapes = w.phases.text().expect("text").shape_invocations();
    let mut allocs = 0;
    for k in 8..72 {
        let (made, v) = tick(&mut w, k);
        allocs += made;
        // The percent text repaints when it turns `+123%` and back; the
        // number changes every tick.
        let pct_paints = u64::from(k % 4 == 3 || k % 4 == 0);
        assert_eq!(lanes(v), [0, 0, 0, 5 + pct_paints], "tick {k}");
        let drawn = |node| glyphs(&w.phases, node);
        let marked = |node, n: usize| {
            let g = drawn(node);
            g.len() == n && g.iter().all(|g| g.1 == warning)
        };
        if k % 4 == 3 {
            assert!(marked(w.count, 4), "the mark in 4, tick {k}");
            assert!(marked(w.ratio, 4), "the mark in 6, tick {k}");
            assert!(marked(w.one, 1), "the mark in 1, tick {k}");
            assert!(marked(w.three, 3), "the mark in 3, tick {k}");
            assert!(marked(w.pct, 4), "the mark for +123% in 5, tick {k}");
            assert!(marked(w.num, 4), "the mark for the number +123%, tick {k}");
        } else {
            let ratio = (f64::from(k) + 0.25).to_string().len();
            assert_eq!(drawn(w.count).len(), 4, "tick {k}");
            assert_eq!(drawn(w.ratio).len(), ratio, "tick {k}");
            assert_eq!((drawn(w.one).len(), drawn(w.three).len()), (1, 1));
            assert_eq!(drawn(w.pct).len(), 5, "+1234 in 5, tick {k}");
            let num = format!("+{k}%").len();
            assert_eq!(drawn(w.num).len(), num, "+{k}% in 5, tick {k}");
        }
    }
    assert_eq!(allocs, 0, "64 slotted ticks allocate nothing");
    assert_eq!(
        w.phases.text().expect("text").shape_invocations(),
        shapes,
        "no tick shapes"
    );
}

/// An app's own value, a signed whole percent, written into a stack
/// buffer: in a slot it draws as KUI's own values do, in one call to
/// `LabelSlot::paint_text`.
#[derive(Clone, Copy, PartialEq)]
struct Pct(i32);

impl Pct {
    fn text(self) -> NumBuf {
        Num::signed_percent(f64::from(self.0), 0).format()
    }
}

impl LabelValue for Pct {
    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        cx.text(self.text().as_str(), style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        cx.text_str(at, self.text().as_str(), style, align, paint);
    }

    fn paint_in_slot(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        slot.paint_text(cx, at, self.text().as_str(), style, align, paint);
    }
}

kui_core::state! {
    struct Slots {
        /// Every [`Spec`] label's value.
        text: Local<Text>,
        /// An app's own value, in a slot of 5.
        pct: Local<Pct>,
    }
}

/// How a [`SlotsView`] label holds its slot.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Spec {
    Chars(u8),
    Like(&'static str),
}

/// A label for each spec, all showing `text`; the app's [`Pct`] in a slot
/// of 5; the reference `####` in Warning ink, drawn as text in a slot of 4
/// (unbounded, as the mark draws).
#[derive(PartialEq)]
struct SlotsView {
    st: StateId<Slots>,
    numeric: StyleId,
    specs: &'static [Spec],
    /// Every label as wide as the window.
    stretch: bool,
}

impl Component for SlotsView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let (st, n) = (self.st, self.numeric);
        let cross = if self.stretch {
            Cross::Stretch
        } else {
            Cross::Start
        };
        ui.column(Flex::column().gap(4.0).cross(cross), |ui| {
            for (key, spec) in (0..).zip(self.specs) {
                let label = Label::of(Slots::text(st), n);
                ui.keyed(key, |ui| {
                    ui.add(match *spec {
                        Spec::Chars(chars) => label.fixed_chars(chars),
                        Spec::Like(template) => label.fixed_like(template),
                    });
                });
            }
            ui.add(Label::of(Slots::pct(st), n).fixed_chars(5));
            // In a slot, so it draws unbounded, whole in a squeezed parent.
            ui.add(
                Label::text(Text::from("####"), n)
                    .ink(Token::Warning)
                    .fixed_chars(4),
            );
        });
    }
}

/// A [`SlotsView`] window, after its first frame with the numeric table
/// landed.
struct SlotsWindow {
    phases: Phases,
    st: StateId<Slots>,
    delta: FrameDelta,
    /// Each spec's label, in order.
    specs: Vec<NodeId>,
    pct: NodeId,
    /// The reference `####`, drawn as text.
    mark: NodeId,
    numeric: StyleId,
}

/// [`SlotsView`] on `fonts` in a window (every label's parent) `width`
/// points wide at `scale`, its labels showing `text`, each as wide as the
/// window when `stretch`.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a test window's size in device pixels"
)]
fn slots_window(
    fonts: &Arc<FontLibrary>,
    width: u32,
    scale: f32,
    specs: &'static [Spec],
    text: &'static str,
    stretch: bool,
) -> SlotsWindow {
    let (cfg, numeric, _) = config_on(Arc::clone(fonts));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    let px = |pt: u32| (pt as f32 * scale).round() as u32;
    unrooted.set_viewport(px(width), px(400), scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Slots {
            text: cx.local(Text::from(text)),
            pct: cx.local(Pct(12)),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(SlotsView {
        st,
        numeric,
        specs,
        stretch,
    }));
    wait_for_numeric_on(fonts, &mut phases, numeric);
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
    SlotsWindow {
        specs: nodes_of::<LabelBody<Lens<Slots, Local<Text>>>>(&phases),
        pct: nodes_of::<LabelBody<Lens<Slots, Local<Pct>>>>(&phases)[0],
        mark: nodes_of::<LabelBody<Text>>(&phases)[0],
        numeric,
        st,
        phases,
        delta,
    }
}

impl SlotsWindow {
    fn write(&mut self, write: impl FnOnce(&mut Slots, &mut Marks)) {
        self.phases.lease().update(self.st, write);
        let _ = step(&mut self.phases, &mut self.delta);
    }

    /// Show `text` in every spec's label.
    fn show(&mut self, text: &'static str) {
        self.write(|s, marks| {
            let _ = s.text.set(marks, Text::from(text));
        });
    }

    /// What `node` drew: `Some(n)`, `n` glyphs of its value, in its own ink;
    /// `None`, the mark, glyph for glyph the reference `####` (cut to a
    /// narrower slot).
    fn drawn(&self, node: NodeId) -> Option<usize> {
        let reference = keyed_glyphs(&self.phases, self.mark);
        let drawn = keyed_glyphs(&self.phases, node);
        if !drawn.is_empty() && drawn.iter().all(|g| g.1 == reference[0].1) {
            assert!(reference.starts_with(&drawn), "the mark, glyph for glyph");
            None
        } else {
            Some(drawn.len())
        }
    }

    /// What each spec's label drew ([`Self::drawn`]).
    fn verdicts(&self) -> Vec<Option<usize>> {
        self.specs.iter().map(|&node| self.drawn(node)).collect()
    }

    /// `node`'s committed width, in points.
    fn width(&self, node: NodeId) -> f32 {
        self.phases.rect(node).expect("mounted")[2]
    }
}

/// A slot's room is the widest of its zeros, its mark and its box, so a
/// value narrower than the mark fits in a parent narrower than the slot: in
/// a slot of 4 (zeros 32 px, the mark 40 px at 14 pt and 1x) `+12%` (37 px),
/// `-12%` and `1.5%` draw, and in a slot of 3 (zeros 24 px, the mark 30 px)
/// `12%` and `-5%` do, in a 30 pt parent at 1x and 2x, as in a wide one.
/// The control: a value wider than the mark draws the mark (`%%%%` in 4,
/// `%%%` in 3), and `%%%`, within the mark's 40 px, fits the slot of 4.
#[test]
fn a_value_narrower_than_its_slots_mark_draws_in_a_squeezed_parent() {
    const SPECS: &[Spec] = &[Spec::Chars(4), Spec::Chars(3)];
    for scale in [1.0, 2.0] {
        for width in [800, 30] {
            let mut w = slots_window(&library(), width, scale, SPECS, "+12%", false);
            let at = format!("in a {width} pt parent at {scale}x");
            for (text, verdicts) in [
                ("+12%", [Some(4), None]),
                ("-12%", [Some(4), None]),
                ("1.5%", [Some(4), None]),
                ("12%", [Some(3), Some(3)]),
                ("-5%", [Some(3), Some(3)]),
                ("%%%%", [None, None]),
                ("%%%", [Some(3), None]),
            ] {
                w.show(text);
                assert_eq!(w.verdicts(), verdicts, "{text} in 4 and 3, {at}");
            }
            assert_eq!(w.phases.recheck_paint(), []);
        }
    }
}

/// The verdict of a value that fills a slot sized by count depends on the
/// scale: below 1.5x and up to 24 px figures snap to whole pixels, so at
/// 14 pt `12.5%` (41 px) passes a slot of 5 (40 px) and `+0.42%` (49 px) a
/// slot of 6 (48 px) at 1x, and both fit at 1.75x and 2x (the rule: the
/// mark, never a spill). A slot sized by a template holds the same values
/// at every scale: `+0.42%` fits `fixed_like("+0.00%")` and `12.5%` fits
/// `fixed_like("00.0%")`, whose Measure reserves the template's own width
/// (49 and 41 px at 1x, one pixel more than the zeros of their length).
/// The template's width is the limit: `+1234%`, as many characters as
/// `+0.00%`, is wider and draws the mark, and so does a value longer than
/// its template. Each verdict holds in a wide parent and a squeezed one.
#[test]
fn a_slot_by_count_depends_on_the_scale_and_a_template_does_not() {
    const SPECS: &[Spec] = &[
        Spec::Chars(5),
        Spec::Chars(6),
        Spec::Like("+0.00%"),
        Spec::Like("00.0%"),
    ];
    for (scale, width) in [1.0_f32, 1.75, 2.0]
        .into_iter()
        .flat_map(|scale| [(scale, 800), (scale, 6)])
    {
        let mut w = slots_window(&library(), width, scale, SPECS, "1", false);
        let at = format!("at {scale}x in a {width} pt parent");
        if scale == 1.0 && width == 800 {
            let widths: Vec<f32> = w.specs.iter().map(|&node| w.width(node)).collect();
            assert_eq!(widths, [40.0, 48.0, 49.0, 41.0], "the slots' widths {at}");
        }
        let one_x = scale < 1.5;
        w.show("12.5%");
        let fills_five = if one_x { None } else { Some(5) };
        assert_eq!(
            w.verdicts(),
            [fills_five, Some(5), Some(5), Some(5)],
            "12.5% {at}"
        );
        w.show("+0.42%");
        let fills_six = if one_x { None } else { Some(6) };
        assert_eq!(
            w.verdicts(),
            [None, fills_six, Some(6), None],
            "+0.42% {at}"
        );
        w.show("+1234%");
        assert_eq!(w.verdicts()[2], None, "+1234% in +0.00% {at}");
        w.show("+10.00%");
        assert_eq!(w.verdicts()[2], None, "+10.00% in +0.00% {at}");
        w.show("-9.99%");
        assert_eq!(w.verdicts()[2], Some(6), "-9.99% in +0.00% {at}");
        assert_eq!(w.phases.recheck_paint(), []);
    }
}

#[path = "../../kui-text/tests/support/otf.rs"]
mod otf;

/// A face without `0` (kui-text's planted face, `0` falling back to IBM
/// Plex Sans beside it) keeps the width rule: its table places `+`, the
/// other figures and `%`, but not `0`, so Measure shapes the slot's zeros
/// (Plex's, 42 px for five at 14 pt and 1x), and the face's figures (9 px
/// each) are wider. `+123%` (46 px) draws the mark in a slot of 5, never
/// spilling into its neighbour, in a wide parent and a squeezed one; `+12%`
/// (37 px) and `1234` draw their value, not the mark. (The planted face has
/// no outlines, so its figures draw no glyph; the mark's `#` is Plex's.)
#[test]
fn a_face_without_zero_keeps_the_width_rule() {
    let fonts = Arc::new(
        FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(otf::with_rule(otf::Rule::MissingZero))
            .font_data(kui_text::testing::PLEX_SANS)
            .default_family(otf::RULE_FAMILY)
            .build(),
    );
    const SPECS: &[Spec] = &[Spec::Chars(5)];
    for width in [800, 6] {
        let mut w = slots_window(&fonts, width, 1.0, SPECS, "+12%", false);
        {
            let engine = w.phases.text().expect("text");
            let face = engine.numeric(w.numeric).expect("the table landed");
            let mut out = [GlyphPlace::default(); 8];
            assert!(face.place(b"0", 14.0, &mut out).is_none(), "no 0");
            assert!(face.place(b"+123%", 14.0, &mut out).is_some(), "+123%");
        }
        let at = format!("in a {width} pt parent");
        // `Some(0)`: the value, whose outline-less figures draw no glyph;
        // `None`: the mark.
        assert_eq!(w.drawn(w.specs[0]), Some(0), "+12% {at}: its value");
        w.show("+123%");
        assert_eq!(w.drawn(w.specs[0]), None, "+123% {at}: the mark");
        w.show("1234");
        assert_eq!(w.drawn(w.specs[0]), Some(0), "1234 {at}: its value");
        assert_eq!(w.phases.recheck_paint(), []);
    }
}

/// An app's own value drawn by `LabelSlot::paint_text` (one call) fits as
/// KUI's own values do: by count, then by width, else the mark. In a slot
/// of 5, `+12%` draws; `+123%`, five characters but wider than the slot,
/// draws the mark, and so does `+12345%`, too long; in a wide parent and a
/// squeezed one.
#[test]
fn an_apps_own_value_fits_its_slot_in_one_call() {
    for width in [800, 6] {
        let mut w = slots_window(&library(), width, 1.0, &[], "", false);
        let at = format!("in a {width} pt parent");
        assert_eq!(w.drawn(w.pct), Some(4), "+12% {at}");
        for (pct, drawn) in [(123, None), (12_345, None), (-9, Some(3)), (99, Some(4))] {
            w.write(|s, marks| {
                let _ = s.pct.set(marks, Pct(pct));
            });
            assert_eq!(w.drawn(w.pct), drawn, "{pct}% {at}");
        }
        assert_eq!(w.phases.recheck_paint(), []);
    }
}

/// A label stretched wider than its slot fits a value to its box: the box is
/// part of the slot's room. `+123%` (45 px at 14 pt and 1x), wider than a
/// slot of 5 (40 px), draws whole in a label 800 points wide.
#[test]
fn a_stretched_box_is_part_of_the_room() {
    const SPECS: &[Spec] = &[Spec::Chars(5)];
    let mut w = slots_window(&library(), 800, 1.0, SPECS, "+123%", true);
    assert_eq!(w.width(w.specs[0]), 800.0, "stretched");
    assert_eq!(w.verdicts(), [Some(5)], "+123% in a stretched slot of 5");
    assert_eq!(w.phases.recheck_paint(), []);
}

/// `fixed_like` sets the count to the template's length and the glyph
/// reserve with it; a later `fixed_chars` clears the template.
#[test]
fn fixed_chars_after_fixed_like_clears_the_template() {
    let style = DeclaredStyles::new().declare(&TextStyle::default());
    let like = Label::text("1", style).fixed_like("+0.00%");
    assert_eq!(
        (like.fixed_chars, like.template, like.reserve_glyphs),
        (6, "+0.00%", 6)
    );
    let chars = like.fixed_chars(5);
    assert_eq!((chars.fixed_chars, chars.template), (5, ""));
}

/// A template is ASCII: a `Num` holds its text.
#[test]
#[should_panic(expected = "a slot's template is ASCII")]
fn a_template_that_is_not_ascii_panics() {
    let style = DeclaredStyles::new().declare(&TextStyle::default());
    let _ = Label::text("1", style).fixed_like("€0.00");
}

kui_core::state! {
    struct Fresh {
        text: Local<Text>,
        /// The label's slot: `fixed_like("00.0%")`, else `fixed_chars(5)`.
        like: Local<bool>,
    }
}

/// One slotted label, its slot read from [`Fresh`]; the reference `####`.
#[derive(PartialEq)]
struct FreshView {
    st: StateId<Fresh>,
    numeric: StyleId,
}

impl Component for FreshView {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let (st, n) = (self.st, self.numeric);
        let like = *rd.local(&rd.state(st).like);
        let label = Label::of(Fresh::text(st), n);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(if like {
                label.fixed_like("00.0%")
            } else {
                label.fixed_chars(5)
            });
            ui.add(
                Label::text(Text::from("####"), n)
                    .ink(Token::Warning)
                    .fixed_chars(4),
            );
        });
    }
}

/// The room a label keeps from its Measure is the one its last Measure
/// reserved, never an older, wider one: `12.5%` (41 px at 14 pt and 1x) in
/// a slot of 5 in a 6 pt parent, in three steps, each drawing the value
/// with a wider room and then the mark with the 40 px one. (i) Drawn before
/// its table lands, the zeros are shaped (42 px) and the value fits by
/// count; the landing measures again, to the placed zeros. (ii) At 2x the
/// slot is 42 pt (84 px) and the value (84 px) fits; back at 1x it does not.
/// (iii) Rebound to `fixed_like("00.0%")` (41 px) it fits; rebound to
/// `fixed_chars(5)` it does not. The table's worker is held on a barrier
/// until the first frame ran, on a font library of this test's own.
#[test]
fn a_kept_room_is_the_last_measures() {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let barrier = Arc::new(Barrier::new(2));
    kui_text::testing::hold_numeric_proof(&fonts, Some(Arc::clone(&barrier)));
    let (cfg, numeric, _) = config_on(Arc::clone(&fonts));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(6, 400, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Fresh {
            text: cx.local(Text::from("12.5%")),
            like: cx.local(false),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(FreshView { st, numeric }));
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
    let label = nodes_of::<LabelBody<Lens<Fresh, Local<Text>>>>(&phases)[0];
    let mark = nodes_of::<LabelBody<Text>>(&phases)[0];
    // `Some(n)`: the value's `n` glyphs; `None`: the mark.
    let drawn = |phases: &Phases| {
        let reference = keyed_glyphs(phases, mark);
        let drawn = keyed_glyphs(phases, label);
        (drawn != reference).then_some(drawn.len())
    };
    let mut verdicts = vec![("shaped", drawn(&phases))];
    barrier.wait();
    kui_text::testing::hold_numeric_proof(&fonts, None);
    wait_for_numeric_on(&fonts, &mut phases, numeric);
    let _ = step(&mut phases, &mut delta);
    verdicts.push(("landed", drawn(&phases)));
    phases.set_viewport(12, 800, 2.0);
    let _ = step(&mut phases, &mut delta);
    verdicts.push(("2x", drawn(&phases)));
    phases.set_viewport(6, 400, 1.0);
    let _ = step(&mut phases, &mut delta);
    verdicts.push(("1x again", drawn(&phases)));
    for (like, what) in [
        (true, "fixed_like(\"00.0%\")"),
        (false, "fixed_chars(5) again"),
    ] {
        phases.lease().update(st, |f, marks| {
            let _ = f.like.set(marks, like);
        });
        let _ = step(&mut phases, &mut delta);
        verdicts.push((what, drawn(&phases)));
    }
    assert_eq!(
        verdicts,
        [
            ("shaped", Some(5)),
            ("landed", None),
            ("2x", Some(5)),
            ("1x again", None),
            ("fixed_like(\"00.0%\")", Some(5)),
            ("fixed_chars(5) again", None),
        ]
    );
    assert_eq!(phases.recheck_paint(), []);
}

/// A slot change is a props change: the slotted labels measure again (to
/// the new slot's width), and their ticks then run Paint alone again.
#[test]
fn a_slot_change_measures_again() {
    let mut w = window(8);
    let before = w.phases.rect(w.slotted).expect("mounted")[2];
    let v = w.write(|q, marks| {
        q.slot.set(marks, 6);
    });
    assert_eq!(v.lane(BUILD), 1);
    assert!(
        v.lane(MEASURE) >= 5,
        "the five slotted labels: {:?}",
        lanes(v)
    );
    let after = w.phases.rect(w.slotted).expect("mounted")[2];
    assert!(after < before, "six figures are narrower than eight");
    let v = w.write(|q, marks| {
        q.slotted.set(marks, fx(12_346, 2));
    });
    assert_eq!(lanes(v), [0, 0, 0, 1]);
}

/// Each row label reads its own element: a row's tick repaints that
/// label alone (and the picked label when it names the same row).
#[test]
fn a_label_of_an_element_repaints_on_its_cell_only() {
    let mut w = window(8);
    let srcs = [
        w.src(|q| q.rows[0].src()),
        w.src(|q| q.rows[1].src()),
        w.src(|q| q.rows[2].src()),
    ];
    for (i, &node) in w.rows.iter().enumerate() {
        assert_eq!(w.phases.reads(node, PAINT).collect::<Vec<_>>(), [srcs[i]]);
    }
    assert_eq!(
        w.phases.reads(w.picked, PAINT).collect::<Vec<_>>(),
        [srcs[1]]
    );
    let v = w.write(|q, marks| {
        q.rows[0].set(marks, fx(101, 2));
    });
    assert_eq!(lanes(v), [0, 0, 0, 1], "row 0's label alone");
    let v = w.write(|q, marks| {
        q.rows[1].set(marks, fx(201, 2));
    });
    assert_eq!(lanes(v), [0, 0, 0, 2], "row 1's label and the picked one");
}

/// A reconcile rebinds a `LensAt` only when it names another element: a
/// Build that names the same row leaves the label alone, and one that names
/// another row re-runs its Paint, which then reads that row.
#[test]
fn a_reconcile_rebinds_a_lens_at_only_on_a_change() {
    let mut w = window(8);
    let v = w.write(|q, marks| {
        q.epoch.set(marks, 1);
    });
    assert_eq!(lanes(v), [1, 0, 0, 0], "the same lenses: nothing rebinds");
    let v = w.write(|q, marks| {
        q.pick.set(marks, 2);
    });
    assert_eq!(
        (v.lane(BUILD), v.lane(PAINT)),
        (1, 1),
        "the picked label rebinds"
    );
    let src = w.src(|q| q.rows[2].src());
    assert_eq!(w.phases.reads(w.picked, PAINT).collect::<Vec<_>>(), [src]);
}

kui_core::state! {
    struct Form {
        fields: [FieldState; 2],
    }
}

#[inline(never)]
fn field(form: &Form, at: u32) -> &FieldState {
    &form.fields[at as usize]
}

#[inline(never)]
fn field_mut(form: &mut Form, at: u32) -> &mut FieldState {
    &mut form.fields[at as usize]
}

/// The other element: a `get_mut` that breaks `LensAtMut::new`'s rule.
#[cfg(debug_assertions)]
#[inline(never)]
fn other_field_mut(form: &mut Form, at: u32) -> &mut FieldState {
    &mut form.fields[1 - at as usize]
}

#[derive(PartialEq)]
struct FormView {
    lens: LensAtMut<Form, FieldState>,
    line: StyleId,
}

impl Component for FormView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.add(TextField::of(self.lens.with_at(0), self.line));
            ui.add(TextField::of(self.lens.with_at(1), self.line));
        });
    }
}

/// Two text fields, each bound to one element of an array of field states
/// through a `LensAtMut`: each reads and writes its own element (a debug
/// build stops when two mounted fields share one state, so the placement
/// writes reached two elements), and a write through the source repaints
/// the field showing it.
#[test]
fn a_text_field_writes_through_a_lens_at_mut() {
    let (mut phases, st, lens, mut delta) = form_window(field_mut);

    let second = lens.with_at(1);
    let applied = second
        .update(&mut phases.lease(), |f, marks| f.set_text(marks, "AAPL"))
        .expect("the state");
    assert!(applied.text);
    let v = step(&mut phases, &mut delta);
    assert!(v.lane(PAINT) >= 1, "the second field repaints");
    let lease = phases.lease();
    assert_eq!(
        FieldSource::get(&second, &lease)
            .expect("the state")
            .text(&lease),
        "AAPL"
    );
    assert_eq!(
        FieldSource::get(&lens, &lease)
            .expect("the state")
            .text(&lease),
        ""
    );
    let form = lease.state(st).expect("inserted");
    assert_eq!(form.fields[1].text(&lease), "AAPL");
    assert_eq!(form.fields[0].text(&lease), "");
}

/// [`FormView`] mounted on a `Form` through `field` and `get_mut`, after its
/// first frame.
fn form_window(
    get_mut: fn(&mut Form, u32) -> &mut FieldState,
) -> (
    Phases,
    StateId<Form>,
    LensAtMut<Form, FieldState>,
    FrameDelta,
) {
    let (cfg, _, line) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 300, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Form {
            fields: [FieldState::new(cx), FieldState::new(cx)],
        });
        (themes, st)
    };
    let lens = LensAtMut::new(st, field, get_mut, 0);
    let mut phases = unrooted.root(themes.root(FormView { lens, line }));
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
    (phases, st, lens, delta)
}

/// A `LensAtMut` whose `get` and `get_mut` reach two elements stops a debug
/// build when its text field mounts: the field would show one element and
/// edit the other. (Each element is still claimed once, so the two-fields
/// check alone does not stop it.)
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a LensAtMut's get and get_mut reach two elements at 0")]
fn a_lens_at_mut_whose_halves_disagree_stops_a_debug_mount() {
    let _ = form_window(other_field_mut);
}

/// The form's first field, read.
#[cfg(debug_assertions)]
#[inline(never)]
fn first(form: &Form) -> &FieldState {
    &form.fields[0]
}

/// The form's second field, written: beside [`first`], a `get_mut` that
/// breaks `Lens::new`'s rule.
#[cfg(debug_assertions)]
#[inline(never)]
fn second_mut(form: &mut Form) -> &mut FieldState {
    &mut form.fields[1]
}

/// A text field bound to a field of a `Form` through a `Lens`.
#[cfg(debug_assertions)]
#[derive(PartialEq)]
struct LensView {
    lens: Lens<Form, FieldState>,
    line: StyleId,
}

#[cfg(debug_assertions)]
impl Component for LensView {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(TextField::of(self.lens, self.line));
    }
}

/// A `Lens` whose `get` and `get_mut` reach two fields stops a debug build
/// when its text field mounts, as a `LensAtMut`'s does: the field would
/// show one and edit the other. (Only one text field mounts, so the
/// two-mounts check cannot be what stops it.)
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "a Lens's get and get_mut reach two fields")]
fn a_lens_whose_halves_disagree_stops_a_debug_mount() {
    let (cfg, _, line) = config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 300, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Form {
            fields: [FieldState::new(cx), FieldState::new(cx)],
        });
        (themes, st)
    };
    let lens = Lens::new(st, first, second_mut);
    let mut phases = unrooted.root(themes.root(LensView { lens, line }));
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);
}
