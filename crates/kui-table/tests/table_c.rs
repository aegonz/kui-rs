//! Integration tests for `kui-table` MT-14 (MT-D3 §6 MT-14 tests 1–9, 12,
//! plus `set_pivot` incremental marks and folded MT-13 `ScrollPort::place`
//! `sync_at_start` fix).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, Event, Handled, Input, Key, Modifiers, NamedKey, Pending, Point,
    Stamp, Text, WheelPhase,
};
use kui_core::layout::{Align, Constraints, Size};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, EventCx, MEASURE, MeasureCx, PAINT, PLACE,
    PROPS, PaintCx, Phases, PlaceCx, Rd, StateId, TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta, QuadRec};
use kui_table::ab::wait_for_numeric;
use kui_table::{
    By, Cell, Col, Cursor, Level, ListPos, NO_KEY, Nav, NavKeys, NavOutcome, Picked, Pivot,
    PivotSide, RowHit, RowInk, RowKey, RowsBody, SelectionBody, Shown, Slot, SlotRowBody, Source,
    Table, TableAction, TableBody, TableState, Tone,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::{
    Corners, Fill, Finish, Layer, Layout, MOTIONS, Part, PartDraw, Press, Recipe,
    State as WidgetState, StateLook, Transition, paint_part,
};
use kui_widgets::theme::{ALL as ALL_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Component, Feel, Scheme, ScrollAxes, ScrollState, Theme, Token, Ui, Widget, WidgetInput,
    WidgetProps,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
    high: i64,
    amount: i64,
}

impl Product {
    const fn new(low: i64) -> Self {
        Self {
            low,
            high: low + 10,
            amount: 100,
        }
    }
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        picks: Local<Vec<Picked>>,
        hits: Local<Vec<RowHit>>,
        ancestor_keys: Local<Vec<(Key, Modifiers, bool)>>,
    }
}

#[inline(never)]
fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    let idx = (key as usize).min(state.rows.len() - 1);
    &state.rows[idx]
}

#[inline(never)]
fn shelf_cell(row: &Product, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Plain),
        2 => Cell::Num(Num::int(row.amount), Tone::Muted),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _state: &Shelf, row: &Product) -> RowInk {
    // An amount of 0 paints the row blank (only the blank-row Enter test
    // sets one).
    RowInk {
        level: if row.amount == 0 {
            Level::Blank
        } else {
            Level::Live
        },
        alert_until: None,
    }
}

fn on_pick(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), picked: Picked) {
    cx.update(st, |s, marks| {
        s.picks.edit(marks, |v| v.push(picked));
    });
}

fn on_activate(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), hit: RowHit) {
    cx.update(st, |s, marks| {
        s.hits.edit(marks, |v| v.push(hit));
    });
}

static COLS: [Col; 3] = [
    Col {
        id: 0,
        title: "LOW",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "TOP",
        chars: 8,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 2,
        title: "AMT",
        chars: 6,
        align: Align::Max,
        priority: 1,
    },
];

struct Styles {
    fonts: Arc<FontLibrary>,
    declared: DeclaredStyles,
    figures: StyleId,
    text: StyleId,
}

fn make_styles() -> Styles {
    let fonts = Arc::new(kui_text::testing::plex_sans_with(
        kui_theme_rubber::RUBBER_GLYPHS.sets(),
    ));
    let base = TextStyle::default().font_size(12.0).line_height(1.25);
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&base.numeric().single_line());
    let text = declared.declare(&base.single_line().overflow(TextOverflow::Ellipsis));
    Styles {
        fonts,
        declared,
        figures,
        text,
    }
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let nodes = phases.nodes();
    let mut found = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(node) = stack.pop() {
        if phases.body::<B>(node).is_some() {
            found.push(node);
        }
        if let Some(children) = nodes.children(node) {
            let kids: Vec<NodeId> = children.iter().collect();
            stack.extend(kids.into_iter().rev());
        }
    }
    found
}

fn segment_quads(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    let Some(write) = delta
        .segments()
        .iter()
        .find(|w| w.id.index() == node.index())
    else {
        return Vec::new();
    };
    delta
        .runs_of(write)
        .iter()
        .filter_map(|run| delta.run_records::<QuadRec>(run))
        .flatten()
        .copied()
        .collect()
}

/// Ancestor `KEYS` catcher wrapping a `Table` so declined keys can be asserted.
#[derive(Clone, Copy, PartialEq)]
struct KeyCatcher<P, A> {
    shelf: StateId<Shelf>,
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    keys: NavKeys,
    enter: bool,
    on_pick: P,
    on_activate: A,
    /// An entry field's stand-in ([`FieldSpot`]) over the table's
    /// bottom-right corner.
    field: bool,
}

impl<P, A> Widget for KeyCatcher<P, A>
where
    P: TableAction<Picked>,
    A: TableAction<RowHit>,
{
    type Body = KeyCatcherBody<P, A>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::KEYS,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 200))
        }
    }

    fn make() -> Self::Body {
        KeyCatcherBody(std::marker::PhantomData)
    }
}

struct KeyCatcherBody<P, A>(std::marker::PhantomData<fn(P, A)>);

impl<P, A> Body for KeyCatcherBody<P, A>
where
    P: TableAction<Picked>,
    A: TableAction<RowHit>,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let props = rd.widget::<KeyCatcher<P, A>>();
        let mut ui = Ui::new(cx.kids(), rd, props.look);
        ui.add(
            Table::new(&COLS, props.source, shelf_cell, shelf_ink)
                .styles(props.figures, props.text)
                .keys(props.keys)
                .enter(props.enter)
                .on_pick(props.on_pick)
                .on_activate(props.on_activate),
        );
        if props.field {
            ui.add(FieldSpot);
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let Some(child) = cx.first_child() else {
            return c.min;
        };
        let size = cx.measure(child, c);
        if let Some(field) = cx.next_sibling(child) {
            cx.measure(field, Constraints::tight(FieldSpot::SIZE));
        }
        size
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(child) = cx.first_child() {
            cx.place(child, 0.0, 0.0);
            if let Some(field) = cx.next_sibling(child) {
                let size = cx.size();
                let (x, y) = FieldSpot::at(size);
                cx.place(field, x, y);
            }
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(props) = cx.widget::<KeyCatcher<P, A>>() else {
            return Handled::No;
        };
        if let Event::Key {
            key,
            pressed,
            modifiers,
            ..
        } = *event
        {
            if pressed {
                let state = props.shelf;
                cx.update(state, |s, marks| {
                    s.ancestor_keys
                        .edit(marks, |v| v.push((key, modifiers, true)));
                });
            }
            return Handled::Yes;
        }
        Handled::No
    }
}

/// An entry field's focus flags on a 20-point square, drawing nothing: a
/// press focuses it (`CLICK_FOCUS`), and while it has the focus a primary
/// press outside it that focuses nothing else clears the focus
/// (`BLUR_OUTSIDE`).
#[derive(Clone, Copy, PartialEq)]
struct FieldSpot;

impl FieldSpot {
    const SIZE: Size = Size::new(20.0, 20.0);

    /// Its corner in a parent of `size`: the bottom-right.
    fn at(size: Size) -> (f32, f32) {
        (
            size.width - Self::SIZE.width,
            size.height - Self::SIZE.height,
        )
    }
}

struct FieldSpotBody;

impl Body for FieldSpotBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(FieldSpot::SIZE)
    }
}

impl Widget for FieldSpot {
    type Body = FieldSpotBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER
                | NodeFlags::FOCUSABLE
                | NodeFlags::CLICK_FOCUS
                | NodeFlags::BLUR_OUTSIDE,
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 203))
        }
    }

    fn make() -> FieldSpotBody {
        FieldSpotBody
    }
}

#[derive(PartialEq)]
struct KeyedScreen {
    shelf: StateId<Shelf>,
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    keys: NavKeys,
    enter: bool,
    on_pick: Action<Shelf, (), Picked>,
    on_activate: Action<Shelf, (), RowHit>,
    field: bool,
}

impl Component for KeyedScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(KeyCatcher {
            shelf: self.shelf,
            source: self.source,
            figures: self.figures,
            text: self.text,
            keys: self.keys,
            enter: self.enter,
            on_pick: self.on_pick,
            on_activate: self.on_activate,
            field: self.field,
        });
    }
}

fn mount_keyed(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    keys: NavKeys,
    enter: bool,
    theme: &Theme,
) -> (Phases, StateId<Shelf>, Source<Shelf, Product>, FrameDelta) {
    mount_keyed_by(
        total_keys, slots, initial, viewport, keys, enter, theme, false,
    )
}

/// [`mount_keyed`], with an entry field's stand-in ([`FieldSpot`]) over
/// the table's bottom-right corner when `field`.
#[allow(clippy::too_many_arguments)]
fn mount_keyed_by(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    keys: NavKeys,
    enter: bool,
    theme: &Theme,
    field: bool,
) -> (Phases, StateId<Shelf>, Source<Shelf, Product>, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 128,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(viewport.0, viewport.1, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, slots, 20.0),
            rows: (0..total_keys as i64)
                .map(|i| cx.local(Product::new(1_000 + i * 5)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            ancestor_keys: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            let init: Vec<Slot> = initial.into_iter().collect();
            s.table.set_rows(marks, init);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(KeyedScreen {
        shelf: st,
        source,
        figures: styles.figures,
        text: styles.text,
        keys,
        enter,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        field,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, st, source, delta)
}

fn send_key(
    phases: &mut Phases,
    key: Key,
    pressed: bool,
    repeat: bool,
    modifiers: Modifiers,
    at: Instant,
) {
    let mut pending = Pending::new();
    pending.push(Input::Key {
        key,
        code: None,
        pressed,
        repeat,
        modifiers,
        text: Text::EMPTY,
        command: None,
        stamp: Stamp::at(at),
    });
    phases.dispatch(&mut pending, at);
}

fn click_point(phases: &mut Phases, pt: Point, at: Instant) {
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: pt,
        stamp: Stamp::at(at),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(at),
    });
    phases.dispatch(&mut pending, at);
    pending.push(Input::Up {
        button: PointerButton::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(at + Duration::from_millis(5)),
    });
    phases.dispatch(&mut pending, at + Duration::from_millis(5));
}

/// The slot body of the tables these tests mount.
type SlotBody =
    SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>;

/// The rows body of the tables these tests mount.
type RowsAt = RowsBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>;

fn press_enter(phases: &mut Phases, at: Instant) {
    send_key(
        phases,
        Key::Named(NamedKey::Enter),
        true,
        false,
        Modifiers::NONE,
        at,
    );
    send_key(
        phases,
        Key::Named(NamedKey::Enter),
        false,
        false,
        Modifiers::NONE,
        at + Duration::from_millis(4),
    );
}

fn set_amount(phases: &mut Phases, st: StateId<Shelf>, key: RowKey, amount: i64) {
    let mut lease = phases.lease();
    lease.update(st, move |s, marks| {
        let row = &mut s.rows[key as usize];
        let next = Product {
            amount,
            ..*row.current()
        };
        row.set(marks, next);
    });
}

/// `Enter` on a selected row whose slot last painted [`Level::Blank`] is
/// refused, as a pointer press on a blank row is; once the row paints live
/// again `Enter` activates it (positive control).
#[test]
fn enter_on_a_row_painted_blank_does_not_activate() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        true,
        &kui_widgets::probe::THEME,
    );
    let t0 = Instant::now();
    click_point(&mut phases, Point::new(50.0, 50.0), t0); // selects key 1, focuses
    delta.reset();
    phases.frame(false, &mut delta);

    set_amount(&mut phases, st, 1, 0);
    delta.reset();
    phases.frame(false, &mut delta);
    let blank = nodes_of::<SlotBody>(&phases)
        .into_iter()
        .filter(|&n| {
            phases
                .body::<SlotBody>(n)
                .is_some_and(|b| b.last_level() == Level::Blank)
        })
        .count();
    assert_eq!(blank, 1, "the selected row's slot paints blank");

    press_enter(&mut phases, t0 + Duration::from_millis(100));
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.cursor(&lease).key, Some(1));
        assert!(
            shelf.hits.get(&lease).is_empty(),
            "Enter on a row painted blank must not activate"
        );
    }

    set_amount(&mut phases, st, 1, 100);
    delta.reset();
    phases.frame(false, &mut delta);
    let enter_t = t0 + Duration::from_millis(200);
    press_enter(&mut phases, enter_t);
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    let hits = shelf.hits.get(&lease);
    assert_eq!(hits.len(), 1, "Enter on the live row activates it");
    assert_eq!((hits[0].key, hits[0].stamp), (1, Stamp::at(enter_t)));
}

/// `Enter` fires only for the row its slot last painted: after a
/// `set_rows` moves the cursor's row into a slot that has not painted it
/// `Enter` binds the row its slot last painted: after a row leaves and comes
/// back into a slot that painted another row in between, and before that slot
/// paints it again, `Enter` on it fires nothing; once it painted, `Enter`
/// activates it. (Slots are keyed, W6a-1: a reorder alone moves a row's slot
/// with it, so only a slot that took another key can show a stale row.)
#[test]
fn enter_before_a_rekeyed_slot_paints_fires_nothing() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        true,
        &kui_widgets::probe::THEME,
    );
    let t0 = Instant::now();
    click_point(&mut phases, Point::new(50.0, 50.0), t0); // selects key 1 in slot 1
    delta.reset();
    phases.frame(false, &mut delta);

    // Key 1 leaves; key 11 takes its free slot and paints there.
    phases.lease().update(st, |s, marks| {
        let rows = [0, 11, 2, 3, 4, 5, 6, 7, 8, 9].map(Slot::row);
        s.table.set_rows(marks, rows);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    // Key 1 comes back into slot 1, which last painted key 11; no frame yet.
    phases.lease().update(st, |s, marks| {
        let rows = [1, 0, 2, 3, 4, 5, 6, 7, 8, 9].map(Slot::row);
        s.table.set_rows(marks, rows);
    });
    press_enter(&mut phases, t0 + Duration::from_millis(100));
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.slot_of(&lease, 1), Some(1));
        assert_eq!(shelf.table.cursor(&lease).key, Some(1));
        assert!(
            shelf.hits.get(&lease).is_empty(),
            "Enter before the re-keyed slot paints must not activate"
        );
    }

    delta.reset();
    phases.frame(false, &mut delta);
    let enter_t = t0 + Duration::from_millis(200);
    press_enter(&mut phases, enter_t);
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    let hits = shelf.hits.get(&lease);
    assert_eq!(hits.len(), 1, "Enter once the row painted activates it");
    assert_eq!((hits[0].key, hits[0].stamp), (1, Stamp::at(enter_t)));
}

/// A press binds the row on glass: after a `set_rows` that moves rows and
/// before a frame, a double click at a spot selects, picks and activates the
/// row the user saw there (it is still in the order); after the frame the
/// same double click does all three for the row now drawn there.
/// (Before W6a-1 this test asserted the reverse, that the press bound
/// nothing: a slot was a position then, so the row in the pressed slot had
/// changed under the pointer. Slots are keyed now, so the pressed slot still
/// holds the row on glass, and binding it is what the user pressed.)
#[test]
fn a_press_before_a_moved_row_paints_binds_the_row_on_glass() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        true,
        &kui_widgets::probe::THEME,
    );
    let t0 = Instant::now();
    // Key 1 moves to the top and key 0 under it; no frame yet, so the glass
    // still shows key 0 at the top.
    phases.lease().update(st, |s, marks| {
        let rows = [1, 0, 2, 3, 4, 5, 6, 7, 8, 9].map(Slot::row);
        s.table.set_rows(marks, rows);
    });
    let top = Point::new(50.0, 30.0);
    click_point(&mut phases, top, t0);
    click_point(&mut phases, top, t0 + Duration::from_millis(100));
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.slot_of(&lease, 1), Some(1));
        assert_eq!(
            shelf.table.cursor(&lease).key,
            Some(0),
            "a press before the frame selects the row on glass"
        );
        assert_eq!(shelf.picks.get(&lease).len(), 1);
        let hits = shelf.hits.get(&lease);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, 0);
    }

    delta.reset();
    phases.frame(false, &mut delta);
    let t1 = t0 + Duration::from_secs(1);
    click_point(&mut phases, top, t1);
    click_point(&mut phases, top, t1 + Duration::from_millis(100));
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    assert_eq!(shelf.table.cursor(&lease).key, Some(1));
    assert_eq!(shelf.picks.get(&lease).len(), 2);
    let hits = shelf.hits.get(&lease);
    assert_eq!(
        hits.len(),
        2,
        "the double click once the row painted activates it"
    );
    assert_eq!(hits[1].key, 1);
}

/// `End` reveals the last row at the scroll's end, and rows appended after it
/// do not move the table: the reveal stores no offset past the end, and
/// `set_rows` keeps the top row's key.
#[test]
fn end_then_appends_keep_the_top_row() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        32,
        24,
        (0..20_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<SlotBody>(&phases);
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(0), 0), Shown::Yes(0));
        assert_eq!(
            s.table.nav(marks, Nav::End),
            NavOutcome::Moved(Cursor {
                key: Some(19),
                band: 0
            })
        );
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 10);
    for n in 21..=23_u32 {
        phases.lease().update(st, |s, marks| {
            s.table.set_rows(marks, (0..n).map(Slot::row));
        });
        delta.reset();
        phases.frame(false, &mut delta);
        assert_eq!(
            top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
            10,
            "append to {n} rows must keep key 10 at the top"
        );
    }
}

/// A reveal after a `set_rows` in the same update reads the rows as written,
/// not as the port last placed them:
/// 10 rows fill the viewport, then one update grows them to 30 and selects
/// key 25, which lands with its full 2-row margin below (top slot 18), not
/// flush with the old extent's clamp (top slot 16).
#[test]
fn a_reveal_after_set_rows_in_one_update_reads_the_new_rows() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        32,
        32,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<SlotBody>(&phases);
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 0);
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..30_u32).map(Slot::row));
        assert_eq!(s.table.select(marks, Some(25), 0), Shown::Yes(25));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 18);
}

/// A release build does not stop on a duplicated key: a step onto a later
/// copy of the cursor's key resolves to the cursor's own slot, so it is an
/// `Edge`, not a `Moved` that leaves the cursor where it was.
/// Positive control: the same step onto another key moves.
#[cfg(not(debug_assertions))]
#[test]
fn a_step_onto_a_later_copy_of_the_cursor_key_is_an_edge() {
    let (mut phases, st, _, _) = mount_keyed(
        16,
        8,
        [0, 0, 1].map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(0), 0), Shown::Yes(0));
        assert_eq!(s.table.nav(marks, Nav::Down), NavOutcome::Edge);
        s.table.set_rows(marks, [0, 2, 1].map(Slot::row));
        assert_eq!(
            s.table.nav(marks, Nav::Down),
            NavOutcome::Moved(Cursor {
                key: Some(2),
                band: 0
            })
        );
    });
}

/// A pointer selection does not reveal: a click on the last visible row
/// leaves the offset where it was, so a double click there activates the row
/// it pressed. Positive control: `select` of that row from code reveals it
/// with the 2-row margin.
#[test]
fn a_double_click_on_an_edge_row_activates_it_without_scrolling() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        64,
        (0..64_u32).map(Slot::row),
        (400, 220), // head 20 + scroll viewport 200 (10 visible rows)
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);
    let t0 = Instant::now();
    let edge = Point::new(50.0, 20.0 + 9.0 * 20.0 + 10.0); // slot 9, the last visible
    click_point(&mut phases, edge, t0);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        0,
        "a click on the edge row must not scroll"
    );
    click_point(&mut phases, edge, t0 + Duration::from_millis(120));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 0);
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.cursor(&lease).key, Some(9));
        let hits = shelf.hits.get(&lease);
        assert_eq!(
            hits.len(),
            1,
            "the double click activates the row it pressed"
        );
        assert_eq!(hits[0].key, 9);
    }

    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(9), 0), Shown::Yes(9));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        2,
        "select from code reveals the edge row with the 2-row margin"
    );
}

/// MT-14 test 1: a focused arrow runs 0 B/M/P and one Paint, the selection
/// node's (a slot draws no look until the ladder lands, so it reads none),
/// plus 2 Props (port + scrollbar) only when it scrolls.
#[test]
fn focused_arrow_repaints_only_the_selection_node_with_zero_bmp() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        48,
        (0..48_u32).map(Slot::row),
        (400, 220), // head 20 + scroll viewport 200 (10 visible rows)
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let table_node = nodes_of::<
        TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases)[0];
    let sel_node = nodes_of::<SelectionBody<Shelf>>(&phases)[0];
    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);
    assert_eq!(slot_nodes.len(), 48);

    // Focus table and select slot 2 (key 2) so moving Down -> slot 3 stays in view (0 Props).
    phases.lease().focus(Some(table_node));
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(2), 0), Shown::Yes(2));
    });
    delta.reset();
    phases.frame(false, &mut delta);

    let t0 = Instant::now();
    let before = phases.visits();
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        true,
        false,
        Modifiers::NONE,
        t0,
    );
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        false,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(5),
    );
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        (
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PROPS),
            v.lane(PAINT)
        ),
        (0, 0, 0, 0, 1),
        "in-view focused arrow must run 0 B/M/P/Props and strictly 1 Paint (Selection)"
    );
    let painted: Vec<u32> = delta.segments().iter().map(|w| w.id.index()).collect();
    assert_eq!(
        painted,
        vec![sel_node.index()],
        "Selection must emit its moved rect segment"
    );

    // Jump to slot 10 (already scrolled past 0 so Head does not paint on crossing 0).
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(10), 0), Shown::Yes(10));
    });
    delta.reset();
    phases.frame(false, &mut delta);

    // Move Down from slot 10 -> 11: triggers margin-2 reveal scroll!
    let before = phases.visits();
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        true,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(20),
    );
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        false,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(25),
    );
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        (
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PROPS),
            v.lane(PAINT)
        ),
        (0, 0, 0, 2, 1),
        "scrolling focused arrow must run 0 B/M/P, 2 Props (port+bar), and strictly 1 Paint"
    );
}

/// The selection paints from the position its slot shows: a row inserted
/// above the selected key moves the key's row one down in the same slot,
/// and the selection repaints one row down with it.
#[test]
fn a_row_inserted_above_moves_the_selection_with_its_key() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        48,
        (0..40_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let sel_node = nodes_of::<SelectionBody<Shelf>>(&phases)[0];
    let rects = |delta: &FrameDelta| -> Vec<[f32; 4]> {
        segment_quads(delta, sel_node)
            .iter()
            .map(|q| q.rect)
            .collect()
    };
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(5), 0), Shown::Yes(5));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let before = rects(&delta);
    assert!(!before.is_empty(), "the selection paints row 5");
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(
            marks,
            std::iter::once(Slot::row(60)).chain((0..40_u32).map(Slot::row)),
        );
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let shifted: Vec<[f32; 4]> = before
        .iter()
        .map(|r| [r[0], r[1] + 20.0, r[2], r[3] + 20.0])
        .collect();
    assert_eq!(rects(&delta), shifted, "one row down, with its key");
}

/// The position of the row at the viewport's top (under a `head_h` head),
/// through a hit test of the last frame. Slots are keyed (W6a-1), so the
/// slot hit is mapped to the position it was placed at.
fn top_visible_slot(
    phases: &mut Phases,
    st: StateId<Shelf>,
    slot_nodes: &[NodeId],
    head_h: f32,
) -> usize {
    let hit = phases
        .hit(Point::new(50.0, head_h + 10.0))
        .expect("top of viewport must hit a SlotRow");
    let slot = slot_nodes
        .iter()
        .position(|&n| n == hit)
        .expect("top hit must be a mounted SlotRow");
    slot_position(phases, st, slot).expect("a hit slot is placed")
}

/// The position of the row at the viewport's top (head 20), if a row is
/// there.
fn top_row(phases: &mut Phases, st: StateId<Shelf>, slot_nodes: &[NodeId]) -> Option<usize> {
    let hit = phases.hit(Point::new(50.0, 30.0))?;
    let slot = slot_nodes.iter().position(|&n| n == hit)?;
    slot_position(phases, st, slot)
}

/// The position slot `slot` shows, `None` for a free slot.
fn slot_position(phases: &mut Phases, st: StateId<Shelf>, slot: usize) -> Option<usize> {
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    let p = t.slot_pos(&lease, u16::try_from(slot).ok()?)?;
    usize::try_from(p).ok()
}

/// Each slot's oracle index: the position it shows, or, for a free slot,
/// one of the indices past `count` (each once, in slot order), whose
/// expected look is the empty one.
fn slot_idx(phases: &mut Phases, st: StateId<Shelf>, count: usize) -> Vec<u16> {
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    let mut free = u16::try_from(count).expect("count");
    (0..t.slots_len())
        .map(|s| match t.slot_pos(&lease, s) {
            Some(p) => u16::try_from(p).expect("pos"),
            None => {
                free += 1;
                free - 1
            }
        })
        .collect()
}

/// The slot showing position `pos`, `None` when none does.
fn slot_showing(phases: &mut Phases, st: StateId<Shelf>, pos: usize) -> Option<u16> {
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    (0..t.slots_len()).find(|&s| t.slot_pos(&lease, s).is_some_and(|p| p as usize == pos))
}

/// Each slot's (row cell, look cell) revision.
fn revisions(phases: &mut Phases, st: StateId<Shelf>, cap: u16) -> Vec<(u32, u32)> {
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    (0..cap)
        .map(|i| t.revisions_of(&lease, i).expect("slot"))
        .collect()
}

/// The slots whose row cell, and whose look cell, were marked since `before`.
fn marked_since(
    phases: &mut Phases,
    st: StateId<Shelf>,
    before: &[(u32, u32)],
) -> (Vec<u16>, Vec<u16>) {
    let cap = u16::try_from(before.len()).expect("cap");
    let now = revisions(phases, st, cap);
    let changed = |pick: fn(&(u32, u32)) -> u32| -> Vec<u16> {
        (0..cap)
            .filter(|&i| pick(&now[usize::from(i)]) != pick(&before[usize::from(i)]))
            .collect()
    };
    (changed(|r| r.0), changed(|r| r.1))
}

/// MT-14 test 2: walking `Down` through 64 rows keeps the selected slot 2 rows
/// inside the viewport except at the ends; data ticks never move the offset.
#[test]
fn walk_down_64_rows_keeps_margin_two_and_ticks_never_scroll() {
    let (mut phases, st, source, mut delta) = mount_keyed(
        64,
        64,
        (0..64_u32).map(Slot::row),
        (400, 220), // head 20 + scroll viewport 200 (10 visible rows, margin = 2 rows)
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);
    let vp_rows = 10_usize;

    // First Down with no selection picks slot 0 (first visible).
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Down),
        NavOutcome::Moved(Cursor {
            key: Some(0),
            band: 0
        })
    );
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 0);

    for expected_slot in 1..64_usize {
        let out = source.nav(&mut phases.lease(), Nav::Down);
        assert_eq!(
            out,
            NavOutcome::Moved(Cursor {
                key: Some(u32::try_from(expected_slot).unwrap()),
                band: 0,
            })
        );
        delta.reset();
        phases.frame(false, &mut delta);

        let top = top_visible_slot(&mut phases, st, &slot_nodes, 20.0);
        let bottom_last = top + vp_rows - 1;
        assert!(
            (top..=bottom_last).contains(&expected_slot),
            "slot {expected_slot} must be visible inside [{top}..={bottom_last}]"
        );
        // Away from bottom end (slots <= 61), 2-row bottom margin holds!
        if expected_slot <= 61 {
            assert!(
                expected_slot + 2 <= bottom_last,
                "slot {expected_slot} violated 2-row bottom margin (top={top}, bottom_last={bottom_last})"
            );
        }
        // Once scrolled past 0, 2-row top margin holds!
        if top > 0 && expected_slot >= 2 {
            assert!(
                expected_slot >= top + 2,
                "slot {expected_slot} violated 2-row top margin (top={top})"
            );
        }
    }
    // At bottom end: top visible slot is 64 - 10 = 54, and Down returns Edge.
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 54);
    assert_eq!(source.nav(&mut phases.lease(), Nav::Down), NavOutcome::Edge);

    // Data ticks across all 64 rows must NEVER change the scroll offset!
    phases.lease().update(st, |s, marks| {
        for cell in &mut s.rows {
            cell.edit(marks, |r| r.low += 5);
        }
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        54,
        "data ticks must never scroll"
    );

    // Walking back Up keeps 2-row top margin until reaching slots 0..=1.
    for expected_slot in (0..63_usize).rev() {
        assert_eq!(
            source.nav(&mut phases.lease(), Nav::Up),
            NavOutcome::Moved(Cursor {
                key: Some(u32::try_from(expected_slot).unwrap()),
                band: 0,
            })
        );
        delta.reset();
        phases.frame(false, &mut delta);
        let top = top_visible_slot(&mut phases, st, &slot_nodes, 20.0);
        if expected_slot >= 2 {
            assert!(
                expected_slot >= top + 2,
                "walking Up to slot {expected_slot} violated 2-row top margin (top={top})"
            );
        }
    }
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 0);
    assert_eq!(source.nav(&mut phases.lease(), Nav::Up), NavOutcome::Edge);
}

/// The slot at the top on the first frame of a 64-slot table of 20-point
/// rows under a 10-row port, after `writes` run before that frame on rows
/// 0..64 (70 in all).
fn first_frame_top_after(
    writes: impl FnOnce(&mut TableState, &mut kui_core::phase::Marks),
) -> usize {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 128,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 220, 1.0); // head 20 + scroll 200 (10 rows)
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 64, 20.0),
            rows: (0..80_i64)
                .map(|i| cx.local(Product::new(1_000 + i)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            ancestor_keys: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..64_u32).map(Slot::row));
            writes(&mut s.table, marks);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(KeyedScreen {
        shelf: st,
        source,
        figures: styles.figures,
        text: styles.text,
        keys: NavKeys::ARROWS,
        enter: false,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        field: false,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);
    top_visible_slot(&mut phases, st, &slot_nodes, 20.0)
}

/// Rows 0..64 with `first` inserted above them, cut to the 64 slots.
fn inserted_above(first: &[u32]) -> impl Iterator<Item = Slot> {
    first.iter().copied().chain(0..64).take(64).map(Slot::row)
}

/// A reveal made before the first frame follows its key through the
/// `set_rows` written before that frame, and is dropped with it. Key 40 at
/// a 2-row margin puts slot `key's slot - 7` at the top.
#[test]
fn a_reveal_before_the_first_frame_follows_its_key_through_set_rows() {
    // Control: nothing moves key 40, so slot 33 is at the top.
    let top = first_frame_top_after(|t, marks| {
        assert_eq!(t.select(marks, Some(40), 0), Shown::Yes(40));
    });
    assert_eq!(top, 33, "control: the reveal of slot 40");

    // Three rows inserted above move key 40 to slot 43.
    let top = first_frame_top_after(|t, marks| {
        assert_eq!(t.select(marks, Some(40), 0), Shown::Yes(40));
        t.set_rows(marks, inserted_above(&[70, 71, 72]));
    });
    assert_eq!(top, 36, "select: the reveal follows key 40 to slot 43");

    // Twice: 3 rows, then 2 more, put key 40 in slot 45.
    let top = first_frame_top_after(|t, marks| {
        assert_eq!(t.select(marks, Some(40), 0), Shown::Yes(40));
        t.set_rows(marks, inserted_above(&[70, 71, 72]));
        t.set_rows(marks, inserted_above(&[73, 74, 70, 71, 72]));
    });
    assert_eq!(top, 38, "select: the reveal follows key 40 to slot 45");

    // `reveal` (in either band) follows its key as `select` does.
    let top = first_frame_top_after(|t, marks| {
        assert_eq!(t.reveal(marks, 40), Shown::Yes(40));
        t.set_rows(marks, inserted_above(&[70, 71, 72]));
    });
    assert_eq!(top, 36, "reveal: the reveal follows key 40 to slot 43");

    // Key 40 leaves the rows: the reveal is dropped, and the top stays.
    let top = first_frame_top_after(|t, marks| {
        assert_eq!(t.select(marks, Some(40), 0), Shown::Yes(40));
        t.set_rows(marks, (0..40_u32).chain(41..64).map(Slot::row));
    });
    assert_eq!(top, 0, "the reveal is dropped with its key");
}

/// MT-14 test 3: an inbox/state apply moves the selection (highlight + reveal
/// in that frame); a `select` before the first frame reveals on the first
/// frame; the insert anchor works with a stored offset past the maximum.
#[test]
fn inbox_apply_and_pre_mount_select_reveal_and_oversized_offset_anchor() {
    // (a) Pre-mount `select` before the first frame reveals slot 40 on frame 1!
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 128,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 220, 1.0); // head 20 + scroll 200 (10 rows)
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 64, 20.0),
            rows: (0..80_i64)
                .map(|i| cx.local(Product::new(1_000 + i)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            ancestor_keys: cx.local(Vec::new()),
        });
        // Apply before first frame: install 64 rows and select key 40!
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..64_u32).map(Slot::row));
            assert_eq!(s.table.select(marks, Some(40), 0), Shown::Yes(40));
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(KeyedScreen {
        shelf: st,
        source,
        figures: styles.figures,
        text: styles.text,
        keys: NavKeys::ARROWS,
        enter: false,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        field: false,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);

    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);
    let sel_node = nodes_of::<SelectionBody<Shelf>>(&phases)[0];
    // Slot 40 revealed with margin 2 on first frame: top = 40 + 1 + 2 - 10 = 33!
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        33,
        "pre-mount select(40) must reveal slot 40 with 2-row margin on the first frame"
    );
    delta.reset();
    phases.replay(&mut delta);
    assert!(
        !segment_quads(&delta, sel_node).is_empty(),
        "Selection must highlight slot 40 on first frame"
    );

    // (b) Inbox-style apply selects key 5 in one update: highlight + reveal in that single frame!
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(5), 0), Shown::Yes(5));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        3,
        "apply select(5) must reveal slot 5 with 2-row top margin (top=3) in that frame"
    );
    assert!(
        delta
            .segments()
            .iter()
            .any(|w| w.id.index() == sel_node.index()),
        "Selection must paint in the apply's frame"
    );

    // (c) Stored offset past maximum: select slot 63 (offset = 1080+), then
    // shrink to 20 rows (max = 200 < stored 1080, clamped on glass to top = 10),
    // then insert 3 new rows above (70, 71, 72) — anchor must clamp stored_y
    // to 200 and shift by +3*20 = 260, keeping old slot 10 (key 10) at top!
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(63), 0), Shown::Yes(63));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..20_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    // Clamped on glass to top visible slot = 20 - 10 = 10 (key 10).
    assert_eq!(top_visible_slot(&mut phases, st, &slot_nodes, 20.0), 10);
    // Insert 3 rows above (70, 71, 72): key 10 moves from slot 10 to slot 13!
    phases.lease().update(st, |s, marks| {
        let mut next: Vec<Slot> = vec![Slot::row(70), Slot::row(71), Slot::row(72)];
        next.extend((0..20_u32).map(Slot::row));
        s.table.set_rows(marks, next);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
        13,
        "anchor must work with stored offset past max, pinning key 10 at slot 13"
    );
}

/// MT-14 test 4: property test over random sequences of `set_rows` (insert
/// above, remove above, reorder, resize, two-band rungs), `select`, `nav`,
/// and `set_pivot` against a from-scratch oracle with its own `nav`. Also
/// verifies `set_rows` never changes `cursor`, that no row cell is written
/// outside `set_rows`, and that the other writers mark exactly the looks
/// they change.
#[test]
#[allow(clippy::too_many_lines)]
fn oracle_property_test_over_random_set_rows_select_nav_set_pivot() {
    const CAP: u16 = 16;
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        CAP,
        (0..8_u32).map(Slot::row),
        (400, 120), // head 20 + viewport 100 (5 rows)
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<
        SlotRowBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases);

    #[derive(Clone)]
    struct Oracle {
        slots: Vec<Slot>, // len == count <= CAP
        cursor: Cursor,
        pivot: Pivot,
    }

    impl Oracle {
        fn find_in_band(&self, key: Option<RowKey>, band: u8) -> Option<u16> {
            let k = key.filter(|&k| k != NO_KEY)?;
            let b = usize::from(band);
            if b >= 2 {
                return None;
            }
            self.slots
                .iter()
                .position(|s| s.keys[b] == k)
                .map(|i| u16::try_from(i).unwrap())
        }

        fn find_any(&self, key: RowKey) -> Option<u16> {
            if key == NO_KEY {
                return None;
            }
            self.slots
                .iter()
                .position(|s| s.keys[0] == key || s.keys[1] == key)
                .map(|i| u16::try_from(i).unwrap())
        }

        fn expected_pivot_at(&self) -> u16 {
            let count = u16::try_from(self.slots.len()).unwrap();
            match self.pivot {
                Pivot::None => u16::MAX,
                Pivot::Above(k) => self.find_any(k).unwrap_or(u16::MAX),
                Pivot::End => {
                    if count > 0 {
                        count
                    } else {
                        u16::MAX
                    }
                }
            }
        }

        fn expected_look(&self, idx: u16) -> (Option<u8>, PivotSide, bool, bool) {
            let count = u16::try_from(self.slots.len()).unwrap();
            let sel = if self.find_in_band(self.cursor.key, self.cursor.band) == Some(idx) {
                Some(self.cursor.band)
            } else {
                None
            };
            let p = self.expected_pivot_at();
            let (side, above, below) = if idx >= count || p == u16::MAX {
                (PivotSide::None, false, false)
            } else if p == count {
                (PivotSide::Above, false, idx + 1 == count)
            } else if idx < p {
                (PivotSide::Above, false, false)
            } else {
                (PivotSide::Below, idx == p, false)
            };
            (sel, side, above, below)
        }

        /// The selected slot and band, as the selection node draws them.
        fn sel_rect(&self) -> Option<(u16, u8)> {
            self.find_in_band(self.cursor.key, self.cursor.band)
                .map(|slot| (slot, self.cursor.band))
        }

        /// Where `nav(verb)` must go (MT-D3 §3.6), from the slots alone:
        /// `first_vis` is the first fully visible slot, `page` the page step.
        fn nav(&self, verb: Nav, first_vis: usize, page: i32) -> NavOutcome {
            let n = self.slots.len();
            if n == 0 {
                return NavOutcome::Empty;
            }
            let moved = |key: RowKey, band: usize| {
                NavOutcome::Moved(Cursor {
                    key: Some(key),
                    band: u8::try_from(band).unwrap(),
                })
            };
            let Some(key) = self.cursor.key else {
                let pref = usize::from(self.cursor.band.min(1));
                let first = first_vis.min(n - 1);
                return (first..n)
                    .chain(0..first)
                    .find_map(|i| {
                        let keys = self.slots[i].keys;
                        [pref, 1 - pref]
                            .into_iter()
                            .find(|&b| keys[b] != NO_KEY)
                            .map(|b| (keys[b], b))
                    })
                    .map_or(NavOutcome::Empty, |(k, b)| moved(k, b));
            };
            let Some(cur) = self.find_in_band(Some(key), self.cursor.band) else {
                return NavOutcome::Lost;
            };
            let b = usize::from(self.cursor.band);
            let cur = usize::from(cur);
            let keyed: Vec<usize> = (0..n)
                .filter(|&i| self.slots[i].keys[b] != NO_KEY)
                .collect();
            let pos = keyed.iter().position(|&i| i == cur).unwrap();
            let to_slot = |to: usize| (to != pos).then(|| (self.slots[keyed[to]].keys[b], b));
            let target = match verb {
                Nav::Left => (b == 1)
                    .then(|| self.slots[cur].keys[0])
                    .filter(|&k| k != NO_KEY)
                    .map(|k| (k, 0)),
                Nav::Right => (b == 0)
                    .then(|| self.slots[cur].keys[1])
                    .filter(|&k| k != NO_KEY)
                    .map(|k| (k, 1)),
                Nav::Home => to_slot(0),
                Nav::End => to_slot(keyed.len() - 1),
                Nav::Up | Nav::Down | Nav::By(_) | Nav::PageUp | Nav::PageDown => {
                    let step = match verb {
                        Nav::Up => -1,
                        Nav::Down => 1,
                        Nav::By(d) => i32::from(d),
                        Nav::PageUp => -page,
                        _ => page,
                    };
                    let last = i32::try_from(keyed.len() - 1).unwrap();
                    let to = (i32::try_from(pos).unwrap() + step).clamp(0, last);
                    to_slot(usize::try_from(to).unwrap())
                }
            };
            target.map_or(NavOutcome::Edge, |(k, band)| moved(k, band))
        }

        /// A cursor or pivot writer ran 0 B/M/P, marked no row cell and
        /// exactly the looks whose expected value changed, ran the port's and
        /// its bar's 2 Props exactly when the top row moved (`rows_at_top`,
        /// before and after), and repainted the selection node once if its
        /// rect moved plus the head once if the offset left or reached 0; a
        /// slot reads no look, so none repaints. `reveals` says the writer
        /// reveals the cursor (`select`, `nav`; not `set_pivot`).
        #[allow(clippy::too_many_arguments)]
        fn check_writes(
            &self,
            phases: &mut Phases,
            st: StateId<Shelf>,
            step: usize,
            old_looks: &[(Option<u8>, PivotSide, bool, bool)],
            revs: &[(u32, u32)],
            prev_rect: Option<(u16, u8)>,
            rows_at_top: (Option<usize>, Option<usize>),
            reveals: bool,
            lanes: [u64; 5],
        ) {
            let [build, measure, place, props, paint] = lanes;
            assert_eq!((build, measure, place), (0, 0, 0), "step {step}: B/M/P ran");
            let (rows, looks) = marked_since(phases, st, revs);
            assert!(
                rows.is_empty(),
                "step {step}: row cells written outside set_rows: {rows:?}"
            );
            // The oracle is positional and slots are keyed (W6a-1): map
            // each slot to the position it shows (a writer moves none).
            let idx = slot_idx(phases, st, self.slots.len());
            let mut changed: Vec<u16> = (0..CAP)
                .filter(|&s| {
                    let i = idx[usize::from(s)];
                    old_looks[usize::from(i)] != self.expected_look(i)
                })
                .collect();
            changed.sort_unstable();
            assert_eq!(
                looks, changed,
                "step {step}: marked looks differ from changed looks"
            );
            let (before, after) = rows_at_top;
            if !self.slots.is_empty() {
                assert!(
                    before.is_some() && after.is_some(),
                    "step {step}: no slot at the viewport's top ({before:?} -> {after:?})"
                );
            }
            // A moved top row runs the port's and its bar's Props, and only
            // a moved one: a reveal at the end stores no offset past it, so
            // revealing either of the last 2 rows writes nothing new.
            let scrolled = 2 * u64::from(before != after);
            if reveals {
                assert_eq!(
                    props, scrolled,
                    "step {step}: {props} Props for a top row {before:?} -> {after:?}"
                );
            } else {
                assert_eq!(
                    (props, before),
                    (0, after),
                    "step {step}: a writer that does not reveal scrolled"
                );
            }
            let moved = u64::from(prev_rect != self.sel_rect());
            let head = u64::from((before == Some(0)) != (after == Some(0)));
            assert_eq!(
                paint,
                moved + head,
                "step {step}: Paints for a selection move of {moved}, head edge {head}"
            );
        }

        fn verify(&self, phases: &mut Phases, st: StateId<Shelf>, step: usize) {
            let lease = phases.lease();
            let t = &lease.state(st).expect("shelf").table;
            assert_eq!(
                t.cursor(&lease),
                self.cursor,
                "step {step}: cursor mismatch"
            );
            assert_eq!(
                usize::try_from(t.count(&lease)).expect("count"),
                self.slots.len(),
                "step {step}: count mismatch"
            );
            let want = match self.expected_pivot_at() {
                u16::MAX => u32::MAX,
                at => u32::from(at),
            };
            assert_eq!(t.pivot_at(&lease), want, "step {step}: pivot_at mismatch");
            let idx = slot_idx(phases, st, self.slots.len());
            let lease = phases.lease();
            let t = &lease.state(st).expect("shelf").table;
            for slot in 0..CAP {
                let look = t.look_of(&lease, slot).expect("look");
                let actual = (
                    look.selected_band(),
                    look.pivot_side(),
                    look.pivot_above(),
                    look.pivot_below(),
                );
                let expected = self.expected_look(idx[usize::from(slot)]);
                assert_eq!(
                    actual, expected,
                    "step {step}, slot {slot}: SlotLook mismatch (actual={actual:?}, expected={expected:?})"
                );
            }
            for (i, s) in self.slots.iter().enumerate() {
                for k in s.keys {
                    if k != NO_KEY {
                        let at = t.slot_of(&lease, k).and_then(|s| t.slot_pos(&lease, s));
                        assert_eq!(
                            at,
                            Some(u32::try_from(i).unwrap()),
                            "step {step}: slot_of({k}) mismatch"
                        );
                    }
                }
            }
        }
    }

    let mut oracle = Oracle {
        slots: (0..8_u32).map(Slot::row).collect(),
        cursor: Cursor::default(),
        pivot: Pivot::None,
    };
    oracle.verify(&mut phases, st, 0);

    // Deterministic xorshift64 PRNG.
    let mut seed = 0x5EED_CAFE_1414_0001_u64;
    let mut next_u64 = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    let verbs = [
        Nav::Up,
        Nav::Down,
        Nav::By(3),
        Nav::By(-2),
        Nav::PageUp,
        Nav::PageDown,
        Nav::Home,
        Nav::End,
        Nav::Left,
        Nav::Right,
    ];

    for step in 1..=320_usize {
        let op = next_u64() % 10;
        match op {
            0..=3 => {
                // `set_rows`: insert above, remove above, reorder, or rebuild with two-band rungs.
                let sub = next_u64() % 4;
                let mut rows = oracle.slots.clone();
                match sub {
                    0 => {
                        // Insert 1..=3 fresh keys above.
                        let ins = (next_u64() % 3 + 1) as usize;
                        let mut used = [false; 64];
                        for s in &rows {
                            for k in s.keys {
                                if k < 64 {
                                    used[k as usize] = true;
                                }
                            }
                        }
                        let mut fresh = Vec::new();
                        for (k, &u) in used.iter().enumerate() {
                            if !u && fresh.len() < ins {
                                fresh.push(Slot::row(u32::try_from(k).unwrap()));
                            }
                        }
                        fresh.extend(rows);
                        fresh.truncate(usize::from(CAP));
                        rows = fresh;
                    }
                    1 => {
                        // Remove 1..=3 rows from top.
                        let rem = ((next_u64() % 3) as usize + 1).min(rows.len());
                        rows.drain(..rem);
                    }
                    2 => {
                        // Reorder existing rows via Fisher-Yates shuffle.
                        for i in (1..rows.len()).rev() {
                            let j = (next_u64() as usize) % (i + 1);
                            rows.swap(i, j);
                        }
                    }
                    _ => {
                        // Fresh two-band rungs with sparse missing keys (keys 0..32 left, 32..64 right).
                        let len = (next_u64() % u64::from(CAP + 1)) as usize;
                        let mut next = Vec::with_capacity(len);
                        for i in 0..len {
                            let l = if (next_u64() % 4) == 0 {
                                NO_KEY
                            } else {
                                u32::try_from(i).unwrap()
                            };
                            let r = if (next_u64() % 3) == 0 {
                                NO_KEY
                            } else {
                                u32::try_from(32 + i).unwrap()
                            };
                            next.push(Slot::rung(l, r, Cell::Empty));
                        }
                        rows = next;
                    }
                }
                // The draw of a row total the table no longer takes, kept so
                // the seeded sequence stays the same.
                let _ = next_u64();
                phases.lease().update(st, |s, marks| {
                    s.table.set_rows(marks, rows.iter().copied());
                });
                delta.reset();
                phases.frame(false, &mut delta);

                oracle.slots = rows;
                // `set_rows` never moves the cursor: this arm leaves the
                // oracle's as is, and `verify` compares the table's with it.
                // If pivot key left the rows, pivot clears to None.
                if let Pivot::Above(pk) = oracle.pivot
                    && oracle.find_any(pk).is_none()
                {
                    oracle.pivot = Pivot::None;
                }
            }
            4..=5 => {
                // `select`: the same cursor, an existing key, an absent key,
                // or None.
                let (key, band) = match next_u64() % 4 {
                    0 => (oracle.cursor.key, oracle.cursor.band),
                    1 => {
                        if oracle.slots.is_empty() {
                            (None, 0)
                        } else {
                            let idx = (next_u64() as usize) % oracle.slots.len();
                            let b = (next_u64() % 2) as u8;
                            let k = oracle.slots[idx].keys[usize::from(b)];
                            (if k == NO_KEY { None } else { Some(k) }, b)
                        }
                    }
                    2 => (Some(55 + (next_u64() % 8) as u32), (next_u64() % 2) as u8),
                    _ => (None, 0),
                };
                let old_looks: Vec<_> = (0..CAP).map(|i| oracle.expected_look(i)).collect();
                let prev_rect = oracle.sel_rect();
                let revs = revisions(&mut phases, st, CAP);
                let top_before = top_row(&mut phases, st, &slot_nodes);
                let before = phases.visits();
                let mut shown = Shown::No;
                phases.lease().update(st, |s, marks| {
                    shown = s.table.select(marks, key, band);
                });
                delta.reset();
                phases.frame(false, &mut delta);
                let v = phases.visits().since(before);

                oracle.cursor = Cursor {
                    key: key.filter(|&k| k != NO_KEY),
                    band,
                };
                let next_slot = oracle
                    .find_in_band(oracle.cursor.key, oracle.cursor.band)
                    .and_then(|p| slot_showing(&mut phases, st, usize::from(p)));
                assert_eq!(
                    shown,
                    next_slot.map_or(Shown::No, Shown::Yes),
                    "step {step}: select Shown mismatch"
                );
                let lanes = [BUILD, MEASURE, PLACE, PROPS, PAINT].map(|l| v.lane(l));
                let rows_at_top = (top_before, top_row(&mut phases, st, &slot_nodes));
                oracle.check_writes(
                    &mut phases,
                    st,
                    step,
                    &old_looks,
                    &revs,
                    prev_rect,
                    rows_at_top,
                    true,
                    lanes,
                );
            }
            6..=7 => {
                // `nav` with a random verb, against the oracle's own `nav`.
                let verb = verbs[(next_u64() as usize) % verbs.len()];
                let first_vis = if oracle.cursor.key.is_none() && !oracle.slots.is_empty() {
                    top_visible_slot(&mut phases, st, &slot_nodes, 20.0)
                } else {
                    0
                };
                // 5 visible rows: a page is 4.
                let expected = oracle.nav(verb, first_vis, 4);
                let old_looks: Vec<_> = (0..CAP).map(|i| oracle.expected_look(i)).collect();
                let prev_rect = oracle.sel_rect();
                let revs = revisions(&mut phases, st, CAP);
                let top_before = top_row(&mut phases, st, &slot_nodes);
                let before = phases.visits();
                let mut out = NavOutcome::Empty;
                phases.lease().update(st, |s, marks| {
                    out = s.table.nav(marks, verb);
                });
                delta.reset();
                phases.frame(false, &mut delta);
                let v = phases.visits().since(before);

                assert_eq!(
                    out, expected,
                    "step {step}: nav({verb:?}) differs from the oracle"
                );
                if let NavOutcome::Moved(c) = out {
                    oracle.cursor = c;
                }
                let lanes = [BUILD, MEASURE, PLACE, PROPS, PAINT].map(|l| v.lane(l));
                let rows_at_top = (top_before, top_row(&mut phases, st, &slot_nodes));
                oracle.check_writes(
                    &mut phases,
                    st,
                    step,
                    &old_looks,
                    &revs,
                    prev_rect,
                    rows_at_top,
                    true,
                    lanes,
                );
            }
            _ => {
                // `set_pivot`: None, End, Above(shown key), or Above(unshown key).
                let pivot = match next_u64() % 4 {
                    0 => Pivot::None,
                    1 => Pivot::End,
                    2 => {
                        let any_key = oracle
                            .slots
                            .iter()
                            .flat_map(|s| s.keys)
                            .find(|&k| k != NO_KEY);
                        any_key.map_or(Pivot::None, Pivot::Above)
                    }
                    _ => Pivot::Above(60),
                };
                let old_looks: Vec<_> = (0..CAP).map(|i| oracle.expected_look(i)).collect();
                let prev_rect = oracle.sel_rect();
                let revs = revisions(&mut phases, st, CAP);
                let top_before = top_row(&mut phases, st, &slot_nodes);
                let before = phases.visits();
                phases.lease().update(st, |s, marks| {
                    s.table.set_pivot(marks, pivot);
                });
                delta.reset();
                phases.frame(false, &mut delta);
                let v = phases.visits().since(before);

                oracle.pivot = match pivot {
                    Pivot::Above(k) if oracle.find_any(k).is_none() => Pivot::None,
                    other => other,
                };
                let lanes = [BUILD, MEASURE, PLACE, PROPS, PAINT].map(|l| v.lane(l));
                let rows_at_top = (top_before, top_row(&mut phases, st, &slot_nodes));
                oracle.check_writes(
                    &mut phases,
                    st,
                    step,
                    &old_looks,
                    &revs,
                    prev_rect,
                    rows_at_top,
                    false,
                    lanes,
                );
            }
        }
        oracle.verify(&mut phases, st, step);
    }
}

/// MT-14 test 5: navigation verbs — `Edge` at both ends, `Lost` with cursor
/// unchanged, no selection selects first fully visible row, missing band keys
/// are skipped, `Left`/`Right` flip band or return `Edge`, `Empty` at 0 rows.
#[test]
#[allow(clippy::too_many_lines)]
fn nav_verbs_edge_lost_first_visible_and_skip_missing_band_keys() {
    // Two-band rungs with sparse missing keys:
    // slot 0: (10, NO_KEY)
    // slot 1: (NO_KEY, 21)
    // slot 2: (12, 22)
    // slot 3: (NO_KEY, NO_KEY)
    // slot 4: (14, 24)
    // slot 5: (15, NO_KEY)
    let rungs = [
        Slot::rung(10, NO_KEY, Cell::Empty),
        Slot::rung(NO_KEY, 21, Cell::Empty),
        Slot::rung(12, 22, Cell::Empty),
        Slot::rung(NO_KEY, NO_KEY, Cell::Empty),
        Slot::rung(14, 24, Cell::Empty),
        Slot::rung(15, NO_KEY, Cell::Empty),
    ];
    let (mut phases, st, source, mut delta) = mount_keyed(
        32,
        8,
        rungs,
        (400, 100), // head 20 + scroll viewport 80 (4 rows -> PageStep = max(1, 4 - 1) = 3)
        NavKeys::ARROWS | NavKeys::PAGE | NavKeys::HOME_END | NavKeys::SIDE,
        false,
        &kui_widgets::probe::THEME,
    );

    // No selection yet: any verb picks first visible slot with a key (slot 0, key 10, band 0).
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Down),
        NavOutcome::Moved(Cursor {
            key: Some(10),
            band: 0
        })
    );
    // Up at top edge -> Edge.
    assert_eq!(source.nav(&mut phases.lease(), Nav::Up), NavOutcome::Edge);
    assert_eq!(source.nav(&mut phases.lease(), Nav::Home), NavOutcome::Edge);
    // Right on slot 0 where band 1 is NO_KEY -> Edge!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Right),
        NavOutcome::Edge
    );
    assert_eq!(source.nav(&mut phases.lease(), Nav::Left), NavOutcome::Edge);

    // Down skips slot 1 (band 0 == NO_KEY) and lands on slot 2 (key 12)!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Down),
        NavOutcome::Moved(Cursor {
            key: Some(12),
            band: 0
        })
    );
    // Down skips slot 3 (NO_KEY) and lands on slot 4 (key 14)!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Down),
        NavOutcome::Moved(Cursor {
            key: Some(14),
            band: 0
        })
    );
    // Right on slot 4 flips to band 1 (key 24) on the same slot!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Right),
        NavOutcome::Moved(Cursor {
            key: Some(24),
            band: 1
        })
    );
    // Down in band 1: slot 5 has NO_KEY in band 1 -> Edge!
    assert_eq!(source.nav(&mut phases.lease(), Nav::Down), NavOutcome::Edge);
    // Up in band 1 skips slot 3 -> lands on slot 2 (key 22), then slot 1 (key 21)!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Up),
        NavOutcome::Moved(Cursor {
            key: Some(22),
            band: 1
        })
    );
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Home),
        NavOutcome::Moved(Cursor {
            key: Some(21),
            band: 1
        })
    );
    assert_eq!(source.nav(&mut phases.lease(), Nav::Up), NavOutcome::Edge);
    // End in band 1 jumps to slot 4 (key 24)!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::End),
        NavOutcome::Moved(Cursor {
            key: Some(24),
            band: 1
        })
    );
    // Left flips back to band 0 (key 14).
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Left),
        NavOutcome::Moved(Cursor {
            key: Some(14),
            band: 0
        })
    );
    // PageUp from slot 4 in band 0 moves up to slot 0 (stops at end).
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::PageUp),
        NavOutcome::Moved(Cursor {
            key: Some(10),
            band: 0
        })
    );
    // By(2) from slot 0 in band 0 skips missing slot 1 & 3: 10 -> 12 -> 14!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::By(2)),
        NavOutcome::Moved(Cursor {
            key: Some(14),
            band: 0
        })
    );

    // Lost: select unshown key 99 -> `nav` returns `Lost` and leaves cursor unchanged!
    assert_eq!(source.select(&mut phases.lease(), Some(99), 0), Shown::No);
    assert_eq!(source.nav(&mut phases.lease(), Nav::Down), NavOutcome::Lost);
    {
        let lease = phases.lease();
        assert_eq!(
            lease.state(st).expect("shelf").table.cursor(&lease),
            Cursor {
                key: Some(99),
                band: 0
            },
            "Lost must leave cursor unchanged"
        );
    }

    // Scroll down with no selection: nav picks first FULLY visible slot!
    assert_eq!(
        source.select(&mut phases.lease(), Some(15), 0),
        Shown::Yes(5)
    );
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(source.select(&mut phases.lease(), None, 0), Shown::No);
    delta.reset();
    phases.frame(false, &mut delta);
    // Scrolled to bottom of 6 rows in 4-row viewport -> slots 2..=5 visible; first visible in band 0 is slot 2 (key 12)!
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Up),
        NavOutcome::Moved(Cursor {
            key: Some(12),
            band: 0
        })
    );

    // Empty table: nav returns Empty!
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, std::iter::empty());
    });
    assert_eq!(
        source.nav(&mut phases.lease(), Nav::Down),
        NavOutcome::Empty
    );
}

/// The opted-in Page, Home/End and Side keys reach the table as key events: on
/// a focused ladder with every group opted in, `PageDown`, `PageUp`, `End`,
/// `Home`, `ArrowRight` and `ArrowLeft` each move the cursor (a page is the
/// viewport's rows less one) and reveal it, fire one keyboard `on_pick`, and
/// none reaches the ancestor `KEYS` node.
#[test]
fn opted_in_page_home_end_and_side_keys_move_the_cursor() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        32,
        (0..30_u32).map(|i| Slot::rung(2 * i, 2 * i + 1, Cell::Empty)),
        (400, 220), // head 20 + 10 rows: a page is 9 rows
        NavKeys::ARROWS | NavKeys::PAGE | NavKeys::HOME_END | NavKeys::SIDE,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot_nodes = nodes_of::<SlotBody>(&phases);
    let t0 = Instant::now();
    click_point(&mut phases, Point::new(50.0, 30.0), t0); // focuses, selects key 0
    delta.reset();
    phases.frame(false, &mut delta);

    let steps = [
        (NamedKey::PageDown, (18, 0), 2), // slot 9 with its 2-row margin
        (NamedKey::PageUp, (0, 0), 0),
        (NamedKey::End, (58, 0), 20),
        (NamedKey::Home, (0, 0), 0),
        (NamedKey::ArrowRight, (1, 1), 0),
        (NamedKey::ArrowLeft, (0, 0), 0),
    ];
    for (i, &(key, (want_key, want_band), top)) in steps.iter().enumerate() {
        let at = t0 + Duration::from_millis(100 + 20 * u64::try_from(i).unwrap());
        send_key(
            &mut phases,
            Key::Named(key),
            true,
            false,
            Modifiers::NONE,
            at,
        );
        send_key(
            &mut phases,
            Key::Named(key),
            false,
            false,
            Modifiers::NONE,
            at + Duration::from_millis(4),
        );
        {
            let lease = phases.lease();
            let shelf = lease.state(st).expect("shelf");
            assert_eq!(
                shelf.table.cursor(&lease),
                Cursor {
                    key: Some(want_key),
                    band: want_band
                },
                "{key:?} must move the cursor"
            );
        }
        delta.reset();
        phases.frame(false, &mut delta);
        assert_eq!(
            top_visible_slot(&mut phases, st, &slot_nodes, 20.0),
            top,
            "top slot after {key:?}"
        );
    }
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    assert!(
        shelf.ancestor_keys.get(&lease).is_empty(),
        "opted-in keys must not bubble"
    );
    let picks = shelf.picks.get(&lease);
    let by: Vec<By> = picks.iter().map(|p| p.by).collect();
    assert_eq!(
        by,
        [
            By::Pointer,
            By::Key,
            By::Key,
            By::Key,
            By::Key,
            By::Key,
            By::Key
        ],
        "one on_pick per move"
    );
}

/// A key from a focus inside a row is the table's: its cursor moves, and the
/// scroll the rows are in does not take the key on its way up.
#[test]
fn a_key_from_inside_a_row_moves_the_cursor() {
    let (mut phases, st, _, mut delta) = mount_keyed(
        64,
        32,
        (0..30_u32).map(|i| Slot::rung(2 * i, 2 * i + 1, Cell::Empty)),
        (400, 220),
        NavKeys::ARROWS | NavKeys::PAGE,
        false,
        &kui_widgets::probe::THEME,
    );
    let slot = nodes_of::<SlotBody>(&phases)[0];
    let t0 = Instant::now();
    click_point(&mut phases, Point::new(50.0, 30.0), t0); // selects key 0
    let flags = phases.nodes().node(slot).expect("mounted").flags();
    let mut lease = phases.lease();
    let focusable = flags | NodeFlags::FOCUSABLE;
    lease.set_flags(slot, focusable).expect("mounted");
    lease.focus(Some(slot));
    delta.reset();
    phases.frame(false, &mut delta);
    phases.rehover(Instant::now());
    assert_eq!(phases.focused(), Some(slot));
    for (key, want) in [(NamedKey::ArrowDown, 2), (NamedKey::PageDown, 20)] {
        let at = Instant::now();
        for pressed in [true, false] {
            send_key(
                &mut phases,
                Key::Named(key),
                pressed,
                false,
                Modifiers::NONE,
                at,
            );
        }
        delta.reset();
        phases.frame(false, &mut delta);
        let lease = phases.lease();
        let cursor = lease.state(st).expect("shelf").table.cursor(&lease);
        assert_eq!(cursor.key, Some(want), "{key:?}");
    }
}

/// MT-14 test 6: with `NavKeys::ARROWS` only, focused table takes unmodified
/// Up/Down (with repeats) while Home, End, Page, Side, letters, Space,
/// modified arrows, and Enter bubble to ancestor `KEYS` node; `.enter(true)`
/// opts Enter in; `NavKeys::NONE` is not focusable.
#[test]
#[allow(clippy::too_many_lines)]
fn nav_keys_filtering_enter_opt_in_and_none_not_focusable() {
    // (a) NavKeys::ARROWS, enter = false.
    let (mut phases, st, _, mut delta) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let table_node = nodes_of::<
        TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases)[0];
    let t0 = Instant::now();
    // Clicking a row focuses the table (since keys != NONE).
    click_point(&mut phases, Point::new(50.0, 30.0), t0);
    assert_eq!(phases.focused(), Some(table_node));
    delta.reset();
    phases.frame(false, &mut delta);

    // Unmodified ArrowDown + repeat are consumed by the table (never reach ancestor).
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        true,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(20),
    );
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        true,
        true,
        Modifiers::NONE,
        t0 + Duration::from_millis(40),
    );
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        false,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(50),
    );
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.cursor(&lease).key, Some(2));
        assert!(shelf.ancestor_keys.get(&lease).is_empty());
    }

    // Declined keys MUST reach ancestor `KEYS` node!
    let declined = [
        (Key::Named(NamedKey::Home), Modifiers::NONE),
        (Key::Named(NamedKey::End), Modifiers::NONE),
        (Key::Named(NamedKey::PageUp), Modifiers::NONE),
        (Key::Named(NamedKey::PageDown), Modifiers::NONE),
        (Key::Named(NamedKey::ArrowLeft), Modifiers::NONE),
        (Key::Named(NamedKey::ArrowRight), Modifiers::NONE),
        (Key::Character('b'), Modifiers::NONE),
        (Key::Named(NamedKey::Space), Modifiers::NONE),
        (Key::Named(NamedKey::ArrowDown), Modifiers::SHIFT),
        (Key::Named(NamedKey::ArrowUp), Modifiers::CONTROL),
        (Key::Named(NamedKey::ArrowDown), Modifiers::ALT),
        (Key::Named(NamedKey::ArrowDown), Modifiers::SUPER),
        (Key::Named(NamedKey::Enter), Modifiers::NONE),
    ];
    for (i, &(k, mods)) in declined.iter().enumerate() {
        let ts = t0 + Duration::from_millis(100 + u64::try_from(i).unwrap() * 10);
        send_key(&mut phases, k, true, false, mods, ts);
        send_key(
            &mut phases,
            k,
            false,
            false,
            mods,
            ts + Duration::from_millis(4),
        );
    }
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        let got: Vec<(Key, Modifiers)> = shelf
            .ancestor_keys
            .get(&lease)
            .iter()
            .map(|&(k, m, _)| (k, m))
            .collect();
        assert_eq!(
            got, declined,
            "every declined key must reach ancestor KEYS node"
        );
        assert_eq!(
            shelf.table.cursor(&lease).key,
            Some(2),
            "declined keys must not move table selection"
        );
        assert!(
            shelf.hits.get(&lease).is_empty(),
            "Enter with enter(false) must not activate"
        );
    }

    // (b) With `.enter(true)`, unmodified Enter activates (`RowHit`) and does NOT bubble,
    // while modified Enter still bubbles!
    let (mut phases_e, st_e, _, _) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        true,
        &kui_widgets::probe::THEME,
    );
    let table_e = nodes_of::<
        TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases_e)[0];
    click_point(&mut phases_e, Point::new(50.0, 50.0), t0); // selects slot 1 (key 1) & focuses
    assert_eq!(phases_e.focused(), Some(table_e));
    let enter_t = t0 + Duration::from_millis(50);
    send_key(
        &mut phases_e,
        Key::Named(NamedKey::Enter),
        true,
        false,
        Modifiers::NONE,
        enter_t,
    );
    send_key(
        &mut phases_e,
        Key::Named(NamedKey::Enter),
        true,
        true,
        Modifiers::NONE,
        enter_t + Duration::from_millis(10),
    );
    send_key(
        &mut phases_e,
        Key::Named(NamedKey::Enter),
        false,
        false,
        Modifiers::NONE,
        enter_t + Duration::from_millis(20),
    );
    send_key(
        &mut phases_e,
        Key::Named(NamedKey::Enter),
        true,
        false,
        Modifiers::SHIFT,
        enter_t + Duration::from_millis(30),
    );
    {
        let lease = phases_e.lease();
        let shelf = lease.state(st_e).expect("shelf");
        let hits = shelf.hits.get(&lease);
        assert_eq!(
            hits.len(),
            1,
            "unmodified Enter activates once (repeat ignored)"
        );
        assert_eq!(hits[0].key, 1);
        assert_eq!(hits[0].stamp, Stamp::at(enter_t));
        assert_eq!(
            shelf.ancestor_keys.get(&lease).as_slice(),
            &[(Key::Named(NamedKey::Enter), Modifiers::SHIFT, true)],
            "only modified Enter may bubble when enter(true)"
        );
    }

    // (c) With `NavKeys::NONE`, table is NOT focusable: click selects row but never moves focus!
    let (mut phases_n, st_n, _, _) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::NONE,
        false,
        &kui_widgets::probe::THEME,
    );
    let table_n = nodes_of::<
        TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
    >(&phases_n)[0];
    assert!(
        !phases_n
            .nodes()
            .node(table_n)
            .expect("table")
            .flags()
            .contains(NodeFlags::FOCUSABLE),
        "NavKeys::NONE must not set NodeFlags::FOCUSABLE"
    );
    click_point(&mut phases_n, Point::new(50.0, 50.0), t0);
    assert_eq!(
        phases_n.focused(),
        None,
        "clicking NavKeys::NONE table must not focus it"
    );
    assert_eq!(
        {
            let lease = phases_n.lease();
            lease.state(st_n).expect("shelf").table.cursor(&lease).key
        },
        Some(1)
    );
}

/// A keyed table takes the focus on a press (`CLICK_FOCUS`), as an entry
/// field does: a click on one of its rows moves the focus there from a
/// focused entry field (`BLUR_OUTSIDE`). A `NavKeys::NONE` table is not
/// focusable, so the same click clears the field's focus and focuses
/// nothing. Each arm first clicks the field, which takes the focus
/// (positive control).
#[test]
fn a_click_on_a_keyed_table_takes_the_focus_from_an_entry_field() {
    for (keys, takes) in [(NavKeys::ARROWS, true), (NavKeys::NONE, false)] {
        let (mut phases, _, _, _) = mount_keyed_by(
            16,
            10,
            (0..10_u32).map(Slot::row),
            (400, 220),
            keys,
            false,
            &kui_widgets::probe::THEME,
            true,
        );
        let table = nodes_of::<
            TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
        >(&phases)[0];
        let field = nodes_of::<FieldSpotBody>(&phases)[0];
        let t0 = Instant::now();
        click_point(&mut phases, Point::new(390.0, 210.0), t0);
        assert_eq!(phases.focused(), Some(field), "{keys:?}: the field");
        click_point(
            &mut phases,
            Point::new(50.0, 50.0),
            t0 + Duration::from_millis(500),
        );
        assert_eq!(
            phases.focused(),
            takes.then_some(table),
            "{keys:?}: a click on a row takes the focus only with keys"
        );
    }
}

/// MT-14 test 7: `on_pick` fires once per table-made change (pointer or
/// focused key) and never for writer calls (`TableState` or `Source`).
#[test]
fn on_pick_fires_once_per_table_change_and_never_for_writer() {
    let (mut phases, st, source, _) = mount_keyed(
        16,
        10,
        (0..10_u32).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let t0 = Instant::now();

    // Pointer click on slot 1 -> fires once with By::Pointer.
    click_point(&mut phases, Point::new(50.0, 50.0), t0);
    // Second click on same slot 1 -> no change, 0 new fires.
    click_point(
        &mut phases,
        Point::new(50.0, 50.0),
        t0 + Duration::from_millis(500),
    );
    // Focused ArrowDown -> moves 1 -> 2, fires once with By::Key.
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        true,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(600),
    );
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowDown),
        false,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(610),
    );
    // Writers (`TableState::{select, nav}` and `Source::{select, nav}`) fire `on_pick` ZERO times!
    phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(5), 0);
        let _ = s.table.nav(marks, Nav::Down);
    });
    let _ = source.select(&mut phases.lease(), Some(0), 0);
    let _ = source.nav(&mut phases.lease(), Nav::Down);
    // Focused ArrowUp at top edge (after moving to 0): Edge fires 0 picks!
    let _ = source.select(&mut phases.lease(), Some(0), 0);
    send_key(
        &mut phases,
        Key::Named(NamedKey::ArrowUp),
        true,
        false,
        Modifiers::NONE,
        t0 + Duration::from_millis(650),
    );

    let lease = phases.lease();
    let picks = lease.state(st).expect("shelf").picks.get(&lease);
    assert_eq!(
        picks.as_slice(),
        &[
            Picked {
                cursor: Cursor {
                    key: Some(1),
                    band: 0
                },
                by: By::Pointer,
            },
            Picked {
                cursor: Cursor {
                    key: Some(2),
                    band: 0
                },
                by: By::Key,
            },
        ]
    );
}

/// MT-14 test 9: `Source` lease sugar produces the exact same marks, outcomes,
/// cursor, looks, and scroll state as `TableState` writers.
#[test]
fn lease_forms_produce_identical_marks_and_results_as_writers() {
    let (mut phases_a, st_a, _, mut delta_a) = mount_keyed(
        32,
        20,
        (0..20_u32).map(Slot::row),
        (400, 140),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let (mut phases_b, st_b, source_b, mut delta_b) = mount_keyed(
        32,
        20,
        (0..20_u32).map(Slot::row),
        (400, 140),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );

    let va0 = phases_a.visits();
    let vb0 = phases_b.visits();
    let mut sa = Shown::No;
    phases_a.lease().update(st_a, |s, marks| {
        sa = s.table.select(marks, Some(12), 0);
    });
    let sb = source_b.select(&mut phases_b.lease(), Some(12), 0);
    assert_eq!(sa, sb);
    delta_a.reset();
    delta_b.reset();
    phases_a.frame(false, &mut delta_a);
    phases_b.frame(false, &mut delta_b);
    let va = phases_a.visits().since(va0);
    let vb = phases_b.visits().since(vb0);
    assert_eq!(
        (
            va.lane(BUILD),
            va.lane(MEASURE),
            va.lane(PLACE),
            va.lane(PROPS),
            va.lane(PAINT)
        ),
        (
            vb.lane(BUILD),
            vb.lane(MEASURE),
            vb.lane(PLACE),
            vb.lane(PROPS),
            vb.lane(PAINT)
        )
    );

    let va1 = phases_a.visits();
    let vb1 = phases_b.visits();
    let mut oa = NavOutcome::Empty;
    phases_a.lease().update(st_a, |s, marks| {
        oa = s.table.nav(marks, Nav::Down);
        s.table.set_pivot(marks, Pivot::Above(10));
    });
    let ob = source_b.nav(&mut phases_b.lease(), Nav::Down);
    source_b.set_pivot(&mut phases_b.lease(), Pivot::Above(10));
    assert_eq!(oa, ob);
    delta_a.reset();
    delta_b.reset();
    phases_a.frame(false, &mut delta_a);
    phases_b.frame(false, &mut delta_b);
    let va = phases_a.visits().since(va1);
    let vb = phases_b.visits().since(vb1);
    assert_eq!(
        (
            va.lane(BUILD),
            va.lane(MEASURE),
            va.lane(PLACE),
            va.lane(PROPS),
            va.lane(PAINT)
        ),
        (
            vb.lane(BUILD),
            vb.lane(MEASURE),
            vb.lane(PLACE),
            vb.lane(PROPS),
            vb.lane(PAINT)
        )
    );
    let la = phases_a.lease();
    let lb = phases_b.lease();
    let ta = &la.state(st_a).expect("a").table;
    let tb = &lb.state(st_b).expect("b").table;
    assert_eq!(ta.cursor(&la), tb.cursor(&lb));
    assert_eq!(ta.pivot_at(&la), tb.pivot_at(&lb));
    for slot in 0..20_u16 {
        assert_eq!(ta.look_of(&la, slot), tb.look_of(&lb, slot));
    }
}

/// MT-14 tests 8 & 12: `SelectionBody` draws `Part::ROW(WidgetState::Selected)`
/// byte-exact under two distinct probe feels (strict `[x0, y0, x1, y1]` rect),
/// and the selection highlight persists unchanged when the table is blurred.
#[test]
#[allow(clippy::too_many_lines)]
fn selected_look_matches_both_probe_feels_byte_exact_and_persists_on_blur() {
    static ROW_A: Recipe = Recipe {
        radius: Corners::all(2.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowHover))],
            },
            StateLook {
                border: Token::Accent,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::PressHi))],
            },
            StateLook {
                border: Token::AccentRing,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::AccentSoft))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Muted,
                layers: &[],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[],
            },
        ],
        layout: &Layout::NONE,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    };
    static ROW_B: Recipe = Recipe {
        radius: Corners::all(5.0),
        border_w: 2.0,
        seam_w: 0.0,
        states: [
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
            },
            StateLook {
                border: Token::Warning,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::WarningSoft))],
            },
            StateLook {
                border: Token::Danger,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::DangerSoft))],
            },
            StateLook {
                border: Token::Success,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::SuccessSoft))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Muted,
                layers: &[],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[],
            },
        ],
        layout: &Layout::NONE,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    };
    static FEEL_A: Feel = kui_widgets::probe::FEEL
        .derive("mt14-sel-a")
        .part(Part::ROW, &ROW_A);
    static FEEL_B: Feel = kui_widgets::probe::FEEL
        .derive("mt14-sel-b")
        .part(Part::ROW, &ROW_B);

    const SCHEME_A: Scheme = kui_widgets::probe::SCHEME;
    const SCHEME_B: Scheme = {
        let mut chrome = [Srgb::hex(0x20_24_2c); CHROME_TOKENS];
        let mut i = 0;
        while i < CHROME_TOKENS {
            chrome[i] = if ALL_TOKENS[i].is_opaque() {
                Srgb::hex(0x16_1a_22)
            } else {
                Srgb::rgba(90, 170, 220, 0.25)
            };
            i += 1;
        }
        Scheme::new("mt14-sel-b", true, chrome)
            .with(Token::Success, Srgb::hex(0x22_cc_77))
            .with(Token::SuccessSoft, Srgb::rgba(34, 204, 119, 0.22))
    };

    let quad_fields = |q: &QuadRec| {
        (
            q.rect.map(f32::to_bits),
            q.radii,
            q.fill(),
            q.border(),
            q.border_bits,
            q.aux,
            q.flags(),
        )
    };

    let expected_swatch = |theme: Theme, rect: [f32; 4]| -> Vec<QuadRec> {
        #[derive(Clone, Copy, PartialEq)]
        struct Swatch([f32; 4]);
        struct SwatchBody;
        impl Body for SwatchBody {
            fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
                cx.constraints().max
            }
            fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
                let s = rd.widget::<Swatch>();
                let recipe = s.look.recipe(rd, Part::ROW, Finish::Neutral);
                let _ = paint_part(
                    cx,
                    s.look,
                    PartDraw::new(recipe, WidgetState::Selected, s.0),
                );
            }
        }
        impl Widget for Swatch {
            type Body = SwatchBody;
            fn spec(&self) -> MountSpec {
                MountSpec::new(NodeKind::of(CatalogId::TEST, 201)).segment(SegmentSpec {
                    overlay: false,
                    root: false,
                })
            }
            fn make() -> SwatchBody {
                SwatchBody
            }
        }
        #[derive(PartialEq)]
        struct Wrap([f32; 4]);
        impl Component for Wrap {
            fn view(&self, ui: &mut Ui<'_>) {
                ui.add(Swatch(self.0));
            }
        }
        let mut u = Phases::unrooted(Config::default(), || {}, |_| {});
        u.set_viewport(400, 200, 1.0);
        let themes = theme.install(&mut u.lease());
        let mut p = u.root(themes.root(Wrap(rect)));
        let mut d = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        p.frame(true, &mut d);
        let sw = nodes_of::<SwatchBody>(&p)[0];
        segment_quads(&d, sw)
    };

    let check_theme = |theme: Theme| -> Vec<QuadRec> {
        let (mut phases, _st, source, mut delta) = mount_keyed(
            8,
            6,
            (0..6_u32).map(Slot::row),
            (400, 200),
            NavKeys::ARROWS,
            false,
            &theme,
        );
        let table_node = nodes_of::<
            TableBody<Shelf, Product, Action<Shelf, (), Picked>, Action<Shelf, (), RowHit>, ()>,
        >(&phases)[0];
        let sel_node = nodes_of::<SelectionBody<Shelf>>(&phases)[0];
        // Focus table, select slot 2 (y = [40, 60] — y0 > 0 so y1=60 != row_h=20!).
        phases.lease().focus(Some(table_node));
        assert_eq!(
            source.select(&mut phases.lease(), Some(2), 0),
            Shown::Yes(2)
        );
        delta.reset();
        phases.frame(false, &mut delta);
        let focused_quads = segment_quads(&delta, sel_node);
        let want = expected_swatch(theme, [0.0, 40.0, 400.0, 60.0]);
        assert!(!focused_quads.is_empty());
        for q in &focused_quads {
            assert!(q.rect[0] < q.rect[2] && q.rect[1] < q.rect[3]);
        }
        assert_eq!(
            focused_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            want.iter().map(quad_fields).collect::<Vec<_>>(),
            "SelectionBody quads must match Part::ROW(Selected) byte-exact"
        );

        // MT-14 test 8: blur table -> selection highlight stays byte-identical!
        phases.lease().focus(None);
        delta.reset();
        phases.frame(false, &mut delta);
        assert_eq!(phases.focused(), None);
        delta.reset();
        phases.replay(&mut delta);
        let blurred_quads = segment_quads(&delta, sel_node);
        assert_eq!(
            blurred_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            focused_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            "blurred table must keep showing the exact selection highlight"
        );
        focused_quads
    };

    let qa = check_theme(Theme::new(SCHEME_A, kui_widgets::probe::PALETTE, &FEEL_A));
    let qb = check_theme(Theme::new(SCHEME_B, kui_widgets::probe::PALETTE, &FEEL_B));
    assert_ne!(
        qa.iter().map(quad_fields).collect::<Vec<_>>(),
        qb.iter().map(quad_fields).collect::<Vec<_>>(),
        "two distinct probe feels must emit distinct Selected quads (no hardcoded literals)"
    );
}

/// Incremental pivot test: `set_pivot` marks strictly the `|b - a| + 1` looks
/// a jump changes (and no row cell), and sets `pivot_below` on the last live
/// slot for `Pivot::End`. A plain table draws no pivot, so nothing repaints.
#[test]
fn set_pivot_marks_strictly_changed_slots() {
    let (mut phases, st, source, mut delta) = mount_keyed(
        16,
        12,
        (0..12_u32).map(Slot::row),
        (400, 300),
        NavKeys::NONE,
        false,
        &kui_widgets::probe::THEME,
    );

    source.set_pivot(&mut phases.lease(), Pivot::Above(3));
    delta.reset();
    phases.frame(false, &mut delta);

    // Jump 3 -> 4 (|4 - 3| + 1 = 2 looks: 3 and 4).
    let before = phases.visits();
    let revs = revisions(&mut phases, st, 12);
    source.set_pivot(&mut phases.lease(), Pivot::Above(4));
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        (
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PROPS),
            v.lane(PAINT)
        ),
        (0, 0, 0, 0, 0)
    );
    assert_eq!(
        marked_since(&mut phases, st, &revs),
        (vec![], vec![3, 4]),
        "a jump 3 -> 4 marks the looks of slots 3 and 4 only"
    );
    {
        let lease = phases.lease();
        let t = &lease.state(st).expect("shelf").table;
        assert_eq!(t.look_of(&lease, 3).unwrap().pivot_side(), PivotSide::Above);
        assert!(!t.look_of(&lease, 3).unwrap().pivot_above());
        assert_eq!(t.look_of(&lease, 4).unwrap().pivot_side(), PivotSide::Below);
        assert!(t.look_of(&lease, 4).unwrap().pivot_above());
    }
    // Jump 4 -> 7 (|7 - 4| + 1 = 4 looks: 4, 5, 6, 7).
    let revs = revisions(&mut phases, st, 12);
    source.set_pivot(&mut phases.lease(), Pivot::Above(7));
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        marked_since(&mut phases, st, &revs),
        (vec![], vec![4, 5, 6, 7]),
        "a jump 4 -> 7 marks the looks of slots 4 to 7 only"
    );

    // Pivot::End sets edge_below on slot 11 and pivot_at == 12.
    source.set_pivot(&mut phases.lease(), Pivot::End);
    delta.reset();
    phases.frame(false, &mut delta);
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    assert_eq!(t.pivot_at(&lease), 12);
    assert!(t.look_of(&lease, 11).unwrap().pivot_below());
    assert!(!t.look_of(&lease, 10).unwrap().pivot_below());
}

/// Folded MT-13 audit polish: `ScrollPort::place` calls `sync_at_start`
/// unconditionally after applying `pending_reveal`, so a pre-mount non-zero
/// offset (`ScrollState::at(0.0, 100.0)`) paired with a pre-mount `reveal_y`
/// whose span is already visible (`next_y == cur_y`) still flips `at_start[1]`
/// to `false` on the first frame.
#[test]
fn scroll_port_sync_at_start_after_noop_pre_mount_reveal() {
    #[derive(Clone, Copy, PartialEq)]
    struct TallBox(f32);
    struct TallBoxBody;
    impl Body for TallBoxBody {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let h = rd.widget::<TallBox>().0;
            cx.constraints().constrain(Size::new(200.0, h))
        }
    }
    impl Widget for TallBox {
        type Body = TallBoxBody;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 202))
        }
        fn make() -> TallBoxBody {
            TallBoxBody
        }
    }
    #[derive(PartialEq)]
    struct ScrollOnly(StateId<ScrollState>);
    impl Component for ScrollOnly {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.scroll(self.0).vertical().show(|ui| {
                ui.add(TallBox(600.0));
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 200, 1.0);
    let (themes, scroll_id) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        // Non-zero pre-mount offset (y = 100.0) + pre-mount reveal of span [140, 160]
        // (already comfortably visible inside [100, 300] with margin 20 -> next_y == cur_y!).
        let st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 100.0));
        lease.update(st, |s, marks| {
            s.reveal_y(marks, [140.0, 160.0], 20.0);
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(ScrollOnly(scroll_id)));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    let lease = phases.lease();
    let s = lease.state(scroll_id).expect("scroll");
    assert!(
        !*s.at_start()[1].get(&lease),
        "at_start[1] must be false when pre-mount offset=100 had a no-op pending reveal_y"
    );
    assert_eq!(
        ScrollState::shown_offset(&lease, scroll_id, ScrollAxes::Vertical)[1],
        100.0
    );
}

/// The timing check's arrow holds its own asserts (0 Build, Measure and
/// Place, Props exactly when the reveal scrolls, one Paint and segment) over
/// a full walk down and back.
#[test]
fn the_timing_checks_arrow_holds_its_asserts() {
    let mut load = kui_table::ab::ArrowLoad::new(
        &kui_theme_rubber::THEME,
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        )),
    );
    for _ in 0..60 {
        assert_eq!(load.step(), 1);
    }
}

/// The timing check's shifts and step hold their own asserts (no Build or
/// Measure, Paint visits bounded): at the top a shift repaints at most 2
/// slots and keeps the top; scrolled down it keeps the top row's key at its
/// screen row (the window, which moves by whole steps, may re-key a row of
/// its overscan); a step re-keys at most 2 slots and lands on its row.
#[test]
fn the_timing_checks_shifts_and_step_hold_their_asserts() {
    let theme = &kui_theme_rubber::THEME;
    let fonts = || {
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        ))
    };
    let mut shift = kui_table::ab::ShiftLoad::new(theme, fonts());
    let mut anchored = kui_table::ab::ShiftLoad::anchored(theme, fonts());
    let mut step = kui_table::ab::StepLoad::new(theme, fonts());
    let mut paints = Vec::new();
    for _ in 0..40 {
        assert!(shift.step() <= 3, "Rows and at most 2 slots paint");
        assert!(
            anchored.step() <= 3,
            "Rows and at most 2 overscan slots paint"
        );
        paints.push(step.step());
    }
    assert!(paints.contains(&3), "some steps re-key 2 slots: {paints:?}");
}

// ---------------------------------------------------------------------------
// The key-addressed slot pool (W6a-1; design 1.5 §3.5 and §9)
// ---------------------------------------------------------------------------

/// The pool the tests below mount past: 300 rows over 24 slots in a 960 x 300
/// viewport, so 14 rows show under the 20 pt head and the window (14 visible,
/// one partial, 2 rows of overscan each side) fits the pool.
const POOL: u16 = 24;
const MANY: u32 = 300;
const HEAD_H: f32 = 20.0;
const PITCH: f32 = 20.0;

fn mount_many() -> (Phases, StateId<Shelf>, FrameDelta) {
    let (phases, st, _, delta) = mount_keyed(
        MANY as usize,
        POOL,
        (0..MANY).map(Slot::row),
        (960, 300),
        NavKeys::ARROWS | NavKeys::PAGE | NavKeys::HOME_END,
        true,
        &kui_widgets::probe::THEME,
    );
    (phases, st, delta)
}

fn wheel(phases: &mut Phases, dy: f32, at: Instant) {
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(300.0, 150.0),
        stamp: Stamp::at(at),
    });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, -dy),
        phase: WheelPhase::None,
        stamp: Stamp::at(at),
    });
    phases.dispatch(&mut pending, at);
}

fn frame(phases: &mut Phases, delta: &mut FrameDelta) {
    delta.reset();
    phases.frame(false, delta);
}

fn table_pos(phases: &mut Phases, st: StateId<Shelf>) -> ListPos {
    let lease = phases.lease();
    lease.state(st).expect("shelf").table.pos(&lease)
}

/// Every live slot: (slot, the key the key map names for it, its
/// position), read from the state, so it holds right after a write, before
/// a frame paints it. What the glass shows after a frame is
/// [`key_on_glass`]'s (the slot's last Paint) and [`check_realized`]'s.
fn live(phases: &mut Phases, st: StateId<Shelf>) -> Vec<(u16, RowKey, u32)> {
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    (0..t.slots_len())
        .filter_map(|s| {
            let pos = t.slot_pos(&lease, s)?;
            let key = (0..MANY)
                .find(|&k| t.slot_of(&lease, k) == Some(s))
                .expect("a live slot shows a key");
            Some((s, key, pos))
        })
        .collect()
}

/// The screen y of the middle of the row `r` rows below the top row at
/// `pos`.
fn row_mid(pos: ListPos, r: u32) -> f32 {
    HEAD_H - pos.within + r as f32 * PITCH + PITCH / 2.0
}

/// The key whose row the slot drawn at screen `y` painted last, through a
/// hit test of the last frame's layout: what the glass shows, not what the
/// key map says. `st` is the table's state, for a call that reads it too.
fn key_on_glass(phases: &mut Phases, _st: StateId<Shelf>, y: f32) -> Option<RowKey> {
    let hit = phases.hit(Point::new(50.0, y))?;
    let key = phases.body::<SlotBody>(hit)?.last_key();
    (key != NO_KEY).then_some(key)
}

/// Every row the viewport (`rows` rows tall) shows is realized, at its own
/// position: the key at position `p` is `p` (BC8-t).
fn assert_glass(phases: &mut Phases, st: StateId<Shelf>, rows: u32, what: &str) {
    let pos = table_pos(phases, st);
    assert_glass_at(phases, st, pos, rows, what);
}

/// [`assert_glass`] with the rows drawn from `pos` (the stored position, or
/// where a position past the end is drawn).
fn assert_glass_at(phases: &mut Phases, st: StateId<Shelf>, pos: ListPos, rows: u32, what: &str) {
    for r in 0..rows {
        let want = pos.row + r;
        let key = key_on_glass(phases, st, row_mid(pos, r));
        assert_eq!(key, Some(want), "{what}: screen row {r} shows row {want}");
    }
}

/// Test 10: a wheel and a down in one dispatch batch. The down is hit
/// against the last frame's layout, so it must act on the row the user saw
/// there, even though the wheel re-keyed that slot (BC10: a handler that
/// reads the slot's current key selects the row that entered it).
#[test]
fn click_after_wheel_same_batch() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 50.0 * PITCH, t0);
    frame(&mut phases, &mut delta);
    assert_eq!(
        table_pos(&mut phases, st),
        ListPos {
            row: 50,
            within: 0.0
        }
    );
    let at50 = ListPos {
        row: 50,
        within: 0.0,
    };
    assert_eq!(key_on_glass(&mut phases, st, row_mid(at50, 5)), Some(55));
    let at = t0 + Duration::from_millis(50);
    let pt = Point::new(50.0, row_mid(at50, 5));
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: pt,
        stamp: Stamp::at(at),
    });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, -40.0 * PITCH),
        phase: WheelPhase::None,
        stamp: Stamp::at(at),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at: pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(at),
    });
    phases.dispatch(&mut pending, at);
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    assert_eq!(t.pos(&lease).row, 90, "the wheel moved 40 rows");
    assert_eq!(t.slot_of(&lease, 55), None, "row 55 left the window");
    assert_eq!(
        t.cursor(&lease).key,
        Some(55),
        "the down selects the row on glass"
    );
}

/// Test 16: a `set_rows` that shifts every realized position by one (a row
/// inserted above a view at the top, so nothing anchors) moves the slots and
/// re-keys at most two (BC16: slot = position % pool re-keys them all).
#[test]
fn shift_moves_not_paints() {
    let (mut phases, st, mut delta) = mount_many();
    let before_live = live(&mut phases, st);
    let before = revisions(&mut phases, st, POOL);
    phases.lease().update(st, |s, marks| {
        let rows = std::iter::once(Slot::row(MANY - 1)).chain((0..MANY - 1).map(Slot::row));
        s.table.set_rows(marks, rows);
    });
    let (rows, _) = marked_since(&mut phases, st, &before);
    assert!(
        rows.len() <= 2,
        "at most the entering and the leaving slot are re-keyed, not {rows:?}"
    );
    let after = live(&mut phases, st);
    for (slot, key, pos) in &before_live {
        if let Some(&(_, k, p)) = after.iter().find(|l| l.0 == *slot)
            && k == *key
        {
            assert_eq!(p, pos + 1, "key {key} kept slot {slot}, one row down");
        }
    }
    frame(&mut phases, &mut delta);
    let slots = nodes_of::<SlotBody>(&phases);
    let painted = delta
        .segments()
        .iter()
        .filter(|w| slots.iter().any(|n| n.index() == w.id.index()))
        .count();
    assert!(painted <= 2, "{painted} slots repainted, at most 2");
    let top = ListPos::default();
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(top, 0)),
        Some(MANY - 1),
        "the new row shows"
    );
    for r in 1..14 {
        assert_eq!(key_on_glass(&mut phases, st, row_mid(top, r)), Some(r - 1));
    }
}

/// Test 18: a full re-sort while scrolled keeps the position, so the same
/// positions stay in view, and the cursor keeps its key (BC18: the apply
/// resets the window).
#[test]
fn resort_keeps_window() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 100.0 * PITCH + 7.0, t0);
    frame(&mut phases, &mut delta);
    phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(105), 0);
    });
    let pos = table_pos(&mut phases, st);
    assert_eq!(
        pos,
        ListPos {
            row: 100,
            within: 7.0
        }
    );
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..MANY).rev().map(Slot::row));
    });
    assert_eq!(
        table_pos(&mut phases, st),
        pos,
        "a re-sort keeps the position"
    );
    frame(&mut phases, &mut delta);
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    assert_eq!(t.cursor(&lease).key, Some(105));
    // Position 100 now shows key 199.
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 0)),
        Some(MANY - 1 - 100)
    );
}

/// Test 19: the selection is a key. It survives a re-sort, a filter that
/// drops its row and one that brings it back, wherever the row goes (BC19: a
/// selection kept by position).
#[test]
fn selection_by_identity() {
    let (mut phases, st, mut delta) = mount_many();
    let selected = |phases: &mut Phases| -> Vec<u16> {
        let lease = phases.lease();
        let t = &lease.state(st).expect("shelf").table;
        (0..POOL)
            .filter(|&s| {
                t.look_of(&lease, s)
                    .is_some_and(|l| l.selected_band().is_some())
            })
            .collect()
    };
    phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(7), 0);
    });
    let slot7 = |phases: &mut Phases| {
        let lease = phases.lease();
        lease.state(st).expect("shelf").table.slot_of(&lease, 7)
    };
    assert_eq!(
        selected(&mut phases),
        vec![slot7(&mut phases).expect("7 shows")]
    );
    // A re-sort among the first rows: 7 goes to position 2.
    phases.lease().update(st, |s, marks| {
        let rows = [3, 9, 7, 0, 1, 2, 4, 5, 6, 8].into_iter().chain(10..MANY);
        s.table.set_rows(marks, rows.map(Slot::row));
    });
    assert_eq!(
        selected(&mut phases),
        vec![slot7(&mut phases).expect("7 shows")]
    );
    // Filtered out: no slot is selected, the cursor keeps its key, and a
    // move from it is Lost.
    phases.lease().update(st, |s, marks| {
        s.table
            .set_rows(marks, (0..MANY).filter(|&k| k != 7).map(Slot::row));
    });
    assert!(selected(&mut phases).is_empty());
    let lost = phases
        .lease()
        .update(st, |s, marks| s.table.nav(marks, Nav::Down))
        .expect("shelf");
    assert_eq!(lost, NavOutcome::Lost);
    // Back, at another position: selected again.
    phases.lease().update(st, |s, marks| {
        let rows = (0..12).filter(|&k| k != 7).chain(std::iter::once(7));
        s.table.set_rows(marks, rows.map(Slot::row));
    });
    frame(&mut phases, &mut delta);
    assert_eq!(
        selected(&mut phases),
        vec![slot7(&mut phases).expect("7 shows")]
    );
    let lease = phases.lease();
    let t = &lease.state(st).expect("shelf").table;
    assert_eq!(
        t.slot_pos(&lease, t.slot_of(&lease, 7).expect("7")),
        Some(11)
    );
}

/// An app-ordered table whose app takes the cursor's row out (a filter of
/// its own): an arrow moves to the row beside where it stood, from rows
/// that shifted meanwhile too, and `on_pick` hears it.
///
/// Breaks if the keys do nothing until the user clicks a row.
#[test]
fn an_arrow_moves_on_from_a_row_the_app_took_out() {
    for (key, want) in [(NamedKey::ArrowDown, 12), (NamedKey::ArrowUp, 8)] {
        let (mut phases, st, source, mut delta) = mount_keyed(
            40,
            16,
            (0..40).map(Slot::row),
            (400, 220),
            NavKeys::ARROWS,
            false,
            &kui_widgets::probe::THEME,
        );
        let now = Instant::now();
        // Focus by a click on the head, which selects nothing.
        click_point(&mut phases, Point::new(10.0, 5.0), now);
        let _ = source.select(&mut phases.lease(), Some(10), 0);
        frame(&mut phases, &mut delta);
        let write = |phases: &mut Phases, rows: &[u32]| {
            phases.lease().update(st, |s, marks| {
                s.table.set_rows(marks, rows.iter().copied().map(Slot::row));
            });
        };
        let kept: Vec<u32> = (0..40).filter(|k| !(9..=11).contains(k)).collect();
        write(&mut phases, &kept);
        frame(&mut phases, &mut delta);
        // Two rows more above it, the row still out.
        let more: Vec<u32> = [38, 39]
            .into_iter()
            .chain(kept.iter().copied().filter(|&k| k < 38))
            .collect();
        write(&mut phases, &more);
        frame(&mut phases, &mut delta);
        for pressed in [true, false] {
            let at = now + Duration::from_millis(50);
            send_key(
                &mut phases,
                Key::Named(key),
                pressed,
                false,
                Modifiers::NONE,
                at,
            );
        }
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.cursor(&lease).key, Some(want), "{key:?}");
        let picks = shelf.picks.get(&lease);
        assert_eq!(picks.last().and_then(|p| p.cursor.key), Some(want));
    }
}

/// The place beside a row the app took out is dropped once the cursor is
/// another row: the app may give the key of the row beside it to a new one.
///
/// Breaks if the arrow goes to the row that has that key now.
#[test]
fn a_place_is_dropped_once_an_app_moves_the_cursor() {
    let (mut phases, st, source, mut delta) = mount_keyed(
        40,
        16,
        (0..40).map(Slot::row),
        (400, 220),
        NavKeys::ARROWS,
        false,
        &kui_widgets::probe::THEME,
    );
    let now = Instant::now();
    click_point(&mut phases, Point::new(10.0, 5.0), now);
    let _ = source.select(&mut phases.lease(), Some(5), 0);
    frame(&mut phases, &mut delta);
    let write = |phases: &mut Phases, rows: &[u32], delta: &mut FrameDelta| {
        phases.lease().update(st, |s, marks| {
            s.table.set_rows(marks, rows.iter().copied().map(Slot::row));
        });
        frame(phases, delta);
    };
    // Row 5 goes, between 4 and 6; the cursor moves on, and 4 and 6 go too.
    let kept: Vec<u32> = (0..40).filter(|&k| k != 5).collect();
    write(&mut phases, &kept, &mut delta);
    let _ = source.select(&mut phases.lease(), Some(8), 0);
    frame(&mut phases, &mut delta);
    let kept: Vec<u32> = (0..40).filter(|k| !(4..=6).contains(k)).collect();
    write(&mut phases, &kept, &mut delta);
    // Their keys come back on new rows at the end; row 5 is selected again.
    let reused: Vec<u32> = kept.iter().copied().chain([4, 6]).collect();
    write(&mut phases, &reused, &mut delta);
    let _ = source.select(&mut phases.lease(), Some(5), 0);
    frame(&mut phases, &mut delta);
    for pressed in [true, false] {
        let at = now + Duration::from_millis(50);
        send_key(
            &mut phases,
            Key::Named(NamedKey::ArrowDown),
            pressed,
            false,
            Modifiers::NONE,
            at,
        );
    }
    let lease = phases.lease();
    let cursor = lease.state(st).expect("shelf").table.cursor(&lease);
    assert_eq!(cursor.key, Some(0), "the first row in view");
}

/// Test 20: an insert above a scrolled view keeps the rows on screen: the
/// position follows the top key, its offset kept. With the top row gone,
/// the next row below it that stayed holds its screen row. At the top with
/// the pointer off the rows, the new rows show (BC21-k: the anchor not
/// applied).
#[test]
fn anchor_by_top_key() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 50.0 * PITCH + 7.0, t0);
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    assert_eq!(
        pos,
        ListPos {
            row: 50,
            within: 7.0
        }
    );
    assert_eq!(key_on_glass(&mut phases, st, row_mid(pos, 0)), Some(50));
    // Three new rows (fresh keys) above the view; the last three go.
    let mut order: Vec<u32> = [1_000, 1_001, 1_002]
        .into_iter()
        .chain(0..MANY - 3)
        .collect();
    let rows = order.clone();
    phases.lease().update(st, move |s, marks| {
        s.table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    let pos = table_pos(&mut phases, st);
    assert_eq!(
        pos,
        ListPos {
            row: 53,
            within: 7.0
        }
    );
    frame(&mut phases, &mut delta);
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 0)),
        Some(50),
        "row 50 stays put"
    );
    assert_eq!(key_on_glass(&mut phases, st, row_mid(pos, 13)), Some(63));
    // The top row gone: key 51, on screen row 1, holds its screen row.
    order.retain(|&k| k != 50);
    let rows = order.clone();
    phases.lease().update(st, move |s, marks| {
        s.table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    assert_eq!(
        pos,
        ListPos {
            row: 52,
            within: 7.0
        }
    );
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 1)),
        Some(51),
        "51 holds its row"
    );
    // To the top, then the pointer off the rows: two new rows show.
    wheel(&mut phases, -10_000.0, t0 + Duration::from_millis(90));
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(5_000.0, 5_000.0),
        stamp: Stamp::at(t0 + Duration::from_millis(95)),
    });
    phases.dispatch(&mut pending, t0 + Duration::from_millis(95));
    frame(&mut phases, &mut delta);
    assert_eq!(table_pos(&mut phases, st), ListPos::default());
    let rows: Vec<u32> = [1_003, 1_004].into_iter().chain(order).collect();
    phases.lease().update(st, move |s, marks| {
        s.table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    assert_eq!(
        table_pos(&mut phases, st),
        ListPos::default(),
        "new rows show at the top"
    );
}

/// Tests 7 and 8 for the table: at the end of 300 rows, and after a
/// viewport that grows at the end, every row the viewport shows is
/// realized at its own place, in the frame that shows it (the growth is
/// realized at Rows' Build boundary, not a frame late).
#[test]
fn table_end_clamp_and_growth_keep_glass() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 1.0e6, t0);
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    // 280 pt of rows under the head: the last row's bottom at the bottom.
    assert_eq!(
        pos,
        ListPos {
            row: MANY - 14,
            within: 0.0
        },
        "the end"
    );
    assert_glass(&mut phases, st, 14, "at the end");
    // Back to row 120, then the viewport grows by 4 rows.
    wheel(
        &mut phases,
        -((MANY - 14 - 120) as f32) * PITCH,
        t0 + Duration::from_millis(20),
    );
    frame(&mut phases, &mut delta);
    phases.set_viewport(960, 380, 1.0);
    frame(&mut phases, &mut delta);
    assert_eq!(
        table_pos(&mut phases, st),
        ListPos {
            row: 120,
            within: 0.0
        }
    );
    assert_glass(&mut phases, st, 18, "grown");
}

/// Design test 5, table form: at the end of 300 rows a viewport that grows
/// draws the top higher (the end stays at the bottom), and every row it
/// shows is realized and painted at its own place in the frame that shows
/// it. The stored position stays: it is clamped where it is drawn.
#[test]
fn growth_at_the_end_keeps_glass() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 1.0e6, t0);
    frame(&mut phases, &mut delta);
    assert_eq!(table_pos(&mut phases, st).row, MANY - 14, "the end");
    phases.set_viewport(960, 380, 1.0);
    frame(&mut phases, &mut delta);
    assert_eq!(
        table_pos(&mut phases, st).row,
        MANY - 14,
        "the stored position stays"
    );
    let drawn = ListPos {
        row: MANY - 18,
        within: 0.0,
    };
    assert_glass_at(&mut phases, st, drawn, 18, "grown at the end");
}

/// How a write is read on an anchored view (`set_rows`' doc): over the
/// rows realized before it. One row that hops from below the view to the
/// top is a re-sort while every row is realized (within the pool: the
/// position is kept, so the rows on screen shift by one), and an insert
/// while it was not realized (past the pool, out of the window: the top
/// row's key is kept, so the rows on screen stay).
#[test]
fn a_row_hop_reads_as_a_re_sort_within_the_pool_and_an_insert_past_it() {
    let write = |phases: &mut Phases, st: StateId<Shelf>, order: Vec<u32>| {
        phases.lease().update(st, move |s, marks| {
            s.table.set_rows(marks, order.into_iter().map(Slot::row));
        });
    };
    let t0 = Instant::now();

    // Within the pool: 20 rows, all realized.
    let (mut phases, st, mut delta) = mount_many();
    write(&mut phases, st, (0..20).collect());
    frame(&mut phases, &mut delta);
    wheel(&mut phases, 3.0 * PITCH, t0);
    frame(&mut phases, &mut delta);
    assert_eq!(table_pos(&mut phases, st).row, 3, "scrolled");
    write(
        &mut phases,
        st,
        std::iter::once(18)
            .chain((0..20).filter(|&k| k != 18))
            .collect(),
    );
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    assert_eq!(pos.row, 3, "within the pool: a re-sort keeps the position");
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 0)),
        Some(2),
        "the rows on screen shift by one"
    );

    // Past the pool: 300 rows, key 200 not realized.
    let (mut phases, st, mut delta) = mount_many();
    wheel(&mut phases, 3.0 * PITCH, t0);
    frame(&mut phases, &mut delta);
    assert_eq!(table_pos(&mut phases, st).row, 3, "scrolled");
    write(
        &mut phases,
        st,
        std::iter::once(200)
            .chain((0..MANY).filter(|&k| k != 200))
            .collect(),
    );
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    assert_eq!(
        pos.row, 4,
        "past the pool: an insert above; the top key is kept"
    );
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 0)),
        Some(3),
        "the rows on screen stay"
    );
}

/// While scrolled, a write that takes the count from past the pool to
/// within it, and back, keeps every row on screen realized at its place,
/// and the anchored top row stays on screen.
#[test]
fn the_count_crosses_the_pool_both_ways_while_scrolled() {
    let (mut phases, st, mut delta) = mount_many();
    let t0 = Instant::now();
    wheel(&mut phases, 3.0 * PITCH, t0);
    frame(&mut phases, &mut delta);
    assert_eq!(table_pos(&mut phases, st).row, 3, "scrolled");
    // 20 rows, within the pool of 24: keys 0..20, the top (key 3) kept.
    let few: Vec<u32> = (0..20).collect();
    let rows = few.clone();
    phases.lease().update(st, move |s, marks| {
        s.table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    frame(&mut phases, &mut delta);
    let pos = table_pos(&mut phases, st);
    check_realized(&mut phases, st, &few, 300, "within the pool");
    assert_eq!(
        key_on_glass(&mut phases, st, row_mid(pos, 0)),
        Some(pos.row)
    );
    // Back past the pool: all 300 rows, the same order below.
    let all: Vec<u32> = (0..MANY).collect();
    let rows = all.clone();
    phases.lease().update(st, move |s, marks| {
        s.table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    frame(&mut phases, &mut delta);
    let back = table_pos(&mut phases, st);
    assert_eq!(
        back.row, pos.row,
        "the top row stays: {pos:?} then {back:?}"
    );
    check_realized(&mut phases, st, &all, 300, "past the pool again");
}

/// A reveal before the first frame, past the pool, lands where a placed
/// table puts it: the row at the bottom with a 2-row margin, realized in
/// the first frame.
#[test]
fn a_reveal_before_the_first_frame_past_the_pool_lands_at_the_bottom() {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 128,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(960, 300, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, POOL, PITCH),
            rows: (0..i64::from(MANY))
                .map(|i| cx.local(Product::new(1_000 + i * 5)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            ancestor_keys: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..MANY).map(Slot::row));
            let _ = s.table.select(marks, Some(150), 0);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(KeyedScreen {
        shelf: st,
        source,
        figures: styles.figures,
        text: styles.text,
        keys: NavKeys::ARROWS,
        enter: false,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        field: false,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    // 14 rows show: 150 + 2 at the bottom puts row 139 at the top.
    assert_eq!(
        table_pos(&mut phases, st),
        ListPos {
            row: 139,
            within: 0.0
        }
    );
    assert_glass(&mut phases, st, 14, "the first frame");
}

/// Every live slot holds a position no other slot holds, the key map names
/// it for that position's key, and its last Paint drew that key's row (the
/// glass, not the map: BC11); every position on screen is realized.
fn check_realized(phases: &mut Phases, st: StateId<Shelf>, order: &[u32], vh: u32, what: &str) {
    let nodes = nodes_of::<SlotBody>(phases);
    let pos = table_pos(phases, st);
    let mut seen = vec![false; order.len()];
    for s in 0..POOL {
        let p = {
            let lease = phases.lease();
            let t = &lease.state(st).expect("shelf").table;
            let Some(p) = t.slot_pos(&lease, s) else {
                continue;
            };
            let key = order[p as usize];
            assert_eq!(t.slot_of(&lease, key), Some(s), "{what}: slot {s} at {p}");
            p
        };
        let painted = phases
            .body::<SlotBody>(nodes[usize::from(s)])
            .expect("a slot body")
            .last_key();
        assert_eq!(
            painted, order[p as usize],
            "{what}: slot {s} at {p} paints its row"
        );
        assert!(!seen[p as usize], "{what}: position {p} twice");
        seen[p as usize] = true;
    }
    let body = vh as f32 - HEAD_H;
    let shown = ((body + pos.within) / PITCH).ceil() as u32;
    let last = (pos.row + shown).min(order.len() as u32);
    for p in pos.row..last {
        assert!(
            seen[p as usize],
            "{what}: position {p} on screen, not realized (vh {vh}, {pos:?}, {} rows)",
            order.len()
        );
    }
}

/// Test 11 (keyed form): after seeded random scrolls, re-sorts, inserts,
/// removes and resizes, each live slot sits at its own position, the key
/// map names it, and its last Paint drew that position's row; every
/// position on screen is realized (BC11: a step that keeps one stale key).
/// A wheel is checked on its own, before the step's `set_rows`. This is
/// not a comparison with a freshly built table: the glass is checked
/// against the order directly.
#[test]
fn incremental_equals_fresh() {
    let (mut phases, st, mut delta) = mount_many();
    let mut rng = 0x2545_F491_4F6C_DD1D_u64;
    let mut next = move |n: u32| {
        rng ^= rng << 13;
        rng ^= rng >> 7;
        rng ^= rng << 17;
        u32::try_from(rng % u64::from(n)).expect("small")
    };
    let mut order: Vec<u32> = (0..MANY).collect();
    let t0 = Instant::now();
    let mut vh = 300_u32;
    for step in 0..5_000_u32 {
        let at = t0 + Duration::from_millis(u64::from(step) * 20);
        match next(6) {
            0 | 1 => {
                let dy = (next(4_000) as f32 - 2_000.0) * 0.37;
                wheel(&mut phases, dy, at);
                frame(&mut phases, &mut delta);
                check_realized(&mut phases, st, &order, vh, &format!("step {step} wheel"));
            }
            2 => {
                // A re-sort: swap a few rows.
                for _ in 0..=next(8) {
                    let (a, b) = (next(order.len() as u32), next(order.len() as u32));
                    order.swap(a as usize, b as usize);
                }
            }
            3 if order.len() > 30 => {
                let at_pos = next(order.len() as u32) as usize;
                order.remove(at_pos);
            }
            3 | 4 => {
                // Bring back a key not shown.
                if let Some(k) = (0..MANY).find(|k| !order.contains(k)) {
                    let at_pos = next(order.len() as u32 + 1) as usize;
                    order.insert(at_pos, k);
                }
            }
            _ => {
                // At most the pool's rows on screen: 24 rows of 20 below
                // a 20-point head, a part row included.
                vh = 120 + next(360);
                phases.set_viewport(960, vh, 1.0);
            }
        }
        let rows = order.clone();
        phases.lease().update(st, move |s, marks| {
            s.table.set_rows(marks, rows.into_iter().map(Slot::row));
        });
        frame(&mut phases, &mut delta);
        check_realized(&mut phases, st, &order, vh, &format!("step {step}"));
    }
}

/// A reveal asked before the first place, past the pool, then a
/// `set_rows` that moves its row, still before the first place: the reveal
/// follows its key, and the first frame shows the rows around it, each
/// realized and painted at its position.
#[test]
fn a_pending_reveal_follows_its_key_through_a_write_before_the_first_frame() {
    // Five rows from the end move to the top: key 200 goes to position 205.
    let order: Vec<u32> = (295..MANY).chain(0..295).collect();
    let rows = order.clone();
    let (mut phases, st, _delta) = mount_pitched_with(MANY, PITCH, 1.0, move |table, marks| {
        let _ = table.reveal(marks, 200);
        table.set_rows(marks, rows.into_iter().map(Slot::row));
    });
    let pos = table_pos(&mut phases, st);
    let on_glass: Vec<Option<RowKey>> = (0..14)
        .map(|r| key_on_glass(&mut phases, st, row_mid(pos, r)))
        .collect();
    assert!(
        on_glass.contains(&Some(200)),
        "key 200 shows at the first frame: {on_glass:?} at {pos:?}"
    );
    check_realized(&mut phases, st, &order, 300, "the first frame");
}

/// [`mount_many`] at `count` rows of `row_h` points, at `scale`.
fn mount_pitched(count: u32, row_h: f32, scale: f32) -> (Phases, StateId<Shelf>, FrameDelta) {
    mount_pitched_with(count, row_h, scale, |_, _| {})
}

/// [`mount_pitched`], with `before` run on the table after its first
/// `set_rows`, before the first frame places it.
fn mount_pitched_with(
    count: u32,
    row_h: f32,
    scale: f32,
    before: impl FnOnce(&mut TableState, &mut kui_core::phase::Marks),
) -> (Phases, StateId<Shelf>, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 128,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(960, 300, scale);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, POOL, row_h),
            rows: (0..i64::from(MANY))
                .map(|i| cx.local(Product::new(1_000 + i * 5)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            ancestor_keys: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..count).map(Slot::row));
            before(&mut s.table, marks);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(KeyedScreen {
        shelf: st,
        source,
        figures: styles.figures,
        text: styles.text,
        keys: NavKeys::ARROWS,
        enter: false,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        field: false,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, st, delta)
}

/// Test 8 for the table: at a pitch off the device grid, across re-bases,
/// every row on screen is where the snapped pitch puts it: the key hit at
/// each row's middle is that row's (BC8-t: Rows places at the unsnapped
/// pitch, and its rows drift from the scroll's by up to a span of rows).
#[test]
fn table_rebase_keeps_glass() {
    for (scale, asked) in [(1.5_f32, 20.3_f32), (2.0, 20.3), (1.0, 20.4)] {
        let (mut phases, st, mut delta) = mount_pitched(100_000, asked, scale);
        let pitch = kui_widgets::list::snap_pitch(asked, scale);
        let slots = nodes_of::<SlotBody>(&phases);
        let t0 = Instant::now();
        let mut keys_seen = 0;
        for i in 0..12_u32 {
            let at = t0 + Duration::from_millis(u64::from(i) * 20);
            wheel(&mut phases, 3_071.3 * pitch + 0.3, at);
            frame(&mut phases, &mut delta);
            let pos = table_pos(&mut phases, st);
            // Whole rows on screen: below the head, above the bottom (the
            // viewport is 300 device pixels tall, so 300 / scale points).
            let view_h = 300.0 / scale;
            for r in 1..u32::MAX {
                let y = HEAD_H - pos.within + r as f32 * pitch + pitch / 2.0;
                if y + pitch / 2.0 > view_h {
                    break;
                }
                let Some(hit) = phases.hit(Point::new(50.0, y)) else {
                    let positions: Vec<Option<u32>> = {
                        let lease = phases.lease();
                        let t = &lease.state(st).expect("shelf").table;
                        (0..POOL).map(|s| t.slot_pos(&lease, s)).collect()
                    };
                    let shown: Vec<_> = positions
                        .iter()
                        .zip(&slots)
                        .filter_map(|(p, &n)| Some(((*p)?, phases.rect(n))))
                        .collect();
                    let rows = nodes_of::<RowsAt>(&phases)[0];
                    panic!(
                        "at {scale}x pitch {asked}, wheel {i}, top {pos:?}: no row at screen row {r} \
                         (y {y}); rows {:?}; shown {shown:?}",
                        phases.rect(rows)
                    )
                };
                let slot = slots.iter().position(|&n| n == hit).expect("a slot is hit");
                let lease = phases.lease();
                let t = &lease.state(st).expect("shelf").table;
                let shown = t.slot_pos(&lease, u16::try_from(slot).expect("slot"));
                assert_eq!(
                    shown,
                    Some(pos.row + r),
                    "at {scale}x pitch {asked}, top {pos:?}: screen row {r}"
                );
                keys_seen += 1;
            }
        }
        assert!(keys_seen >= 12 * 5, "{keys_seen} rows checked");
    }
}
