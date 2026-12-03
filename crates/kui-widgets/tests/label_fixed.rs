//! Fixed slots and element lenses in the widgets: `Label::fixed_chars` (a
//! live figure reads in Paint only, and a value too long for its slot draws
//! the overflow mark, whole, in a slot that holds it), a label
//! bound to one element of an array of cells (`LensAt`), and a text field
//! written through a `LensAtMut`.

use std::sync::{Arc, OnceLock};

use kui_core::cells::Local;
use kui_core::layout::Flex;
use kui_core::node::NodeId;
use kui_core::numeric::Fixed;
use kui_core::phase::{
    BUILD, Body, Config, Lens, LensAt, LensAtMut, MEASURE, Marks, PAINT, PLACE, Phases, Rd,
    StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, Paint32, SlotRef};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::{
    Component, FieldSource, FieldState, Label, LabelBody, Text, TextField, Theme, Token, Ui,
};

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
    let mut declared = DeclaredStyles::new();
    let base = TextStyle::default().font_size(14.0);
    let numeric = declared.declare(&base.numeric().single_line());
    let line = declared.declare(&base.max_lines(1).overflow(TextOverflow::Visible));
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, numeric, line)
}

/// Drain `phases` until `style`'s numeric table lands, so every frame
/// after it draws figures from the table.
fn wait_for_numeric(phases: &mut Phases, style: StyleId) {
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        &library(),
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
/// figures when it fits again. The mark was shaped at Measure: the frame
/// that first draws it shapes nothing. (The reference label shapes its
/// `####` bounded by its parent, another cache entry than the slot's
/// unbounded mark, so it does not warm the slot's.)
#[test]
fn overflow_draws_the_mark_in_warning_ink() {
    let mut w = window(6);
    let reference = glyphs(&w.phases, w.mark);
    assert_eq!(reference.len(), 4);
    let figures = glyphs(&w.phases, w.slotted);
    assert_eq!(figures.len(), 6, "123.45 fits six");
    assert_ne!(figures[0].1, reference[0].1, "figures in Text ink");

    let shapes = w.phases.text().expect("text").shape_invocations();
    let v = w.write(|q, marks| {
        q.slotted.set(marks, fx(123_456, 2));
    });
    assert_eq!(lanes(v), [0, 0, 0, 1]);
    assert_eq!(glyphs(&w.phases, w.slotted), reference, "1234.56 overflows");
    assert_eq!(
        w.phases.text().expect("text").shape_invocations(),
        shapes,
        "the mark was shaped at Measure"
    );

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
/// Measure too: every value fits until the write, so no Paint drew `##`
/// before it, and the cache holds it only because Measure put it there.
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
    let lens = LensAtMut::new(st, field, field_mut, 0);
    let mut phases = unrooted.root(themes.root(FormView { lens, line }));
    let mut delta = FrameDelta::with_capacity(CAP);
    delta.reset();
    phases.frame(true, &mut delta);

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
