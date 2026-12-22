//! Integration tests for `kui-table` MT-13 (MT-D3 §6 MT-13 tests 1–7, 9–10,
//! plus `ScrollState` reads/writers and zero-area paint guards).

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_app::Viewport;
use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, Input, Modifiers, Pending, Point, Stamp, WheelPhase,
};
use kui_core::layout::{Align, Axis, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, MeasureCx, PAINT, PLACE, PROPS, PaintCx,
    Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::time::FrameInstant;
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, QuadRec};
use kui_table::ab::wait_for_numeric;
use kui_table::{
    By, Cell, Col, Cursor, HoverBody, Level, NO_KEY, Nav, NavOutcome, Picked, RowAct, RowAction,
    RowHit, RowInk, RowKey, RowsBody, RowsChange, Shown, Slot, SlotRowBody, Source, Table,
    TableAction, TableBody, TableHeadBody, TableState, Tone,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::{
    CornerRadii, Corners, Fill, Finish, Layer, Layout, MOTIONS, Part, PartDraw, Position, Press,
    Recipe, State as WidgetState, StateLook, Transition, paint_part,
};
use kui_widgets::theme::{ALL as ALL_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Component, Feel, InlineText, Scheme, ScrollAxes, ScrollState, Spacer, Theme, Token, Ui, Widget,
    WidgetProps,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
    high: i64,
    amount: i64,
    level: Level,
    alert_until: Option<FrameInstant>,
    dash_only: bool,
}

impl Product {
    const fn new(low: i64) -> Self {
        Self {
            low,
            high: low + 10,
            amount: 100,
            level: Level::Live,
            alert_until: None,
            dash_only: false,
        }
    }
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        picks: Local<Vec<Picked>>,
        hits: Local<Vec<RowHit>>,
        acts: Local<Vec<RowAct>>,
    }
}

#[inline(never)]
fn shelf_row(s: &Shelf, key: RowKey) -> &Local<Product> {
    s.rows
        .get(key as usize)
        .unwrap_or_else(|| &s.rows[s.rows.len() - 1])
}

#[inline(never)]
fn shelf_cell(row: &Product, col: u8) -> Cell {
    if row.dash_only {
        return Cell::Dash;
    }
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Positive),
        2 => Cell::Num(Num::int(row.amount), Tone::Muted),
        3 => Cell::Text(InlineText::from_str_truncating("WAIT"), Tone::Warning),
        4 => Cell::Num(Num::int(row.low % 100), Tone::Accent),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn shelf_ink(_rd: &Rd<'_, lane::Paint>, _s: &Shelf, row: &Product) -> RowInk {
    RowInk {
        level: row.level,
        alert_until: row.alert_until,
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

fn on_action(cx: &mut ActionCx<'_>, st: StateId<Shelf>, (): (), act: RowAct) {
    cx.update(st, |s, marks| {
        s.acts.edit(marks, |v| v.push(act));
    });
}

static BASE_COLS: [Col; 3] = [
    Col {
        id: 0,
        title: "LOW",
        chars: 6,
        align: Align::Max,
        priority: 0,
    },
    Col {
        id: 1,
        title: "TOP",
        chars: 6,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 2,
        title: "AMT",
        chars: 5,
        align: Align::Max,
        priority: 2,
    },
];

static TIER_COLS: [Col; 5] = [
    Col {
        id: 0,
        title: "TAG",
        chars: 6,
        align: Align::Min,
        priority: 0,
    },
    Col {
        id: 1,
        title: "P3",
        chars: 6,
        align: Align::Max,
        priority: 3,
    },
    Col {
        id: 2,
        title: "P1",
        chars: 6,
        align: Align::Max,
        priority: 1,
    },
    Col {
        id: 3,
        title: "P4",
        chars: 6,
        align: Align::Max,
        priority: 4,
    },
    Col {
        id: 4,
        title: "P2",
        chars: 6,
        align: Align::Max,
        priority: 2,
    },
];

static ACTIONS: [RowAction; 3] = [
    RowAction::new(10, "DEL")
        .width(36.0)
        .finish(Finish::Negative),
    RowAction::new(20, "A")
        .width(24.0)
        .finish(Finish::Positive)
        .group(1),
    RowAction::new(21, "D")
        .width(24.0)
        .finish(Finish::Warning)
        .group(1),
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

fn segment_glyphs(delta: &FrameDelta, node: NodeId) -> Vec<GlyphRec> {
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
        .filter_map(|run| delta.run_records::<GlyphRec>(run))
        .flatten()
        .copied()
        .collect()
}

#[derive(PartialEq)]
struct InteractiveScreen<P, A, RA> {
    source: Source<Shelf, Product>,
    cols: &'static [Col],
    actions: &'static [RowAction],
    empty: &'static str,
    figures: StyleId,
    text: StyleId,
    alerts: bool,
    head_height: Option<f32>,
    on_pick: P,
    on_activate: A,
    on_action: RA,
}

impl<P, A, RA> Component for InteractiveScreen<P, A, RA>
where
    P: TableAction<Picked>,
    A: TableAction<RowHit>,
    RA: TableAction<RowAct>,
{
    fn view(&self, ui: &mut Ui<'_>) {
        let mut t = Table::new(self.cols, self.source, shelf_cell, shelf_ink)
            .row_actions(self.actions)
            .empty(self.empty)
            .styles(self.figures, self.text)
            .alerts(self.alerts)
            .on_pick(self.on_pick)
            .on_activate(self.on_activate)
            .on_action(self.on_action);
        if let Some(h) = self.head_height {
            t = t.head_height(h);
        }
        ui.add(t);
    }
}

fn mount_interactive(
    total_keys: usize,
    slots: u16,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    theme: &Theme,
    actions: &'static [RowAction],
) -> (Phases, StateId<Shelf>, StyleId, StyleId, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 2_500,
        rows: 64,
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
            acts: cx.local(Vec::new()),
        });
        let init: Vec<Slot> = initial.into_iter().collect();
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, init);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols: &BASE_COLS,
        actions,
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: None,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        on_action: Action::new(st, (), on_action),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, st, styles.figures, styles.text, delta)
}

fn send_click(phases: &mut Phases, at: Point, down_at: Instant, up_at: Instant) {
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(down_at),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(down_at),
    });
    phases.dispatch(&mut pending, down_at);
    pending.push(Input::Up {
        button: PointerButton::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(up_at),
    });
    phases.dispatch(&mut pending, up_at);
}

/// MT-13 test 1: micro key hit by x-range fires `RowAct`, elsewhere double
/// click fires `RowHit`, both carry the down's `Stamp`, and a `Blank` row
/// still selects on down while firing neither `RowAct` nor `RowHit`.
#[test]
fn row_actions_and_row_hit_carry_down_stamp_and_blank_fires_neither() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        10,
        6,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_widgets::probe::THEME,
        &ACTIONS,
    );
    // Mark key 3 as Level::Blank and repaint once so its on-glass level is Blank.
    phases.lease().update(st, |s, marks| {
        s.rows[3].edit(marks, |r| r.level = Level::Blank);
    });
    delta.reset();
    phases.frame(false, &mut delta);

    // At width = 400: rail_w = 6 + 36 + 4 + 24 + 24 + 12 = 106 (the
    // scrollbar's gutter pad is inset 2 + thickness 6 + gap 4 = 12).
    // Action 10 ("DEL"): [300, 336], Action 20 ("A"): [340, 364], Action 21 ("D"): [364, 388].
    let t0 = Instant::now();
    let cxl_down = t0 + Duration::from_millis(10);
    let cxl_up = t0 + Duration::from_millis(45);
    // Row 1 sits at y = head 20 + 1*20 = 40..60 (center y = 50).
    send_click(&mut phases, Point::new(324.0, 50.0), cxl_down, cxl_up);

    let grp_down = t0 + Duration::from_millis(100);
    let grp_up = t0 + Duration::from_millis(130);
    send_click(&mut phases, Point::new(382.0, 50.0), grp_down, grp_up);

    // Double click row 2 body (col 0 at x = 20, y = head 20 + 2*20 + 10 = 70).
    let d1_down = t0 + Duration::from_millis(200);
    let d1_up = t0 + Duration::from_millis(220);
    let d2_down = t0 + Duration::from_millis(260);
    let d2_up = t0 + Duration::from_millis(295);
    send_click(&mut phases, Point::new(20.0, 70.0), d1_down, d1_up);
    send_click(&mut phases, Point::new(20.0, 70.0), d2_down, d2_up);

    // Blank row 3 (y = head 20 + 3*20 + 10 = 90): click micro key AND double-click body.
    let b1 = t0 + Duration::from_millis(400);
    send_click(
        &mut phases,
        Point::new(324.0, 90.0),
        b1,
        b1 + Duration::from_millis(15),
    );
    let b2 = t0 + Duration::from_millis(500);
    send_click(
        &mut phases,
        Point::new(20.0, 90.0),
        b2,
        b2 + Duration::from_millis(10),
    );
    send_click(
        &mut phases,
        Point::new(20.0, 90.0),
        b2 + Duration::from_millis(40),
        b2 + Duration::from_millis(60),
    );

    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    let acts = shelf.acts.get(&lease);
    assert_eq!(
        acts.as_slice(),
        &[
            RowAct {
                key: 1,
                action: 10,
                stamp: Stamp::at(cxl_down),
            },
            RowAct {
                key: 1,
                action: 21,
                stamp: Stamp::at(grp_down),
            },
        ],
        "micro keys must fire RowAct with exact down stamp and Blank row must fire nothing"
    );
    let hits = shelf.hits.get(&lease);
    assert_eq!(
        hits.as_slice(),
        &[RowHit {
            key: 2,
            band: 0,
            col: 0,
            stamp: Stamp::at(d2_down),
        }],
        "double click on live row body must fire RowHit with down stamp and Blank row must fire nothing"
    );
    // Blank row down STILL selected key 3 and fired on_pick.
    assert_eq!(
        shelf.table.cursor(&lease),
        Cursor {
            key: Some(3),
            band: 0
        }
    );
    assert_eq!(
        shelf.picks.get(&lease).last().copied(),
        Some(Picked {
            cursor: Cursor {
                key: Some(3),
                band: 0
            },
            by: By::Pointer,
        })
    );
    // on_pick fires on a change only: rows 1, 2 and 3 were each pressed
    // more than once, and each fired one pick.
    let picked: Vec<Option<RowKey>> = shelf
        .picks
        .get(&lease)
        .iter()
        .map(|p| p.cursor.key)
        .collect();
    assert_eq!(
        picked,
        [Some(1), Some(2), Some(3)],
        "a press on the selected row fires no pick"
    );
}

/// MT-13 test 2: a press binds to its key across `set_rows` replacement,
/// reorder between clicks, and insert above (for both row body and micro key).
#[test]
#[allow(clippy::too_many_lines)]
fn press_binds_to_key_across_set_rows_reorder_and_insert_above() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        20,
        10,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_widgets::probe::THEME,
        &ACTIONS,
    );
    let t0 = Instant::now();

    // (a) Press on key 0's micro key (slot 0, y = 30), then `set_rows` swaps key 5 into slot 0 before release.
    let mut pending = Pending::new();
    let act_pt = Point::new(324.0, 30.0);
    pending.push(Input::Move {
        at: act_pt,
        stamp: Stamp::at(t0),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at: act_pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0),
    });
    phases.dispatch(&mut pending, t0);
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, [5, 1, 2, 3, 4, 0].map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    pending.push(Input::Up {
        button: PointerButton::Primary,
        at: act_pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t0 + Duration::from_millis(20)),
    });
    phases.dispatch(&mut pending, t0 + Duration::from_millis(20));

    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert!(
            shelf.acts.get(&lease).is_empty(),
            "micro key must not fire when set_rows replaced key in slot before release"
        );
        assert_eq!(
            shelf.table.cursor(&lease).key,
            Some(0),
            "selection made at down (key 0) must remain selected"
        );
    }

    // (b) Reorder between two clicks on slot 0 (first click key 5, then key 1 moves into slot 0, second click):
    // must count as first click and activate NOTHING.
    let body_pt = Point::new(20.0, 30.0);
    let t1 = t0 + Duration::from_millis(100);
    send_click(&mut phases, body_pt, t1, t1 + Duration::from_millis(10));
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, [1, 5, 2, 3, 4, 0].map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    send_click(
        &mut phases,
        body_pt,
        t1 + Duration::from_millis(40),
        t1 + Duration::from_millis(60),
    );
    {
        let lease = phases.lease();
        assert!(
            lease.state(st).expect("shelf").hits.get(&lease).is_empty(),
            "reorder between two clicks must activate nothing"
        );
    }

    // (c) Press on key 1 (micro key in slot 0), insert 3 rows above (10, 11, 12), release:
    // nothing fires and key 1 stays selected.
    let t2 = t0 + Duration::from_millis(800);
    pending.push(Input::Move {
        at: act_pt,
        stamp: Stamp::at(t2),
    });
    pending.push(Input::Down {
        button: PointerButton::Primary,
        at: act_pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t2),
    });
    phases.dispatch(&mut pending, t2);
    phases.lease().update(st, |s, marks| {
        s.table
            .set_rows(marks, [10, 11, 12, 1, 5, 2, 3, 4, 0].map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    phases.rehover(t2 + Duration::from_millis(10));
    pending.push(Input::Up {
        button: PointerButton::Primary,
        at: act_pt,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(t2 + Duration::from_millis(20)),
    });
    phases.dispatch(&mut pending, t2 + Duration::from_millis(20));

    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    assert!(
        shelf.acts.get(&lease).is_empty(),
        "insert above between down and up must fire no RowAct"
    );
    assert!(
        shelf.hits.get(&lease).is_empty(),
        "insert above between down and up must fire no RowHit"
    );
    assert_eq!(
        shelf.table.cursor(&lease).key,
        Some(1),
        "key 1 selected at down must remain selected after insert above"
    );
}

/// MT-13 test 3: pointer-stable insert anchor keeps the anchor row at its
/// screen position when scrolled or when the pointer is over the rows, while
/// letting a new top row appear at offset 0 when the pointer is elsewhere.
#[test]
fn pointer_stable_insert_anchor_scrolled_and_at_offset_zero() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        40,
        30,
        (10..30_u32).map(Slot::row),
        (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
        &kui_widgets::probe::THEME,
        &[],
    );
    let now = Instant::now();

    // (a) At offset 0 with pointer over Head (NOT over rows): insert key 9 at slot 0.
    // Offset must stay 0 and new top row (key 9) shows.
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(50.0, 10.0),
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    let before = phases.visits();
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (9..30_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.visits().since(before).lane(BUILD), 0);
    // Verify exact scroll offset through hit test on slot 0 (y = head 20 + 10 = 30).
    let slots = nodes_of::<
        SlotRowBody<
            Shelf,
            Product,
            Action<Shelf, (), Picked>,
            Action<Shelf, (), RowHit>,
            Action<Shelf, (), RowAct>,
        >,
    >(&phases);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(0),
        "at offset 0 with pointer over head, position 0 (new key 9) must sit at top of viewport"
    );

    // (b) At offset 0 with pointer OVER rows (slot 1 at y = 50, showing key 10):
    // insert 2 rows (7, 8) at slot 0 -> anchor holds! Offset grows by 2*20 = 40,
    // so screen y = 30 now hits slot 2 (which STILL shows key 9) and y = 50 hits slot 3 (key 10)!
    pending.push(Input::Move {
        at: Point::new(50.0, 50.0),
        stamp: Stamp::at(now + Duration::from_millis(10)),
    });
    phases.dispatch(&mut pending, now + Duration::from_millis(10));
    let before = phases.visits();
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (7..30_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.visits().since(before).lane(BUILD), 0);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(2),
        "with pointer over rows at offset 0, inserting 2 rows above must shift offset by 40 pt"
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 50.0)),
        Some(3),
        "row under pointer (key 10, now position 3) must remain pinned under pointer"
    );
    // The hover moved with it in the same frame (slot 1 -> slot 3: rows-local
    // y 60), before any re-hover after the frame.
    let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
    let hover_y: Vec<f32> = segment_quads(&delta, hover)
        .iter()
        .map(|q| q.rect[1])
        .collect();
    assert!(
        !hover_y.is_empty() && hover_y.iter().all(|&y| y == 60.0),
        "the hover follows the row under the pointer to position 3: {hover_y:?}"
    );
    // The host's re-hover after the frame finds the pointer where the hover
    // already is: no frame is owed.
    phases.rehover(now + Duration::from_millis(15));
    assert!(
        !phases.wants_frame(),
        "a re-hover after an anchored insert changes nothing"
    );

    // (c) Pointer moved back to Head, ALREADY scrolled at y = 40: insert 3 rows (4, 5, 6) above.
    // Offset must grow by 3*20 = 60 (40 -> 100), so y = 30 now hits slot 5 (still key 9) with 0 Build!
    pending.push(Input::Move {
        at: Point::new(50.0, 10.0),
        stamp: Stamp::at(now + Duration::from_millis(20)),
    });
    phases.dispatch(&mut pending, now + Duration::from_millis(20));
    let before = phases.visits();
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (4..30_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.visits().since(before).lane(BUILD), 0);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5),
        "scrolled down, inserting 3 rows above must grow offset by 60 pt (position 2 -> position 5)"
    );

    // (d) The anchor's key (9, at the viewport's top) goes: the next row
    // below it that stayed (key 10, on screen row 1) holds its screen row,
    // so position 4 (key 8) shows at the top. (Before W6a-1 the offset
    // stayed at 100 and key 10 jumped to the top. W6a-1 holds the next
    // row at its screen row instead, so the rows the user reads below stay
    // put: `set_rows`' doc, a choice the plan sync records.)
    phases.lease().update(st, |s, marks| {
        let rows = (4..30_u32).filter(|&k| k != 9).map(Slot::row);
        s.table.set_rows(marks, rows);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(4),
        "a gone anchor key: key 10 holds its screen row"
    );
}

/// The anchor holds at the bottom of the content: it starts from the offset
/// the port shows at its end. (Before W6a-1 this test ran beside a footer
/// row of the rows past the slot pool; the footer is gone, so the end is
/// the last row's.)
#[test]
fn pointer_stable_insert_anchor_holds_at_the_bottom() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        60,
        30,
        (0..20_u32).map(Slot::row),
        (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
        &kui_widgets::probe::THEME,
        &[],
    );
    let slots = nodes_of::<
        SlotRowBody<
            Shelf,
            Product,
            Action<Shelf, (), Picked>,
            Action<Shelf, (), RowHit>,
            Action<Shelf, (), RowAct>,
        >,
    >(&phases);
    let now = Instant::now();

    // Scroll to the end with the pointer over the head: 20 rows are 400
    // points in a 100-point viewport, so the port shows 300, row 15 at the
    // viewport's top (screen y 20..40).
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(50.0, 10.0),
        stamp: Stamp::at(now),
    });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, -1_000.0),
        phase: WheelPhase::None,
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(15)
    );

    // One row inserted above: key 15 moves to position 16 and the offset
    // grows by one row (300 -> 320, inside the new 420-point content), so
    // key 15 stays at the top.
    phases.lease().update(st, |s, marks| {
        let rows = std::iter::once(Slot::row(59)).chain((0..20_u32).map(Slot::row));
        s.table.set_rows(marks, rows);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(16),
        "the anchored row (key 15, now at 16) stays at the viewport's top"
    );
}

/// A 6-row table of [`TIER_COLS`] with `actions`, at `width` x 200.
fn mount_tiers(
    actions: &'static [RowAction],
    width: u32,
) -> (Phases, NodeId, Vec<NodeId>, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(width, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 6, 20.0),
            rows: (0..6_i64)
                .map(|i| cx.local(Product::new(1_000 + i)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            acts: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..6_u32).map(Slot::row));
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols: &TIER_COLS,
        actions,
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: None,
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    let table = nodes_of::<TableBody<Shelf, Product>>(&phases)[0];
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    (phases, table, slots, delta)
}

fn tier_mask(phases: &Phases, table: NodeId) -> u32 {
    phases
        .body::<TableBody<Shelf, Product>>(table)
        .expect("table")
        .active_cols_mask()
}

/// Every glyph the rows draw starts inside the window's `w` points: a column
/// kept past the width would draw its figures beyond it. (A figure that
/// cannot fit its track draws the overflow mark inside the track.)
fn assert_rows_fit(phases: &mut Phases, slots: &[NodeId], w: u32, delta: &mut FrameDelta) {
    delta.reset();
    phases.replay(delta);
    let mut seen = 0;
    for &slot in slots {
        for g in segment_glyphs(delta, slot) {
            seen += 1;
            assert!(
                g.origin[0] >= 0.0 && g.origin[0] < w as f32,
                "a glyph at x {} lies outside the {w}-point width",
                g.origin[0]
            );
        }
    }
    assert!(seen > 0, "the rows draw their figures at width {w}");
}

/// MT-13 test 4: width sweep hides the lowest retention priorities first
/// (priority 4, 3, 2, 1; priority 0 kept) and widening brings them back in
/// the reverse order; every tier crossing runs 2 Builds (the table's own,
/// and its rows', whose props carry the mask),
/// a resize inside a tier runs 0 Builds, and the rows' figures stay inside
/// the width at every step. Overflows are read from the glyphs' origins,
/// not `Visits::overflows`: the counters feature stays out of measured
/// builds.
#[test]
#[allow(clippy::too_many_lines)]
fn column_priority_tiers_hide_lowest_priority_first_with_zero_overflows() {
    let (mut phases, table_node, slots, mut delta) = mount_tiers(&[], 600);

    // Full width (600 pt): all 5 columns active (mask = 0b1_1111).
    let mut prev_mask = tier_mask(&phases, table_node);
    assert_eq!(prev_mask, 0b1_1111, "all 5 columns must fit at 600 pt");
    assert_rows_fit(&mut phases, &slots, 600, &mut delta);

    // Resize inside the widest tier (600 -> 580): 0 Builds!
    let before = phases.visits();
    phases.set_viewport(580, 200, 1.0);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.visits().since(before).lane(BUILD),
        0,
        "resize inside a tier must run 0 Builds"
    );
    assert_rows_fit(&mut phases, &slots, 580, &mut delta);

    // Sweep the width down from 560 to 60, then back up to 600, in 10 pt
    // steps; record every dropped and every restored bit.
    let mut dropped_order: Vec<usize> = Vec::new();
    let mut restored_order: Vec<usize> = Vec::new();
    let widths: Vec<u32> = (60..=560_u32)
        .rev()
        .step_by(10)
        .chain((70..=600_u32).step_by(10))
        .collect();
    for w in widths {
        let before = phases.visits();
        phases.set_viewport(w, 200, 1.0);
        delta.reset();
        phases.frame(false, &mut delta);
        let builds = phases.visits().since(before).lane(BUILD);
        let mask = tier_mask(&phases, table_node);
        assert_rows_fit(&mut phases, &slots, w, &mut delta);
        if mask == prev_mask {
            assert_eq!(
                builds, 0,
                "width {w} stayed in tier {mask:#b}: expected 0 Builds"
            );
            continue;
        }
        assert_eq!(
            builds, 2,
            "tier crossing at width {w} ({prev_mask:#b} -> {mask:#b}): the table builds \
             once, and its rows, whose props carry the mask"
        );
        for bit in 0..5 {
            if (prev_mask & !mask) & (1 << bit) != 0 {
                dropped_order.push(bit);
            }
            if (mask & !prev_mask) & (1 << bit) != 0 {
                restored_order.push(bit);
            }
        }
        prev_mask = mask;
    }
    // TIER_COLS priorities: idx 0 -> p0, idx 1 -> p3, idx 2 -> p1, idx 3 -> p4, idx 4 -> p2.
    // Must drop idx 3 (p4), idx 1 (p3), idx 4 (p2), idx 2 (p1), retaining idx 0 (p0),
    // and restore them in the reverse order.
    assert_eq!(
        dropped_order,
        vec![3, 1, 4, 2],
        "columns must drop strictly in descending priority order (p4, p3, p2, p1)"
    );
    assert_eq!(
        restored_order,
        vec![2, 4, 1, 3],
        "widening must restore the columns in ascending priority order"
    );
    assert_eq!(prev_mask, 0b1_1111, "600 pt shows every column again");
}

/// The row-action rail counts in the tier sum: at a width where every
/// column fits without actions, a table with actions drops its lowest
/// priority column first, and its figures stay inside the width.
#[test]
fn column_priority_tiers_count_the_row_action_rail() {
    // Find the narrowest width (10 pt steps) that keeps all 5 columns without actions.
    let (mut plain, plain_table, _, mut plain_delta) = mount_tiers(&[], 600);
    let mut full_w = 600;
    for w in (60..=600_u32).rev().step_by(10) {
        plain.set_viewport(w, 200, 1.0);
        plain_delta.reset();
        plain.frame(false, &mut plain_delta);
        if tier_mask(&plain, plain_table) != 0b1_1111 {
            break;
        }
        full_w = w;
    }
    assert!(full_w < 600, "the sweep found a narrower full tier");

    let (mut phases, table, slots, mut delta) = mount_tiers(&ACTIONS, full_w);
    let mask = tier_mask(&phases, table);
    // The dropped columns are a prefix of the priority order (p4, p3, p2, p1).
    let order = [3_u32, 1, 4, 2];
    let dropped = order.iter().take_while(|&&i| mask & (1 << i) == 0).count();
    let rest: u32 = order[dropped..].iter().map(|&i| 1 << i).sum::<u32>() | 1;
    assert!(
        dropped >= 1 && mask == rest,
        "with a rail, the lowest priority columns go first at {full_w} pt: mask {mask:#b}"
    );
    assert_rows_fit(&mut phases, &slots, full_w, &mut delta);
}

/// MT-13 test 5: count 0 shows the empty line, loading rows show `Dash` in
/// `MutedDim`, and 1,100 rows over a pool of 1,024 slots are all reachable
/// (W6a-1: the "+N more" footer and the slot cap on rows are gone).
#[test]
#[allow(clippy::too_many_lines)]
fn empty_loading_and_rows_past_the_pool() {
    let styles = make_styles();
    let config = Config {
        nodes: 2_048,
        rows: 64,
        text: Some(TextConfig::new(
            Arc::clone(&styles.fonts),
            styles.declared.clone(),
        )),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| {
            let mut loading = Product::new(0);
            loading.dash_only = true;
            Shelf {
                table: TableState::new(cx, 1_024, 20.0),
                rows: Box::new([cx.local(loading), cx.local(Product::new(1_000))]),
                picks: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
                acts: cx.local(Vec::new()),
            }
        });
        (themes, st)
    };
    let look = themes.look();
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols: &BASE_COLS,
        actions: &[],
        empty: "No items",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: None,
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.replay(&mut delta);

    let rows_node = nodes_of::<RowsBody<Shelf, Product>>(&phases)[0];
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    assert_eq!(slots.len(), 1_024);

    // 1. Count == 0 shows "No items" in Muted ink.
    let empty_glyphs = segment_glyphs(&delta, rows_node);
    assert!(
        !empty_glyphs.is_empty(),
        "empty table must paint empty line"
    );
    assert!(
        empty_glyphs
            .iter()
            .all(|g| g.color() == look.paint(Token::Muted).word()),
        "empty line must paint in Token::Muted"
    );

    // 2. Loading row (Cell::Dash) paints "—" in MutedDim.
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, [Slot::row(0)]);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    let dash_glyphs = segment_glyphs(&delta, slots[0]);
    assert_eq!(
        dash_glyphs.len(),
        3,
        "3 dash columns must emit 3 em-dash glyphs"
    );
    assert!(
        dash_glyphs
            .iter()
            .all(|g| g.color() == look.paint(Token::MutedDim).word()),
        "loading row dashes must paint in Token::MutedDim"
    );

    // 3. 1,100 rows over a pool of 1,024 slots: every row the app passed is
    // kept and reachable, and Rows draws no "+N more" line under them (it
    // draws no text at all with rows to show).
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..1_100_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert_eq!(shelf.table.count(&lease), 1_100);
    }
    assert!(
        segment_glyphs(&delta, rows_node).is_empty(),
        "no footer: every row is reachable"
    );

    // 4. The last row, past the pool, is reached: with no cursor a key
    // selects the first row on glass, then End selects the last, and its
    // reveal realizes it.
    let first = phases
        .lease()
        .update(st, |s, marks| s.table.nav(marks, Nav::Down))
        .expect("shelf");
    assert_eq!(
        first,
        NavOutcome::Moved(Cursor {
            key: Some(0),
            band: 0
        })
    );
    let outcome = phases
        .lease()
        .update(st, |s, marks| s.table.nav(marks, Nav::End))
        .expect("shelf");
    assert_eq!(
        outcome,
        NavOutcome::Moved(Cursor {
            key: Some(1_099),
            band: 0
        })
    );
    delta.reset();
    phases.frame(false, &mut delta);
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    let slot = shelf
        .table
        .slot_of(&lease, 1_099)
        .expect("the last row is realized");
    assert_eq!(shelf.table.slot_pos(&lease, slot), Some(1_099));
}

/// MT-13 tests 6 & 9:
/// - (a) Pointer over Head: 0 Paint & 2 Props per steady wheel; 1 Head Paint per 0 crossing.
/// - (b) Pointer over Rows: wheel + rehover across k rows paints Hover at most k times, 0 SlotRows, 0 B/M/P.
/// - (c) Moving hover between slots/actions paints Hover once and 0 SlotRows.
/// - (d) At either end of the table's scroll range, wheel bubbles to an outer Scroll page.
#[test]
#[allow(clippy::too_many_lines)]
fn wheel_head_shadow_hover_isolation_and_outer_page_bubbling() {
    kui_core::state! {
        struct PageShelf {
            page_scroll: ScrollState,
            table: TableState,
            rows: Box<[Local<Product>]>,
        }
    }

    #[inline(never)]
    fn page_row(s: &PageShelf, key: RowKey) -> &Local<Product> {
        &s.rows[(key as usize).min(s.rows.len() - 1)]
    }

    #[inline(never)]
    fn page_ink(_rd: &Rd<'_, lane::Paint>, _s: &PageShelf, r: &Product) -> RowInk {
        RowInk {
            level: r.level,
            alert_until: None,
        }
    }

    #[derive(PartialEq)]
    struct PagedTableScreen {
        page_scroll: kui_core::phase::Lens<PageShelf, ScrollState>,
        source: Source<PageShelf, Product>,
        figures: StyleId,
        text: StyleId,
    }

    impl Component for PagedTableScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.scroll(self.page_scroll).vertical().show(|ui| {
                ui.column().show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(400.0, 120.0)))
                        .show(|ui| {
                            ui.add(
                                Table::new(&BASE_COLS, self.source, shelf_cell, page_ink)
                                    .row_actions(&ACTIONS)
                                    .styles(self.figures, self.text),
                            );
                        });
                    // Extra content below the table so the outer page scrolls too.
                    ui.add(Spacer::height(400.0));
                });
            });
        }
    }

    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| PageShelf {
            page_scroll: ScrollState::new(cx),
            table: TableState::new(cx, 12, 20.0),
            rows: (0..12_i64)
                .map(|i| cx.local(Product::new(1_000 + i)))
                .collect(),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..12_u32).map(Slot::row));
        });
        (themes, st)
    };
    let page_lens = PageShelf::page_scroll(st);
    let source = Source::keyed(PageShelf::table(st), page_row);
    let mut phases = unrooted.root(themes.root(PagedTableScreen {
        page_scroll: page_lens,
        source,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);

    let head = nodes_of::<TableHeadBody<PageShelf>>(&phases)[0];
    let hover = nodes_of::<HoverBody<PageShelf, Product>>(&phases)[0];
    let slots = nodes_of::<SlotRowBody<PageShelf, Product>>(&phases);
    let now = Instant::now();

    // (a) Pointer over Head (y = 10):
    // Table viewport = 100 (120 - head 20), content = 12 * 20 = 240, max_y = 140.
    let wheel_at = |phases: &mut Phases, at: Point, dy: f32, delta: &mut FrameDelta| {
        let before = phases.visits();
        let mut pending = Pending::new();
        pending.push(Input::Move {
            at,
            stamp: Stamp::at(now),
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, delta);
        phases.rehover(now);
        phases.visits().since(before)
    };

    // Leave 0 over Head: 1 Paint (Head), 2 Props (ScrollPort + ScrollBar), 0 B/M/P.
    let v = wheel_at(&mut phases, Point::new(50.0, 10.0), -40.0, &mut delta);
    assert_eq!(
        (
            v.lane(BUILD),
            v.lane(MEASURE),
            v.lane(PLACE),
            v.lane(PAINT),
            v.lane(PROPS)
        ),
        (0, 0, 0, 1, 2)
    );
    assert_eq!(delta.segments().len(), 1);
    assert_eq!(delta.segments()[0].id.index(), head.index());

    // Steady wheel over Head (40 -> 80 -> 120): 0 Paint, 2 Props each!
    for _ in 0..2 {
        let v = wheel_at(&mut phases, Point::new(50.0, 10.0), -40.0, &mut delta);
        assert_eq!(
            (
                v.lane(BUILD),
                v.lane(MEASURE),
                v.lane(PLACE),
                v.lane(PAINT),
                v.lane(PROPS)
            ),
            (0, 0, 0, 0, 2)
        );
    }

    // Reach bottom end (120 -> 140), then one more wheel down bubbles to outer page!
    let _ = wheel_at(&mut phases, Point::new(50.0, 10.0), -40.0, &mut delta);
    assert_eq!(ScrollState::get_offset(&phases.lease(), page_lens)[1], 0.0);
    let _ = wheel_at(&mut phases, Point::new(50.0, 10.0), -30.0, &mut delta);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), page_lens)[1],
        30.0,
        "at bottom end of table, wheel must bubble to outer page"
    );

    // Scroll outer page back to 0 (pointer over Spacer below the table), then
    // scroll table back to 0 over Head: Head paints ONCE!
    let _ = wheel_at(&mut phases, Point::new(50.0, 160.0), 30.0, &mut delta);
    assert_eq!(ScrollState::get_offset(&phases.lease(), page_lens)[1], 0.0);
    let _ = wheel_at(&mut phases, Point::new(50.0, 10.0), 140.0, &mut delta);
    assert_eq!(delta.segments().len(), 1);
    assert_eq!(delta.segments()[0].id.index(), head.index());
    // Scroll up at the table's offset 0 bubbles to the outer page: with the
    // page at 30 (the table 30 points up the screen), a wheel up over the
    // rows moves the page back to 0.
    let _ = wheel_at(&mut phases, Point::new(50.0, 160.0), -30.0, &mut delta);
    assert_eq!(ScrollState::get_offset(&phases.lease(), page_lens)[1], 30.0);
    let _ = wheel_at(&mut phases, Point::new(50.0, 40.0), 30.0, &mut delta);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), page_lens)[1],
        0.0,
        "at the top end of the table, a wheel up must bubble to the outer page"
    );
    // Back over the head, as (c) starts.
    let _ = wheel_at(&mut phases, Point::new(50.0, 10.0), 0.0, &mut delta);

    // (c) Hover move across slots and micro keys paints ONLY Hover (0 SlotRows, 0 B/M/P).
    let mut pending = Pending::new();
    for pt in [
        Point::new(50.0, 30.0),  // enter slot 0 body
        Point::new(324.0, 30.0), // move onto action 10 on slot 0
        Point::new(358.0, 30.0), // move onto action 20 on slot 0
        Point::new(50.0, 50.0),  // move onto slot 1 body
    ] {
        let before = phases.visits();
        pending.push(Input::Move {
            at: pt,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!(
            (
                v.lane(BUILD),
                v.lane(MEASURE),
                v.lane(PLACE),
                v.lane(PAINT),
                v.lane(PROPS)
            ),
            (0, 0, 0, 1, 0),
            "hover transition to {pt:?} must paint Hover alone"
        );
        assert!(
            delta
                .segments()
                .iter()
                .all(|s| s.id.index() == hover.index()),
            "hover transition to {pt:?} must never emit any non-Hover segment"
        );
        if pt.x < 100.0 {
            assert_eq!(
                delta.segments().len(),
                1,
                "moving hover to a new slot ({pt:?}) must emit Hover's updated segment"
            );
        }
    }
    // Same slot, same non-action area -> 0 Paint!
    let before = phases.visits();
    pending.push(Input::Move {
        at: Point::new(80.0, 50.0),
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.visits().since(before).total(), 0);

    // (b) Pointer over Rows (y = 50), scroll down 3 rows (1 row per wheel):
    // rehover updates Hover without painting ANY SlotRow and with 0 B/M/P!
    let mut hover_paints = 0_u64;
    for _ in 0..3 {
        let before = phases.visits();
        pending.push(Input::Wheel {
            delta: Point::new(0.0, -20.0),
            phase: WheelPhase::None,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
        // The wheel's own frame moves the rows by Props: it paints the
        // head alone (its shadow, on the crossing from 0), no slot and no
        // hover.
        let wheel_v = phases.visits().since(before);
        assert_eq!(
            (
                wheel_v.lane(BUILD),
                wheel_v.lane(MEASURE),
                wheel_v.lane(PLACE)
            ),
            (0, 0, 0)
        );
        assert!(
            delta
                .segments()
                .iter()
                .all(|s| s.id.index() == head.index()),
            "the wheel's frame paints the head alone"
        );
        assert_eq!(
            wheel_v.lane(PAINT),
            delta.segments().len() as u64,
            "the wheel's frame paints what it emits"
        );
        phases.rehover(now);
        // Flush the rehover's hover paint on the next frame (as MT-D3 §3.3 says: a frame later).
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);
        assert_eq!((v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE)), (0, 0, 0));
        for seg in delta.segments() {
            assert!(
                !slots.iter().any(|s| s.index() == seg.id.index()),
                "wheel with pointer over rows must never repaint any SlotRow"
            );
            if seg.id.index() == hover.index() {
                hover_paints += 1;
            }
        }
    }
    assert!(
        (1..=3).contains(&hover_paints),
        "scrolling 3 rows under pointer must paint Hover at most 3 times (got {hover_paints})"
    );
}

/// MT-13 test 7: opt-in `.alerts(true)` paints translucent `Role::Alert`
/// (`Token::WarningSoft`), wakes once at `alert_until` (also under Reduce
/// Motion / `MotionMode::Off`), draws on a selected row, and culls off-view
/// wakes.
#[test]
#[allow(clippy::too_many_lines)]
fn opt_in_alerts_wake_once_at_deadline_including_reduce_motion_and_selected() {
    for reduce_motion in [false, true] {
        let styles = make_styles();
        let config = Config {
            nodes: 256,
            rows: 64,
            text: Some(TextConfig::new(styles.fonts, styles.declared)),
            ..Config::default()
        };
        let mut st_holder: Option<StateId<Shelf>> = None;
        let env = Env::PANEL
            .with_viewport(Viewport {
                width: 400,
                height: 120,
                scale: 1.0,
            })
            .with_reduce_motion(reduce_motion);
        let mut harness = Harness::with_root(env, config, |cx| {
            let lease = cx.lease();
            let themes = kui_widgets::probe::THEME.install(lease);
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 12, 20.0),
                rows: (0..20_i64)
                    .map(|i| cx.local(Product::new(1_000 + i)))
                    .collect(),
                picks: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
                acts: cx.local(Vec::new()),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..12_u32).map(Slot::row));
                let _ = s.table.select(marks, Some(1), 0);
            });
            st_holder = Some(st);
            let source = Source::keyed(Shelf::table(st), shelf_row);
            themes.root(InteractiveScreen {
                source,
                cols: &BASE_COLS,
                actions: &[],
                empty: "",
                figures: styles.figures,
                text: styles.text,
                alerts: true,
                head_height: None,
                on_pick: (),
                on_activate: (),
                on_action: (),
            })
        });
        let st = st_holder.expect("shelf");
        let _ = harness.steps(8);

        // Set alert_until = now + 300 ms on selected visible row 1.
        let deadline = FrameInstant::from_input(harness.now() + Duration::from_millis(300));
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.rows[1].edit(marks, |r| r.alert_until = Some(deadline));
            });
        });
        let on_step = harness.step();
        assert_eq!(
            on_step.frames, 1,
            "alert on must produce 1 frame (rm={reduce_motion})"
        );
        assert_eq!(on_step.visits.lane(PAINT), 1, "only alerting slot paints");
        let settle_on = harness.steps(6);
        assert_eq!(
            settle_on.frames, 0,
            "no extra frames before alert deadline (rm={reduce_motion})"
        );
        assert!(
            !harness.link_running() && harness.armed().is_some(),
            "alerting slot must park on a single Paint wake (rm={reduce_motion})"
        );

        // Halfway (150 ms): 0 frames, 0 Paints.
        harness.advance_clock(Duration::from_millis(150));
        let mid_step = harness.step();
        assert_eq!(mid_step.frames, 0, "before deadline must produce 0 frames");
        assert_eq!(mid_step.visits.lane(PAINT), 0);

        // Wake at the armed deadline: exact 1 Paint clearing the alert!
        let far = harness.now() + Duration::from_secs(1);
        let presents_before = harness.presents();
        let visits_before = harness.core().visits();
        assert!(
            harness.wake_once(far).is_some(),
            "alerting slot's armed deadline must fire"
        );
        let settle_off = harness.steps(6);
        let wake_visits = harness.core().visits().since(visits_before);
        assert_eq!(
            harness.presents() - presents_before,
            1,
            "at alert deadline must produce exact 1 frame (rm={reduce_motion})"
        );
        assert_eq!(
            settle_off.frames, 0,
            "after deadline wake clears the alert, settling must produce 0 extra frames"
        );
        assert_eq!(
            (
                wake_visits.lane(BUILD),
                wake_visits.lane(MEASURE),
                wake_visits.lane(PLACE),
                wake_visits.lane(PROPS),
                wake_visits.lane(PAINT),
            ),
            (0, 0, 0, 0, 1),
            "deadline wake must repaint only the alerting slot with 0 B/M/P/Props (rm={reduce_motion})"
        );
        assert!(
            !harness.link_running() && harness.armed().is_none(),
            "after deadline passes, no further wake may stay armed (rm={reduce_motion})"
        );

        // Unshown key edit with alerts(true) produces 0 frames.
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.rows[19].edit(marks, |r| r.low += 5);
            });
        });
        let unshown = harness.step();
        assert_eq!(unshown.frames, 0, "unshown key edit must produce 0 frames");

        // Alerting slot scrolled out of view (slot 10 at y = 200..220 outside 100 pt viewport):
        // mark repaints slot 10, but MT-D4 culls its off-view wake (armed == None)!
        let far_deadline = FrameInstant::from_input(harness.now() + Duration::from_millis(300));
        harness.edit(|lease| {
            lease.update(st, |s, marks| {
                s.rows[10].edit(marks, |r| r.alert_until = Some(far_deadline));
            });
        });
        let _ = harness.steps(6);
        assert!(
            !harness.link_running() && harness.armed().is_none(),
            "off-view alerting slot's wake must be culled by kui-core (rm={reduce_motion})"
        );
    }
}

/// MT-13 test 7 (byte-exact alert quad + debug panic without `.alerts(true)`).
#[test]
fn alert_fill_emits_exact_warning_soft_quad_on_selected_row() {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 120, 1.0);
    let now = Instant::now();
    let deadline = FrameInstant::from_input(now + Duration::from_millis(300));
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| {
            let mut r0 = Product::new(1_000);
            r0.alert_until = Some(deadline);
            Shelf {
                table: TableState::new(cx, 4, 20.0),
                rows: Box::new([cx.local(r0), cx.local(Product::new(1_100))]),
                picks: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
                acts: cx.local(Vec::new()),
            }
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, [Slot::row(0), Slot::row(1)]);
            let _ = s.table.select(marks, Some(0), 0);
        });
        (themes, st)
    };
    let look = themes.look();
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols: &BASE_COLS,
        actions: &[],
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: true,
        head_height: None,
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame_sampled(true, now, &mut delta);
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let quads = segment_quads(&delta, slots[0]);
    assert_eq!(
        quads.len(),
        1,
        "selected alerting slot must draw 1 alert fill quad"
    );
    assert_eq!(
        quads[0].fill_paint(),
        Some(look.paint(Token::WarningSoft)),
        "alert fill must use Token::WarningSoft"
    );
    assert_eq!(quads[0].rect, [0.0, 0.0, 400.0, 20.0]);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "ink returned alert_until on a table built without .alerts(true)")]
fn alert_until_without_alerts_flag_panics_in_debug() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        4,
        4,
        [Slot::row(0)],
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    let deadline = FrameInstant::from_input(Instant::now() + Duration::from_millis(300));
    phases.lease().update(st, |s, marks| {
        s.rows[0].edit(marks, |r| r.alert_until = Some(deadline));
    });
    delta.reset();
    phases.frame(false, &mut delta);
}

/// MT-13 test 10: `HoverBody` (`Part::ROW` Hover/Pressed, `Part::MICRO_KEY`,
/// `Part::SEGMENT_GROUP_IN_ROW`, and positioned `Part::GROUP_SEGMENT`) under two
/// distinct probe feels draws byte-exact recipe records with non-inverted
/// `[x0, y0, x1, y1]` rects.
#[test]
#[allow(clippy::too_many_lines)]
fn hover_pressed_and_row_actions_match_both_probe_feels_byte_exact() {
    static ROW_HOV_A: Recipe = Recipe {
        radius: Corners::ZERO,
        border_w: 0.0,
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
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::PressHi))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::AccentSoft))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
            },
            StateLook {
                border: Token::Clear,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowBg))],
            },
        ],
        layout: &Layout::NONE,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    };
    static ROW_HOV_B: Recipe = Recipe {
        radius: Corners::all(2.0),
        border_w: 1.0,
        seam_w: 0.0,
        states: [
            StateLook {
                border: Token::Hairline,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
            },
            StateLook {
                border: Token::AccentRing,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RaiseHoverHi))],
            },
            StateLook {
                border: Token::Danger,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::PressLo))],
            },
            StateLook {
                border: Token::AccentRing,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::AccentSoft))],
            },
            StateLook {
                border: Token::Hairline,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
            },
            StateLook {
                border: Token::Hairline,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
            },
            StateLook {
                border: Token::Hairline,
                ink: Token::Text,
                layers: &[Layer::Face(Fill::Flat(Token::RowAlt))],
            },
        ],
        layout: &Layout::NONE,
        press: Press::NONE,
        motion: [Transition::INSTANT; MOTIONS],
    };
    static MICRO_A: Recipe = Recipe::uniform(
        CornerRadii::all(4.0),
        1.0,
        StateLook {
            border: Token::RaiseRim,
            ink: Token::TextStrong,
            layers: &[Layer::Face(Fill::Flat(Token::RaiseHi))],
        },
        &Layout::NONE,
    );
    static MICRO_B: Recipe = Recipe::uniform(
        CornerRadii::all(6.0),
        1.0,
        StateLook {
            border: Token::AccentRing,
            ink: Token::TextStrong,
            layers: &[Layer::Face(Fill::Flat(Token::KeyFaceLo))],
        },
        &Layout::NONE,
    );
    static CUSHION_A: Recipe = Recipe::flat(&[Layer::Face(Fill::Flat(Token::Bay))], Token::Text);
    static CUSHION_B: Recipe =
        Recipe::flat(&[Layer::Face(Fill::Flat(Token::PressHi))], Token::Text);

    static FEEL_A: Feel = kui_widgets::probe::FEEL
        .derive("mt13-probe-a")
        .part(Part::ROW, &ROW_HOV_A)
        .part(Part::MICRO_KEY, &MICRO_A)
        .part(Part::SEGMENT_GROUP_IN_ROW, &CUSHION_A);
    static FEEL_B: Feel = kui_widgets::probe::FEEL
        .derive("mt13-probe-b")
        .part(Part::ROW, &ROW_HOV_B)
        .part(Part::MICRO_KEY, &MICRO_B)
        .part(Part::SEGMENT_GROUP_IN_ROW, &CUSHION_B);

    const SCHEME_A: Scheme = kui_widgets::probe::SCHEME;
    const SCHEME_B: Scheme = {
        let mut chrome = [Srgb::hex(0x20_24_2c); CHROME_TOKENS];
        let mut i = 0;
        while i < CHROME_TOKENS {
            chrome[i] = if ALL_TOKENS[i].is_opaque() {
                Srgb::hex(0x18_1c_24)
            } else {
                Srgb::rgba(180, 100, 60, 0.25)
            };
            i += 1;
        }
        Scheme::new("mt13-probe-b", true, chrome)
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

    let expected_hover =
        |theme: Theme, state: WidgetState, act_state: WidgetState| -> Vec<QuadRec> {
            #[derive(Clone, Copy, PartialEq)]
            struct Swatch(WidgetState, WidgetState);
            struct SwatchBody;
            impl Body for SwatchBody {
                fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
                    let s = rd.widget::<Swatch>();
                    let look = s.look;
                    let row_r = look.recipe(rd, Part::ROW, Finish::Neutral);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(row_r, s.0, [0.0, 20.0, 400.0, 40.0]),
                    );
                    let key_r = look.recipe(rd, Part::MICRO_KEY, Finish::Negative);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(key_r, s.1, [300.0, 21.0, 336.0, 39.0]),
                    );
                    let cush_r = look.recipe(rd, Part::SEGMENT_GROUP_IN_ROW, Finish::Neutral);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(cush_r, WidgetState::Idle, [340.0, 21.0, 388.0, 39.0]),
                    );
                    let seg0 = look.recipe(rd, Part::GROUP_SEGMENT, Finish::Positive);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(seg0, WidgetState::Idle, [340.0, 21.0, 364.0, 39.0])
                            .run(Position::First, Axis::Row),
                    );
                    let seg1 = look.recipe(rd, Part::GROUP_SEGMENT, Finish::Warning);
                    let _ = paint_part(
                        cx,
                        look,
                        PartDraw::new(seg1, WidgetState::Idle, [364.0, 21.0, 388.0, 39.0])
                            .run(Position::Last, Axis::Row),
                    );
                }
            }
            impl Widget for Swatch {
                type Body = SwatchBody;
                fn spec(&self) -> MountSpec {
                    MountSpec {
                        reserve: kui_core::node::RecordReserve::NONE
                            .records(kui_records::KindId::Quad, 32),
                        ..MountSpec::new(NodeKind::of(CatalogId::TEST, 225)).segment(SegmentSpec {
                            overlay: false,
                            root: false,
                        })
                    }
                }
                fn make() -> SwatchBody {
                    SwatchBody
                }
            }
            #[derive(PartialEq)]
            struct One(Swatch);
            impl Component for One {
                fn view(&self, ui: &mut Ui<'_>) {
                    ui.add(self.0);
                }
            }
            let mut u = Phases::unrooted(Config::default(), || {}, |_| {});
            u.set_viewport(400, 200, 1.0);
            let themes = theme.install(&mut u.lease());
            let mut p = u.root(themes.root(One(Swatch(state, act_state))));
            let mut d = FrameDelta::with_capacity(DeltaCapacity::STARTING);
            p.frame(true, &mut d);
            let sw = nodes_of::<SwatchBody>(&p)[0];
            segment_quads(&d, sw)
        };

    let run = |theme: Theme| -> (Vec<QuadRec>, Vec<QuadRec>) {
        let (mut phases, _, _, _, mut delta) = mount_interactive(
            6,
            6,
            (0..6_u32).map(Slot::row),
            (400, 200),
            &theme,
            &ACTIONS,
        );
        let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
        let now = Instant::now();
        let mut pending = Pending::new();
        // Hover over slot 1's first micro key ("DEL" at x=324, y=head 20 + slot 1*20 + 10 = 50).
        pending.push(Input::Move {
            at: Point::new(324.0, 50.0),
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
        let hover_quads = segment_quads(&delta, hover);
        for q in &hover_quads {
            assert!(
                q.rect[0] < q.rect[2] && q.rect[1] < q.rect[3],
                "every hover/action quad must have non-inverted [x0,y0,x1,y1]: {:?}",
                q.rect
            );
        }
        let want_hover = expected_hover(theme, WidgetState::Hover, WidgetState::Hover);
        assert_eq!(
            hover_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            want_hover.iter().map(quad_fields).collect::<Vec<_>>(),
            "hovered row + micro keys must match probe feel byte-exact"
        );

        // Press down on slot 1's first micro key: Row -> Pressed, MICRO_KEY -> Pressed!
        pending.push(Input::Down {
            button: PointerButton::Primary,
            at: Point::new(324.0, 50.0),
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
        let pressed_quads = segment_quads(&delta, hover);
        let want_pressed = expected_hover(theme, WidgetState::Pressed, WidgetState::Pressed);
        assert_eq!(
            pressed_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            want_pressed.iter().map(quad_fields).collect::<Vec<_>>(),
            "pressed row + micro key must match probe feel byte-exact"
        );
        (hover_quads, pressed_quads)
    };

    let (hov_a, prs_a) = run(Theme::new(SCHEME_A, kui_widgets::probe::PALETTE, &FEEL_A));
    let (hov_b, prs_b) = run(Theme::new(SCHEME_B, kui_widgets::probe::PALETTE, &FEEL_B));

    assert_ne!(
        hov_a[0].fill(),
        hov_b[0].fill(),
        "probe_a vs probe_b Row Hover must differ"
    );
    assert_ne!(
        prs_a[0].fill(),
        prs_b[0].fill(),
        "probe_a vs probe_b Row Pressed must differ"
    );
    assert_ne!(
        hov_a[0].fill(),
        prs_a[0].fill(),
        "Hover vs Pressed must differ"
    );
    assert_ne!(
        hov_a[1].fill(),
        hov_b[1].fill(),
        "probe_a vs probe_b MICRO_KEY must differ"
    );
}

/// A state made at a non-zero offset, with a start-up reveal of a span
/// already in view: the reveal scrolls nothing, and the first Place still
/// clears the vertical at-start flag.
#[test]
fn a_startup_reveal_that_needs_no_scroll_still_clears_at_start() {
    kui_core::state! {
        struct ScrollApp {
            scroll: ScrollState,
        }
    }
    #[derive(Clone, Copy, PartialEq)]
    struct Box400;
    struct Box400Body;
    impl Body for Box400Body {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(200.0, 400.0))
        }
    }
    impl Widget for Box400 {
        type Body = Box400Body;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 226))
        }
        fn make() -> Box400Body {
            Box400Body
        }
    }
    #[derive(PartialEq)]
    struct Screen(kui_core::phase::Lens<ScrollApp, ScrollState>);
    impl Component for Screen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.scroll(self.0).vertical().show(|ui| {
                ui.add(Box400);
            });
        }
    }

    let mut u = Phases::unrooted(Config::default(), || {}, |_| {});
    u.set_viewport(200, 100, 1.0);
    let (themes, st) = {
        let mut lease = u.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ScrollApp {
            scroll: ScrollState::at(cx, 0.0, 200.0),
        });
        // [220, 240] with margin 10 sits inside [200, 300]: no scroll.
        lease.update(st, |s, marks| {
            s.scroll.reveal_y(marks, [220.0, 240.0], 10.0);
        });
        (themes, st)
    };
    let mut phases = u.root(themes.root(Screen(ScrollApp::scroll(st))));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    let lease = phases.lease();
    let sy = ScrollState::shown_offset(&lease, ScrollApp::scroll(st), ScrollAxes::Vertical)[1];
    let app = lease.state(st).expect("app");
    let at_start = [
        *app.scroll.at_start()[0].get(&lease),
        *app.scroll.at_start()[1].get(&lease),
    ];
    assert_eq!(sy, 200.0, "the reveal needs no scroll");
    assert_eq!(
        at_start,
        [true, false],
        "scrolled 200 points down, the vertical axis is not at its start"
    );
}

/// `ScrollState::{set_offset_in, reveal_y, shown_y, viewport_h}` including
/// startup pending reveal applied inside `ScrollPortBody::place` on frame 1.
#[test]
fn scroll_state_reads_writers_and_pending_startup_reveal() {
    kui_core::state! {
        struct ScrollApp {
            scroll: ScrollState,
        }
    }
    #[derive(Clone, Copy, PartialEq)]
    struct Box400;
    struct Box400Body;
    impl Body for Box400Body {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(200.0, 400.0))
        }
    }
    impl Widget for Box400 {
        type Body = Box400Body;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 226))
        }
        fn make() -> Box400Body {
            Box400Body
        }
    }
    #[derive(PartialEq)]
    struct Screen(kui_core::phase::Lens<ScrollApp, ScrollState>);
    impl Component for Screen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.scroll(self.0).vertical().show(|ui| {
                ui.add(Box400);
            });
        }
    }

    let mut u = Phases::unrooted(Config::default(), || {}, |_| {});
    u.set_viewport(200, 100, 1.0);
    let (themes, st) = {
        let mut lease = u.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ScrollApp {
            scroll: ScrollState::new(cx),
        });
        // Call reveal_y BEFORE the first frame (viewport_h == 0 -> pending!).
        lease.update(st, |s, marks| {
            assert_eq!(s.scroll.viewport_h(), 0.0);
            s.scroll.reveal_y(marks, [240.0, 260.0], 40.0);
        });
        (themes, st)
    };
    let lens = ScrollApp::scroll(st);
    let mut phases = u.root(themes.root(Screen(lens)));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let frame = phases.frame(true, &mut delta);
    assert_eq!(frame.deferred, 0);
    // Span [240, 260] with margin 40 inside viewport 100 -> bottom + 40 - 100 = 200!
    let mut vp_h = 0.0;
    let mut sy = 0.0;
    phases.lease().update(st, |s, _| {
        vp_h = s.scroll.viewport_h();
        sy = s.scroll.shown_y(ScrollAxes::Vertical);
    });
    assert_eq!(vp_h, 100.0);
    assert_eq!(sy, 200.0, "startup pending reveal must land on frame 1");

    // Reveal already-visible span [240, 260] marks nothing (0 Props).
    let before = phases.visits();
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [240.0, 260.0], 40.0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.visits().since(before).total(), 0);

    // Reveal upward span [20, 40] with margin 40 -> (20 - 40).max(0) = 0!
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [20.0, 40.0], 40.0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    phases.lease().update(st, |s, _| {
        sy = s.scroll.shown_y(ScrollAxes::Vertical);
    });
    assert_eq!(sy, 0.0);

    // Direct `set_offset_in` updates shown_y and clamps cleanly.
    phases.lease().update(st, |s, marks| {
        s.scroll.set_offset_in(marks, 0.0, 999.0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    phases.lease().update(st, |s, _| {
        sy = s.scroll.shown_y(ScrollAxes::Vertical);
    });
    assert_eq!(sy, 300.0, "shown_y must clamp stored 999.0 to max_y 300.0");
}

/// MT-12 audit minor polish: `.head_height(0.0)` emits 0 quads and 0 glyphs on
/// `TableHeadBody` (never overlapping row 0 at `y = 0.0`).
#[test]
fn zero_height_head_draws_nothing() {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut u = Phases::unrooted(config, || {}, |_| {});
    u.set_viewport(400, 120, 1.0);
    let (themes, st) = {
        let mut lease = u.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 4, 20.0),
            rows: Box::new([cx.local(Product::new(1_000))]),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            acts: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, [Slot::row(0)]);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = u.root(themes.root(InteractiveScreen {
        source,
        cols: &BASE_COLS,
        actions: &[],
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: Some(0.0),
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
    assert!(segment_quads(&delta, head).is_empty());
    assert!(segment_glyphs(&delta, head).is_empty());
}

/// Each timing-check arm's tick holds its own asserts (visits, segments,
/// the glyph floor) over a few steps.
#[test]
fn the_timing_checks_tick_arms_hold_their_asserts() {
    for arm in [
        kui_table::ab::Arm::Plain,
        kui_table::ab::Arm::Actions,
        kui_table::ab::Arm::Alerts,
    ] {
        let mut load = kui_table::ab::TickLoad::with_arm(
            &kui_theme_rubber::THEME,
            Arc::new(kui_text::testing::plex_sans_with(
                kui_theme_rubber::RUBBER_GLYPHS.sets(),
            )),
            arm,
        );
        for _ in 0..8 {
            assert_eq!(load.step(), 50, "{arm:?}");
        }
    }
}

/// One action whose id is 255, and the same action at 254.
static ACTION_255: [RowAction; 1] = [RowAction::new(255, "GO").width(36.0)];
static ACTION_254: [RowAction; 1] = [RowAction::new(254, "GO").width(36.0)];

/// The hover node's quads after the pointer moves to `at` over a 6-row
/// table with `actions`, under Soft Rubber (whose hovered key differs from
/// an idle one).
fn hover_quads_at(actions: &'static [RowAction], at: Point) -> Vec<QuadRec> {
    let (mut phases, _st, _, _, mut delta) = mount_interactive(
        10,
        6,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_theme_rubber::THEME,
        actions,
    );
    let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
    let now = Instant::now();
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);
    segment_quads(&delta, hover)
}

/// Any `u8` is an action id: an action with id 255 is drawn idle while the
/// pointer is over the row body, as one with id 254 is.
#[test]
fn an_action_with_id_255_is_not_hovered_from_the_row_body() {
    // Row 1's body (column 0), y = head 20 + 20 + 10; its key spans the
    // rail's [352, 388] at width 400.
    let body = Point::new(20.0, 50.0);
    let on_key = Point::new(376.0, 50.0);
    let with_255 = hover_quads_at(&ACTION_255, body);
    let with_254 = hover_quads_at(&ACTION_254, body);
    assert!(
        !with_255.is_empty(),
        "the hovered row draws its hover and its key"
    );
    assert_ne!(
        hover_quads_at(&ACTION_255, on_key),
        with_255,
        "positive control: a hovered key draws otherwise than an idle one"
    );
    assert_eq!(
        with_255, with_254,
        "from the body, id 255 is idle as 254 is"
    );
}

/// The hover node draws the hovered row's keys only while the row is not
/// blank, read from the row now: a row that turns blank, or stops being
/// blank, under a still pointer redraws its keys in that frame, and a
/// `set_rows` that leaves the hovered slot keyless drops the hover.
#[test]
fn hovered_keys_follow_the_rows_level_and_key_under_a_still_pointer() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        10,
        6,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_widgets::probe::THEME,
        &ACTIONS,
    );
    let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
    let now = Instant::now();
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at: Point::new(20.0, 50.0),
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);
    let live = segment_quads(&delta, hover);

    let set_level = |phases: &mut Phases, delta: &mut FrameDelta, level: Level| {
        phases.lease().update(st, |s, marks| {
            s.rows[1].edit(marks, |r| r.level = level);
        });
        delta.reset();
        phases.frame(false, delta);
        segment_quads(delta, hover)
    };
    let blank = set_level(&mut phases, &mut delta, Level::Blank);
    assert!(
        !blank.is_empty() && blank.len() < live.len(),
        "a blank row keeps its hover fill and loses its keys: {} of {} quads",
        blank.len(),
        live.len()
    );
    let live_again = set_level(&mut phases, &mut delta, Level::Live);
    assert_eq!(live_again, live, "the keys come back with the row's level");

    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        segment_quads(&delta, hover),
        live,
        "the replay holds the hover"
    );

    // Slot 1 shows no key after this write: the hover goes.
    phases.lease().update(st, |s, marks| {
        let rows = [
            Slot::row(0),
            Slot::row_with_head(NO_KEY, Cell::Dash),
            Slot::row(2),
        ];
        s.table.set_rows(marks, rows);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    // What the window holds now, every segment replayed.
    delta.reset();
    phases.replay(&mut delta);
    assert!(
        segment_quads(&delta, hover).is_empty(),
        "a keyless slot under the pointer has no hover"
    );

    // The key comes back under the still pointer: so does the hover.
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..6_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        segment_quads(&delta, hover),
        live,
        "a slot that shows a key again under the pointer is hovered again"
    );
}

// ---------------------------------------------------------------------------
// Offsets at the rows' end, anchors, the head cell, the scrollbar's gutter,
// and presses.
// ---------------------------------------------------------------------------

type ShelfSlot = SlotRowBody<
    Shelf,
    Product,
    Action<Shelf, (), Picked>,
    Action<Shelf, (), RowHit>,
    Action<Shelf, (), RowAct>,
>;

/// Move the pointer to `at` (no button) and run a frame.
fn move_to(phases: &mut Phases, at: Point, now: Instant, delta: &mut FrameDelta) {
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, delta);
}

/// Wheel by `dy` at `at` and run a frame.
fn wheel(phases: &mut Phases, at: Point, dy: f32, now: Instant, delta: &mut FrameDelta) {
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(now),
    });
    pending.push(Input::Wheel {
        delta: Point::new(0.0, dy),
        phase: WheelPhase::None,
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, delta);
}

/// The position of the row drawn at `at` in the last frame: slots are
/// keyed (W6a-1), so the slot hit is mapped to the position it was placed
/// at.
fn hit_pos(phases: &mut Phases, st: StateId<Shelf>, slots: &[NodeId], at: Point) -> Option<usize> {
    let hit = phases.hit(at)?;
    let slot = u16::try_from(slots.iter().position(|&n| n == hit)?).ok()?;
    let lease = phases.lease();
    let p = lease
        .state(st)
        .expect("shelf")
        .table
        .slot_pos(&lease, slot)?;
    usize::try_from(p).ok()
}

/// Write `rows` and run a frame.
fn write_rows(phases: &mut Phases, st: StateId<Shelf>, rows: &[u32], delta: &mut FrameDelta) {
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, rows.iter().copied().map(Slot::row));
    });
    delta.reset();
    phases.frame(false, delta);
}

/// The rows-local y the hover node drew its row at in `delta`, `None` when
/// it drew nothing (every quad of a hovered row with no keys starts there).
fn hover_y(phases: &Phases, delta: &FrameDelta) -> Option<f32> {
    let hover = nodes_of::<HoverBody<Shelf, Product>>(phases)[0];
    let ys: Vec<f32> = segment_quads(delta, hover)
        .iter()
        .map(|q| q.rect[1])
        .collect();
    let first = *ys.first()?;
    assert!(ys.iter().all(|&y| y == first), "one hovered row: {ys:?}");
    Some(first)
}

/// An offset stored past the rows' end is never kept for growth to release. A
/// shrink pulls it back to the end the table shows, so the regrow that follows
/// (a data tick) leaves the table where it was.
#[test]
fn a_shrink_then_a_regrow_leaves_the_table_where_it_showed() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        20,
        30,
        (0..20_u32).map(Slot::row),
        (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
        &kui_widgets::probe::THEME,
        &[],
    );
    let slots = nodes_of::<ShelfSlot>(&phases);
    let now = Instant::now();
    // 20 rows in 100 points: the end is at 300, slot 15 at the top.
    wheel(
        &mut phases,
        Point::new(50.0, 10.0),
        -1_000.0,
        now,
        &mut delta,
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(15)
    );

    // Shrink to 10 rows: the port shows its end, 100, slot 5 at the top.
    let ten: Vec<u32> = (0..10).collect();
    write_rows(&mut phases, st, &ten, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5)
    );

    // Regrow to 20 rows: still at 100, slot 5 at the top (an offset of 300
    // kept from before the shrink would jump back to slot 15).
    let twenty: Vec<u32> = (0..20).collect();
    write_rows(&mut phases, st, &twenty, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5),
        "a data tick that regrows the rows must not scroll the table"
    );
}

/// An anchored insert into a table that cannot scroll moves nothing, so the
/// pointer and its hover stay on the slot under the pointer; no offset is
/// stored for later growth to release.
#[test]
fn an_anchored_insert_into_a_short_table_keeps_the_hover_under_the_pointer() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        10,
        30,
        (0..3_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    write_rows(&mut phases, st, &[0, 1, 2], &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    let now = Instant::now();
    // The pointer over slot 1 (screen y 50, rows-local 20..40).
    move_to(&mut phases, Point::new(50.0, 50.0), now, &mut delta);
    assert_eq!(hover_y(&phases, &delta), Some(20.0));

    // Two rows above: 5 rows fill the 100-point viewport, which cannot
    // scroll, so the hover stays on slot 1.
    write_rows(&mut phases, st, &[3, 4, 0, 1, 2], &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        hover_y(&phases, &delta),
        Some(20.0),
        "the hover stays on the slot under the pointer"
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 50.0)),
        Some(1)
    );

    // Growth with the pointer still over slot 1: no offset kept from the
    // insert is released (the table stays at its top).
    write_rows(&mut phases, st, &[3, 4, 0, 1, 2, 5, 6, 7, 8, 9], &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(0),
        "the table stays at its top"
    );
}

/// At the end of a full table, an anchored insert that would scroll past the
/// end scrolls to the end only, and the pointer and its hover move by the rows
/// the port really scrolled (none here).
#[test]
fn an_anchored_insert_at_the_end_moves_the_hover_by_the_rows_scrolled() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        12,
        10,
        (0..10_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    let ten: Vec<u32> = (0..10).collect();
    write_rows(&mut phases, st, &ten, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    let now = Instant::now();
    // 10 rows in 100 points: the end is at 100, slot 5 at the top.
    wheel(
        &mut phases,
        Point::new(50.0, 10.0),
        -1_000.0,
        now,
        &mut delta,
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5)
    );
    // The pointer over slot 7 (screen y 70; rows-local 140..160).
    move_to(&mut phases, Point::new(50.0, 70.0), now, &mut delta);
    assert_eq!(hover_y(&phases, &delta), Some(140.0));

    // Two rows above and two gone below: the anchor (key 5) moves to slot
    // 7, which would need offset 140, past the end at 100.
    write_rows(
        &mut phases,
        st,
        &[10, 11, 0, 1, 2, 3, 4, 5, 6, 7],
        &mut delta,
    );
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        hover_y(&phases, &delta),
        Some(140.0),
        "the port cannot scroll: the hover stays on the slot under the pointer"
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 70.0)),
        Some(7)
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5)
    );
    // Nothing past the end is stored: the position is the one drawn (row 5,
    // offset 100), so a smaller viewport later keeps the top row where it
    // is, as W5-2's clamp did.
    let pos = {
        let lease = phases.lease();
        lease.state(st).expect("shelf").table.pos(&lease)
    };
    assert_eq!((pos.row, pos.within), (5, 0.0), "stored as drawn");
    phases.set_viewport(400, 80, 1.0);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5),
        "a smaller viewport keeps the top row"
    );
}

/// A down on a row that a `set_rows` in the same batch removed binds
/// nothing: the slot last painted that key, which is no longer among the
/// rows, so no row is selected or picked, and the click activates nothing.
#[test]
fn a_press_on_a_row_removed_in_the_same_batch_binds_nothing() {
    let (mut phases, st, _, _, _delta) = mount_interactive(
        12,
        10,
        (0..10_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    let slots = nodes_of::<ShelfSlot>(&phases);
    // Position 1 (rows-local 20..40, screen 40..60) shows key 1.
    let at = Point::new(50.0, 50.0);
    assert_eq!(hit_pos(&mut phases, st, &slots, at), Some(1));
    // Key 1 goes, and the press comes with no frame between.
    phases.lease().update(st, |s, marks| {
        s.table
            .set_rows(marks, [0, 2, 3, 4, 5, 6, 7, 8, 9].map(Slot::row));
    });
    let t0 = Instant::now();
    send_click(&mut phases, at, t0, t0 + Duration::from_millis(10));
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    assert_eq!(shelf.table.cursor(&lease).key, None, "nothing selected");
    assert!(shelf.picks.get(&lease).is_empty(), "nothing picked");
    assert!(shelf.hits.get(&lease).is_empty(), "nothing activated");
}

/// In release builds (where a duplicated key is not stopped) the anchor
/// holds the copy nearest where it was, not the first.
#[cfg(not(debug_assertions))]
#[test]
fn a_duplicated_anchor_key_holds_the_nearest_copy() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        12,
        10,
        (0..10_u32).map(Slot::row),
        (400, 80), // head 20 + scroll viewport 60
        &kui_widgets::probe::THEME,
        &[],
    );
    let ten: Vec<u32> = (0..10).collect();
    write_rows(&mut phases, st, &ten, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    let now = Instant::now();
    wheel(&mut phases, Point::new(50.0, 10.0), -100.0, now, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5)
    );
    // Key 5 now shows at positions 0 and 6: 6 is nearest 5. The rows that
    // stay keep their order (5..8 go to 6..9), so this is not read as a
    // re-sort; the first copy would anchor at position 0.
    write_rows(&mut phases, st, &[5, 0, 1, 2, 3, 4, 5, 6, 7, 8], &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(6),
        "the anchor holds the copy of key 5 nearest position 5"
    );
}

/// Columns whose first (the head cell's) drops first.
static HEAD_TIER_COLS: [Col; 2] = [
    Col {
        id: 0,
        title: "TAG",
        chars: 6,
        align: Align::Min,
        priority: 1,
    },
    Col {
        id: 2,
        title: "AMT",
        chars: 6,
        align: Align::Max,
        priority: 0,
    },
];

/// A 6-slot table of `cols` with `actions` showing `rows`, at `width` x
/// 200, with its scrollbar.
fn mount_cols(
    cols: &'static [Col],
    actions: &'static [RowAction],
    rows: Vec<Slot>,
    width: u32,
) -> (Phases, NodeId, Vec<NodeId>, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(width, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 6, 20.0),
            rows: (0..6_i64)
                .map(|i| cx.local(Product::new(1_000 + i)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            acts: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, rows);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols,
        actions,
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: None,
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    let table = nodes_of::<TableBody<Shelf, Product>>(&phases)[0];
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    (phases, table, slots, delta)
}

/// The head cell is column 0's. While a tier hides column 0, a row with a head
/// draws its own figure in the first visible column, as a row without one does,
/// and a keyless row with a head draws nothing.
#[test]
fn a_tier_that_hides_column_0_hides_the_head_cell() {
    let head = Cell::Text(InlineText::from_str_truncating("HD"), Tone::Plain);
    let rows = vec![
        Slot::row_with_head(0, head),
        Slot::row(1),
        Slot::row_with_head(NO_KEY, head),
    ];
    // Wide: both columns, the head cell in column 0.
    let (phases, table, slots, mut delta) = mount_cols(&HEAD_TIER_COLS, &[], rows.clone(), 400);
    assert_eq!(tier_mask(&phases, table), 0b11);
    delta.reset();
    phases.replay(&mut delta);
    assert!(
        !segment_glyphs(&delta, slots[2]).is_empty(),
        "positive control: the keyless row draws its head in column 0"
    );

    // Narrow: column 0 (priority 1) drops, AMT ("100") stays.
    let (phases, table, slots, mut delta) = mount_cols(&HEAD_TIER_COLS, &[], rows, 80);
    assert_eq!(tier_mask(&phases, table), 0b10);
    delta.reset();
    phases.replay(&mut delta);
    let with_head = segment_glyphs(&delta, slots[0]).len();
    let without = segment_glyphs(&delta, slots[1]).len();
    assert_eq!(
        (with_head, without),
        (3, 3),
        "both rows draw their amount, \"100\": no head cell in column 1"
    );
    assert!(
        segment_glyphs(&delta, slots[2]).is_empty(),
        "the keyless row's head is column 0's, which is hidden"
    );
}

/// With its scrollbar, the action keys end left of the bar (`x1 <= W - inset -
/// thickness`), and a press on the shown bar reaches no row; with the bar not
/// shown (rows fit), a press there selects the row.
#[test]
fn the_rail_keeps_clear_of_the_scrollbar_and_its_presses() {
    // Probe metrics: inset 2, thickness 6, so the bar's zone is [392, 400].
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        40,
        30,
        (0..20_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &ACTIONS,
    );
    let now = Instant::now();
    move_to(&mut phases, Point::new(20.0, 50.0), now, &mut delta);
    let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
    let keys_x1 = segment_quads(&delta, hover)
        .iter()
        .filter(|q| q.rect[0] > 0.0)
        .map(|q| q.rect[2])
        .fold(f32::MIN, f32::max);
    assert!(
        keys_x1 > 300.0 && keys_x1 <= 392.0,
        "the last key ends left of the bar: {keys_x1}"
    );

    // A press on the bar (rows overflow, so it shows) selects nothing.
    send_click(
        &mut phases,
        Point::new(396.0, 50.0),
        now + Duration::from_millis(10),
        now + Duration::from_millis(20),
    );
    {
        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        assert!(shelf.picks.get(&lease).is_empty(), "no pick from the bar");
        assert!(shelf.acts.get(&lease).is_empty(), "no action from the bar");
        assert_eq!(shelf.table.cursor(&lease).key, None);
    }

    // Three rows fit: no bar, and the same press selects row 1.
    let (mut phases, st, _, _, _) = mount_interactive(
        3,
        30,
        (0..3_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &ACTIONS,
    );
    send_click(
        &mut phases,
        Point::new(396.0, 50.0),
        now + Duration::from_millis(10),
        now + Duration::from_millis(20),
    );
    let lease = phases.lease();
    let shelf = lease.state(st).expect("shelf");
    assert_eq!(
        shelf.picks.get(&lease).len(),
        1,
        "with no bar, the row takes the press"
    );
    assert_eq!(shelf.table.cursor(&lease).key, Some(1));
}

/// Below one column and the rail, the rail stays inside the row (every glyph
/// starts inside the width), and the column is cut to the room left of the
/// rail: its figures, or its overflow mark, start left of the rail's leading
/// pad.
#[test]
fn below_one_column_and_the_rail_the_tracks_stay_inside_the_row() {
    // One 6-character column and ACTIONS: the rail is 6 + 36 + 4 + 24 + 24
    // + 12 = 106 points wide.
    let rows: Vec<Slot> = (0..6_u32).map(Slot::row).collect();
    let (mut phases, _, slots, mut delta) = mount_cols(&BASE_COLS[..1], &ACTIONS, rows, 200);
    let mut seen_cut = false;
    for w in (107..=170_u32).rev().step_by(3) {
        phases.set_viewport(w, 200, 1.0);
        delta.reset();
        phases.frame(false, &mut delta);
        delta.reset();
        phases.replay(&mut delta);
        let rail_x0 = w as f32 - 106.0;
        for &slot in &slots {
            for g in segment_glyphs(&delta, slot) {
                let x = g.origin[0];
                assert!(
                    (0.0..w as f32).contains(&x),
                    "width {w}: a glyph at x {x} lies outside the row"
                );
                // Left of the first key (rail_x0 + 6): the column's glyphs.
                if x < rail_x0 + 6.0 {
                    assert!(
                        x < rail_x0,
                        "width {w}: a figure glyph at x {x} runs into the rail at {rail_x0}"
                    );
                    seen_cut |= rail_x0 < 60.0;
                }
            }
        }
    }
    assert!(seen_cut, "the sweep drew a cut column");
}

kui_core::state! {
    struct Gate {
        shown: Local<u8>,
    }
}

/// Shows shelf 0, shelf 1, or (any other value) no table, as `Gate::shown`
/// says; the table's actions write to the shelf it shows.
#[derive(PartialEq)]
struct GatedScreen {
    gate: StateId<Gate>,
    shelves: [StateId<Shelf>; 2],
    figures: StyleId,
    text: StyleId,
}

impl Component for GatedScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let shown = *ui.read(&ui.state(self.gate).shown);
        let Some(&st) = self.shelves.get(usize::from(shown)) else {
            return;
        };
        let source = Source::keyed(Shelf::table(st), shelf_row);
        ui.add(
            Table::new(&BASE_COLS, source, shelf_cell, shelf_ink)
                .styles(self.figures, self.text)
                .on_pick(Action::new(st, (), on_pick))
                .on_activate(Action::new(st, (), on_activate))
                .on_action(Action::new(st, (), on_action)),
        );
    }
}

/// Two shelves of 12 rows, 10 slots each showing keys 0..10 of 12, behind
/// a gate showing shelf 0, at 400 x 120 (5 rows in view).
fn mount_gated() -> (Phases, StateId<Gate>, [StateId<Shelf>; 2], FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 120, 1.0);
    let (themes, gate, shelves) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let gate = lease.insert_state(|cx| Gate { shown: cx.local(0) });
        let shelves = [0, 1].map(|_| {
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 10, 20.0),
                rows: (0..12_i64)
                    .map(|i| cx.local(Product::new(1_000 + i)))
                    .collect(),
                picks: cx.local(Vec::new()),
                hits: cx.local(Vec::new()),
                acts: cx.local(Vec::new()),
            });
            lease.update(st, |s, marks| {
                s.table.set_rows(marks, (0..10_u32).map(Slot::row));
            });
            st
        });
        (themes, gate, shelves)
    };
    let mut phases = unrooted.root(themes.root(GatedScreen {
        gate,
        shelves,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, gate, shelves, delta)
}

fn set_gate(phases: &mut Phases, gate: StateId<Gate>, shown: u8, delta: &mut FrameDelta) {
    phases
        .lease()
        .update(gate, |g, marks| g.shown.set(marks, shown));
    delta.reset();
    phases.frame(false, delta);
}

/// Hover slot 1 of shelf A, take A off the table (`away`: 1 swaps the
/// mounted table to shelf B, 2 unmounts it), move the pointer to where the
/// head is, and show A again. A dropped its pointer slot and hover as it
/// left (an unmounted table's hovered slot hears `Leave`; a swap's
/// Place forgets the old source's), and the first Place that shows it
/// again drops any left. It draws no hover the pointer is not over, and an
/// insert with the pointer elsewhere shows the new rows at the top.
fn a_table_shown_again_forgets_its_old_pointer(away: u8) {
    let (mut phases, gate, [a, _], mut delta) = mount_gated();
    let now = Instant::now();
    move_to(&mut phases, Point::new(50.0, 50.0), now, &mut delta);
    assert_eq!(
        hover_y(&phases, &delta),
        Some(20.0),
        "away {away}: positive control: slot 1 is hovered"
    );

    set_gate(&mut phases, gate, away, &mut delta);
    move_to(
        &mut phases,
        Point::new(50.0, 10.0),
        now + Duration::from_millis(10),
        &mut delta,
    );
    set_gate(&mut phases, gate, 0, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        hover_y(&phases, &delta),
        None,
        "away {away}: A draws no hover"
    );

    // Two rows above at offset 0, the pointer over the head: no anchor.
    let rows = [10, 11, 0, 1, 2, 3, 4, 5, 6, 7];
    write_rows(&mut phases, a, &rows, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    assert_eq!(
        hit_pos(&mut phases, a, &slots, Point::new(50.0, 30.0)),
        Some(0),
        "away {away}: the new top row shows: the table is at offset 0"
    );
}

/// An unmounted table's hovered slot hears `Leave`; remounted, the
/// table shows no pointer of its last mount.
#[test]
fn a_remounted_table_forgets_the_pointer_of_its_last_mount() {
    a_table_shown_again_forgets_its_old_pointer(2);
}

/// A source swapped away gets no `Leave` (its node stays): the swap's Place
/// forgets its pointer, and swapped back on the same mount it shows none.
#[test]
fn a_source_swapped_back_forgets_the_pointer_it_had() {
    a_table_shown_again_forgets_its_old_pointer(1);
}

/// Hover slot 1 of shelf A, take A off the table (`away` as above),
/// and write two rows above A's top while it is not shown, the pointer
/// still where it was, with no input between: only the host's re-test
/// after the frame, which runs after every present. A's pointer went as it
/// left (the unmount's `Leave` comes at that re-test; a swap's Place
/// forgets it), so the write anchors on nothing: shown again, A is at
/// offset 0 with the new top row in view. Before a gone node heard its `Leave`, the write anchored
/// on the stale pointer and A came back scrolled until the user scrolled.
fn a_write_while_away_anchors_on_nothing(away: u8) {
    let (mut phases, gate, [a, _], mut delta) = mount_gated();
    let now = Instant::now();
    move_to(&mut phases, Point::new(50.0, 50.0), now, &mut delta);
    assert_eq!(
        hover_y(&phases, &delta),
        Some(20.0),
        "away {away}: positive control: slot 1 is hovered"
    );

    set_gate(&mut phases, gate, away, &mut delta);
    // The host's re-test after the frame's present.
    phases.rehover(now + Duration::from_millis(10));
    let rows = [10, 11, 0, 1, 2, 3, 4, 5, 6, 7];
    write_rows(&mut phases, a, &rows, &mut delta);
    set_gate(&mut phases, gate, 0, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    assert_eq!(
        hit_pos(&mut phases, a, &slots, Point::new(50.0, 30.0)),
        Some(0),
        "away {away}: the new top row shows: the table is at offset 0"
    );
}

/// A write to an unmounted table does not anchor on the pointer it
/// had when it unmounted.
#[test]
fn a_write_while_unmounted_anchors_on_nothing() {
    a_write_while_away_anchors_on_nothing(2);
}

/// A write to a source swapped away does not anchor on the pointer
/// it had when the swap took it off the table.
#[test]
fn a_write_while_swapped_away_anchors_on_nothing() {
    a_write_while_away_anchors_on_nothing(1);
}

/// A click binds the table it was made on. Two clicks on one slot with the
/// table's source swapped between them activate nothing; a third, on the new
/// source's row, does.
#[test]
fn a_source_swap_between_two_clicks_activates_nothing() {
    let (mut phases, gate, [a, b], mut delta) = mount_gated();
    let t0 = Instant::now();
    let body = Point::new(20.0, 50.0);
    let hits = |phases: &mut Phases| {
        let lease = phases.lease();
        [a, b].map(|st| lease.state(st).expect("shelf").hits.get(&lease).len())
    };
    send_click(&mut phases, body, t0, t0 + Duration::from_millis(10));
    set_gate(&mut phases, gate, 1, &mut delta);
    send_click(
        &mut phases,
        body,
        t0 + Duration::from_millis(100),
        t0 + Duration::from_millis(110),
    );
    assert_eq!(hits(&mut phases), [0, 0], "a swap between two clicks");

    send_click(
        &mut phases,
        body,
        t0 + Duration::from_millis(200),
        t0 + Duration::from_millis(210),
    );
    assert_eq!(
        hits(&mut phases),
        [0, 1],
        "positive control: two clicks on the new source activate its row"
    );
}

/// A double click cannot start on a blank row, whether the row turns live
/// between the clicks (one key) or another key's live row takes the slot (two
/// keys).
#[test]
fn a_double_click_cannot_start_on_a_blank_row() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        10,
        6,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_widgets::probe::THEME,
        &[],
    );
    let t0 = Instant::now();
    let at = |ms: u64| t0 + Duration::from_millis(ms);
    // Slot 2's body: y = head 20 + 2 * 20 + 10.
    let body = Point::new(20.0, 70.0);
    let set_level = |phases: &mut Phases, delta: &mut FrameDelta, key: usize, level: Level| {
        phases.lease().update(st, |s, marks| {
            s.rows[key].edit(marks, |r| r.level = level);
        });
        delta.reset();
        phases.frame(false, delta);
    };
    let hits = |phases: &mut Phases| {
        let lease = phases.lease();
        lease.state(st).expect("shelf").hits.get(&lease).len()
    };

    // Blank to live: a click on key 2 (live); much later one while it is
    // blank, then one once it is live again.
    send_click(&mut phases, body, at(0), at(10));
    set_level(&mut phases, &mut delta, 2, Level::Blank);
    send_click(&mut phases, body, at(2_000), at(2_010));
    set_level(&mut phases, &mut delta, 2, Level::Live);
    send_click(&mut phases, body, at(2_150), at(2_160));
    assert_eq!(hits(&mut phases), 0, "blank to live activates nothing");

    // B blank to A live: a click on key 2; much later one on key 3 (blank)
    // in slot 2, then one on key 2 (live) back in slot 2.
    send_click(&mut phases, body, at(5_000), at(5_010));
    set_level(&mut phases, &mut delta, 3, Level::Blank);
    write_rows(&mut phases, st, &[0, 1, 3, 2, 4, 5], &mut delta);
    send_click(&mut phases, body, at(8_000), at(8_010));
    write_rows(&mut phases, st, &[0, 1, 2, 3, 4, 5], &mut delta);
    send_click(&mut phases, body, at(8_150), at(8_160));
    assert_eq!(hits(&mut phases), 0, "B blank to A live activates nothing");

    // Positive control: a double click on a live row activates.
    send_click(&mut phases, body, at(11_000), at(11_010));
    send_click(&mut phases, body, at(11_150), at(11_160));
    assert_eq!(hits(&mut phases), 1, "a double click on a live row");
}

/// The hover node's quads in what the window holds now.
fn held_hover_quads(phases: &mut Phases, delta: &mut FrameDelta) -> Vec<QuadRec> {
    delta.reset();
    phases.replay(delta);
    let hover = nodes_of::<HoverBody<Shelf, Product>>(phases)[0];
    segment_quads(delta, hover)
}

fn button(phases: &mut Phases, down: bool, button: PointerButton, at: Point, now: Instant) {
    let mut pending = Pending::new();
    let stamp = Stamp::at(now);
    let modifiers = Modifiers::NONE;
    pending.push(if down {
        Input::Down {
            button,
            at,
            modifiers,
            stamp,
        }
    } else {
        Input::Up {
            button,
            at,
            modifiers,
            stamp,
        }
    });
    phases.dispatch(&mut pending, now);
}

/// Under Soft Rubber, whose pressed row and keys draw otherwise than hovered
/// ones, the pressed look is the hover rect's bit. A primary press made while
/// another button is held gets no click, and the row it left draws hovered, not
/// pressed, under a pointer moving with no button down.
#[test]
fn a_press_that_gets_no_click_leaves_no_pressed_look() {
    let (mut phases, _, _, _, mut delta) = mount_interactive(
        10,
        6,
        (0..6_u32).map(Slot::row),
        (400, 200),
        &kui_theme_rubber::THEME,
        &ACTIONS,
    );
    let now = Instant::now();
    let row = Point::new(20.0, 50.0);
    move_to(&mut phases, row, now, &mut delta);
    let hovered = held_hover_quads(&mut phases, &mut delta);

    button(&mut phases, true, PointerButton::Secondary, row, now);
    button(&mut phases, true, PointerButton::Primary, row, now);
    delta.reset();
    phases.frame(false, &mut delta);
    assert_ne!(
        held_hover_quads(&mut phases, &mut delta),
        hovered,
        "positive control: the pressed row draws otherwise"
    );
    button(&mut phases, false, PointerButton::Primary, row, now);
    button(&mut phases, false, PointerButton::Secondary, row, now);
    move_to(&mut phases, Point::new(24.0, 50.0), now, &mut delta);
    assert_eq!(
        held_hover_quads(&mut phases, &mut delta),
        hovered,
        "with no button down the row draws hovered"
    );
}

/// Under Soft Rubber, whose pressed keys draw otherwise than idle ones, while a
/// key is pressed, only that key draws pressed, and only under the pointer. A
/// press on key 20 that moves (inside the drag slop) onto key 21, flush beside
/// it, draws as a press on the row's body does: the row pressed, every key
/// idle.
#[test]
fn a_pressed_key_alone_draws_pressed() {
    let pressed_at = |down: Point, then: Point| {
        let (mut phases, _, _, _, mut delta) = mount_interactive(
            10,
            6,
            (0..6_u32).map(Slot::row),
            (400, 200),
            &kui_theme_rubber::THEME,
            &ACTIONS,
        );
        let now = Instant::now();
        move_to(&mut phases, down, now, &mut delta);
        button(&mut phases, true, PointerButton::Primary, down, now);
        move_to(&mut phases, then, now, &mut delta);
        held_hover_quads(&mut phases, &mut delta)
    };
    // Row 1 (y 50); key 20 ("A") spans [340, 364], key 21 ("D") [364, 388].
    let on_body = pressed_at(Point::new(200.0, 50.0), Point::new(202.0, 50.0));
    let on_20 = pressed_at(Point::new(362.0, 50.0), Point::new(363.0, 50.0));
    let onto_21 = pressed_at(Point::new(362.0, 50.0), Point::new(365.0, 50.0));
    assert_ne!(
        on_20, on_body,
        "positive control: the pressed key draws pressed under the pointer"
    );
    assert_eq!(onto_21, on_body, "the key beside it does not draw pressed");
}

/// MT-13 test 2 case (c), anchored: on a table scrolled to 40, a press on a
/// micro key or on a row body (the second of a double click), then three rows
/// inserted above. The anchor keeps the pressed row (key 2) under the
/// pointer, on its own slot (slots are keyed, W6a-1), so the release fires
/// that key's action, or the double click activates it, and the key selected
/// at the down stays selected. Before W6a-1 the slot under the pointer showed
/// another row by the release, and the release fired nothing.
#[test]
fn an_anchored_insert_between_down_and_up_keeps_the_pressed_row() {
    for x in [318.0_f32, 20.0] {
        let (mut phases, st, _, _, mut delta) = mount_interactive(
            20,
            20,
            (0..12_u32).map(Slot::row),
            (400, 120),
            &kui_widgets::probe::THEME,
            &ACTIONS,
        );
        let twelve: Vec<u32> = (0..12).collect();
        write_rows(&mut phases, st, &twelve, &mut delta);
        let slots = nodes_of::<ShelfSlot>(&phases);
        let t0 = Instant::now();
        wheel(&mut phases, Point::new(50.0, 10.0), -40.0, t0, &mut delta);
        // Slot 2 (key 2) at the viewport's top, screen y 20..40.
        assert_eq!(
            hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
            Some(2)
        );

        let at = Point::new(x, 30.0);
        let t = t0 + Duration::from_millis(500);
        if x < 100.0 {
            send_click(&mut phases, at, t, t + Duration::from_millis(10));
        }
        let t = t + Duration::from_millis(100);
        move_to(&mut phases, at, t, &mut delta);
        button(&mut phases, true, PointerButton::Primary, at, t);
        let rows: Vec<u32> = [17, 18, 19].into_iter().chain(0..12).collect();
        write_rows(&mut phases, st, &rows, &mut delta);
        assert_eq!(
            hit_pos(&mut phases, st, &slots, at),
            Some(5),
            "x {x}: the anchor keeps key 2 (now position 5) under the pointer"
        );
        phases.rehover(t + Duration::from_millis(10));
        button(
            &mut phases,
            false,
            PointerButton::Primary,
            at,
            t + Duration::from_millis(20),
        );

        let lease = phases.lease();
        let shelf = lease.state(st).expect("shelf");
        let acts: Vec<u32> = shelf.acts.get(&lease).iter().map(|a| a.key).collect();
        let hits: Vec<u32> = shelf.hits.get(&lease).iter().map(|h| h.key).collect();
        if x < 100.0 {
            assert!(acts.is_empty(), "x {x}: no RowAct");
            assert_eq!(hits, [2], "x {x}: the double click activates key 2");
        } else {
            assert_eq!(acts, [2], "x {x}: the micro key fires for key 2");
            assert!(hits.is_empty(), "x {x}: no RowHit");
        }
        assert_eq!(shelf.table.cursor(&lease).key, Some(2), "x {x}");
    }
}

/// Two anchored `set_rows` in one update, each inserting two rows above a
/// table scrolled to its end, keep the old top row at the top: the second
/// reads the offset the first stored, against the first's rows, not the
/// extent the port last placed.
#[test]
fn two_anchored_set_rows_in_one_update_keep_the_top_row() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        20,
        20,
        (0..10_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    let ten: Vec<u32> = (0..10).collect();
    write_rows(&mut phases, st, &ten, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    wheel(
        &mut phases,
        Point::new(50.0, 10.0),
        -1_000.0,
        Instant::now(),
        &mut delta,
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5),
        "positive control: key 5 at the top"
    );
    phases.lease().update(st, |s, marks| {
        let first: Vec<u32> = [10, 11].into_iter().chain(0..10).collect();
        s.table.set_rows(marks, first.into_iter().map(Slot::row));
        let second: Vec<u32> = [12, 13, 10, 11].into_iter().chain(0..10).collect();
        s.table.set_rows(marks, second.into_iter().map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(9),
        "key 5 (now position 9) stays at the top"
    );
}

/// A long press ends the press it started on. With a `GESTURES` node on
/// the hover chain, a press held 500 ms on key 20 fires a long press: no
/// key draws pressed after it, and the release fires no `RowAct`. Control:
/// with no `GESTURES` node, the same held press draws the key pressed and
/// its release fires it.
#[test]
fn a_long_press_ends_the_press_it_started_on() {
    let run = |gestures: bool| {
        let (mut phases, st, _, _, mut delta) = mount_interactive(
            10,
            6,
            (0..6_u32).map(Slot::row),
            (400, 200),
            &kui_theme_rubber::THEME,
            &ACTIONS,
        );
        // Row 1 (y 50); key 20 ("A") spans [340, 364].
        let at = Point::new(352.0, 50.0);
        let slot = phases.hit(at).expect("a slot under key 20");
        if gestures {
            let flags = phases.nodes().node(slot).expect("slot node").flags();
            phases
                .lease()
                .set_flags(slot, flags | NodeFlags::GESTURES)
                .expect("slot flags");
        }
        let t0 = Instant::now();
        move_to(&mut phases, at, t0, &mut delta);
        let idle = held_hover_quads(&mut phases, &mut delta);
        button(&mut phases, true, PointerButton::Primary, at, t0);
        // Past the long press's deadline: it fires first (when armed).
        let held = t0 + Duration::from_millis(600);
        move_to(&mut phases, at, held, &mut delta);
        let after_hold = held_hover_quads(&mut phases, &mut delta);
        button(&mut phases, false, PointerButton::Primary, at, held);
        let lease = phases.lease();
        let acts = lease.state(st).expect("shelf").acts.get(&lease).len();
        (after_hold == idle, acts)
    };
    assert_eq!(
        run(false),
        (false, 1),
        "positive control: the held key draws pressed, and its release fires it"
    );
    assert_eq!(
        run(true),
        (true, 0),
        "after a long press no key draws pressed and the release fires nothing"
    );
}

/// Nine row actions: one more than a slot has key tracks.
static NINE_ACTIONS: [RowAction; 9] = [
    RowAction::new(1, "1"),
    RowAction::new(2, "2"),
    RowAction::new(3, "3"),
    RowAction::new(4, "4"),
    RowAction::new(5, "5"),
    RowAction::new(6, "6"),
    RowAction::new(7, "7"),
    RowAction::new(8, "8"),
    RowAction::new(9, "9"),
];

/// A ninth row action stops where its table is built: a slot holds at
/// most 8 key tracks.
#[test]
#[should_panic(expected = "at most 8 row actions (Table::row_actions)")]
fn a_ninth_row_action_stops_where_the_table_is_built() {
    let _ = mount_interactive(
        4,
        4,
        (0..4_u32).map(Slot::row),
        (600, 120),
        &kui_widgets::probe::THEME,
        &NINE_ACTIONS,
    );
}

/// The control: eight row actions build and mount.
#[test]
fn eight_row_actions_mount() {
    let _ = mount_interactive(
        4,
        4,
        (0..4_u32).map(Slot::row),
        (600, 120),
        &kui_widgets::probe::THEME,
        &NINE_ACTIONS[..8],
    );
}

/// Wheel to the end, then insert 2 rows above and then 2 more in one update:
/// the key at the top (5) stays at the top, in slot 9. The second
/// `set_rows` reads the first one's rows, not the extent the port last
/// placed.
#[test]
fn two_anchored_set_rows_in_one_update_keep_the_top_key() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        20,
        20,
        (0..10_u32).map(Slot::row),
        (400, 120),
        &kui_widgets::probe::THEME,
        &[],
    );
    let ten: Vec<u32> = (0..10).collect();
    write_rows(&mut phases, st, &ten, &mut delta);
    let slots = nodes_of::<ShelfSlot>(&phases);
    wheel(
        &mut phases,
        Point::new(50.0, 10.0),
        -1_000.0,
        Instant::now(),
        &mut delta,
    );
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(5),
        "key 5 at the top"
    );
    phases.lease().update(st, |s, marks| {
        let first: Vec<u32> = [10, 11].into_iter().chain(0..10).collect();
        s.table.set_rows(marks, first.into_iter().map(Slot::row));
        let second: Vec<u32> = [12, 13, 10, 11].into_iter().chain(0..10).collect();
        s.table.set_rows(marks, second.into_iter().map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        hit_pos(&mut phases, st, &slots, Point::new(50.0, 30.0)),
        Some(9),
        "key 5, now at position 9, stays at the top"
    );
}

/// How a table reaches the end of its rows.
#[derive(Clone, Copy, Debug)]
enum ToTheEnd {
    /// A wheel past the end: the port clamps to the end it placed.
    Wheel,
    /// Selecting the last row: its reveal clamps to the table's own end.
    SelectLast,
    /// Selecting the last row before the first frame: the port applies the
    /// pending reveal against the content it places.
    SelectLastFirst,
}

/// The (Props, Paint, Place) visits of an unchanged `set_rows` on a 7-row
/// table of `row_h` points under a 100-point port, after it reaches its end
/// by `how`.
fn unchanged_set_rows_at_the_end(row_h: f32, how: ToTheEnd) -> (u64, u64, u64) {
    let styles = make_styles();
    let config = Config {
        nodes: 2_500,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 120, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 10, row_h),
            rows: (0..10_i64)
                .map(|i| cx.local(Product::new(1_000 + i * 5)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            acts: cx.local(Vec::new()),
        });
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..7_u32).map(Slot::row));
            if matches!(how, ToTheEnd::SelectLastFirst) {
                assert_eq!(s.table.select(marks, Some(6), 0), Shown::Yes(6));
            }
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols: &BASE_COLS,
        actions: &[],
        empty: "",
        figures: styles.figures,
        text: styles.text,
        alerts: false,
        head_height: None,
        on_pick: (),
        on_activate: (),
        on_action: (),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    match how {
        ToTheEnd::SelectLastFirst => {}
        ToTheEnd::Wheel => wheel(
            &mut phases,
            Point::new(50.0, 60.0),
            -1_000.0,
            Instant::now(),
            &mut delta,
        ),
        ToTheEnd::SelectLast => {
            phases.lease().update(st, |s, marks| {
                assert_eq!(s.table.select(marks, Some(6), 0), Shown::Yes(6));
            });
            delta.reset();
            phases.frame(false, &mut delta);
        }
    }
    let before = phases.visits();
    phases.lease().update(st, |s, marks| {
        s.table.set_rows(marks, (0..7_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    (v.lane(PROPS), v.lane(PAINT), v.lane(PLACE))
}

/// The table's own end is the port's to the pixel: at a row height whose
/// rows end between device pixels (20.2 rounds the content down, 20.4 up),
/// an unchanged `set_rows` after a wheel to the end or a reveal of the last
/// row (made after the first frame or before it) writes no offset, as at a
/// whole row height.
#[test]
fn an_unchanged_set_rows_at_the_end_writes_nothing_at_a_fractional_row_height() {
    for how in [
        ToTheEnd::Wheel,
        ToTheEnd::SelectLast,
        ToTheEnd::SelectLastFirst,
    ] {
        for row_h in [20.0, 20.2, 20.4] {
            assert_eq!(
                unchanged_set_rows_at_the_end(row_h, how),
                (0, 0, 0),
                "{how:?} at row_h {row_h}"
            );
        }
    }
}

/// One short column: alone, it is clamped left of the keys at a narrow
/// width and its title is cut to fewer characters and three dots, more
/// glyphs than the title has bytes.
static ONE_COL: [Col; 1] = [Col {
    id: 0,
    title: "LOW",
    chars: 6,
    align: Align::Max,
    priority: 0,
}];

/// Under Soft Rubber, whose looks draw the most records, every table node
/// paints inside the reserve it declared at mount, and no chunk moves:
/// a selected, a stale and an alerting row with actions; the hover, a
/// grouped key hovered and pressed; the head at every width down to the
/// narrowest, where one column is left and its title is cut (the
/// one-column table's reserve holds its title's bytes and 2 glyphs); and
/// the empty line.
#[test]
fn every_table_node_paints_inside_its_reserve_under_soft_rubber() {
    paints_inside_its_reserve(&BASE_COLS);
    paints_inside_its_reserve(&ONE_COL);
}

/// [`every_table_node_paints_inside_its_reserve_under_soft_rubber`] for a
/// table of `cols`.
#[allow(clippy::too_many_lines)]
fn paints_inside_its_reserve(cols: &'static [Col]) {
    let styles = make_styles();
    let config = Config {
        nodes: 2_500,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_theme_rubber::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 8, 20.0),
            rows: (0..10_i64)
                .map(|i| cx.local(Product::new(1_000 + i * 5)))
                .collect(),
            picks: cx.local(Vec::new()),
            hits: cx.local(Vec::new()),
            acts: cx.local(Vec::new()),
        });
        // Six rows of the ten.
        lease.update(st, |s, marks| {
            s.table.set_rows(marks, (0..6_u32).map(Slot::row));
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(st), shelf_row);
    let mut phases = unrooted.root(themes.root(InteractiveScreen {
        source,
        cols,
        actions: &ACTIONS,
        empty: "Nothing to show yet",
        figures: styles.figures,
        text: styles.text,
        alerts: true,
        head_height: None,
        on_pick: Action::new(st, (), on_pick),
        on_activate: Action::new(st, (), on_activate),
        on_action: Action::new(st, (), on_action),
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    let moves = phases.paint_stats().chunk_moves;
    let cols_n = cols.len();
    let check = |phases: &Phases, what: &str| {
        let what = format!("{cols_n} columns, {what}");
        let stats = phases.paint_stats();
        assert_eq!(
            stats.over_reserve, 0,
            "{what}: a node drew past its reserve"
        );
        assert_eq!(stats.chunk_moves, moves, "{what}: a chunk moved");
    };
    check(&phases, "mount");

    // Row 1 selected, row 2 stale, row 3 alerting, each with its actions.
    let deadline = FrameInstant::from_input(Instant::now() + Duration::from_mins(1));
    phases.lease().update(st, |s, marks| {
        assert_eq!(s.table.select(marks, Some(1), 0), Shown::Yes(1));
        s.rows[2].edit(marks, |r| r.level = Level::Stale);
        s.rows[3].edit(marks, |r| r.alert_until = Some(deadline));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    check(&phases, "selected, stale and alerting rows");

    // Row 1's body hovered, then its grouped key 20 ([340, 364]) hovered,
    // pressed and released.
    let now = Instant::now();
    move_to(&mut phases, Point::new(200.0, 50.0), now, &mut delta);
    check(&phases, "row hovered");
    let key = Point::new(352.0, 50.0);
    move_to(&mut phases, key, now, &mut delta);
    check(&phases, "grouped key hovered");
    button(&mut phases, true, PointerButton::Primary, key, now);
    delta.reset();
    phases.frame(false, &mut delta);
    check(&phases, "grouped key pressed");
    button(&mut phases, false, PointerButton::Primary, key, now);
    delta.reset();
    phases.frame(false, &mut delta);
    check(&phases, "grouped key released");

    // Every width down to the narrowest, 2 device pixels at a time:
    // columns drop by tier, and the last one shown is cut.
    for width in (100..=400_u32).rev().step_by(2) {
        phases.set_viewport(width, 200, 1.0);
        delta.reset();
        phases.frame(false, &mut delta);
        check(&phases, &format!("width {width}"));
    }
    phases.set_viewport(400, 200, 1.0);
    delta.reset();
    phases.frame(false, &mut delta);
    check(&phases, "width 400 again");

    // The empty line.
    write_rows(&mut phases, st, &[], &mut delta);
    check(&phases, "empty");
}

/// Write `rows`, saying what changed, and run a frame.
fn write_rows_as(
    phases: &mut Phases,
    st: StateId<Shelf>,
    rows: &[u32],
    change: RowsChange,
    delta: &mut FrameDelta,
) {
    phases.lease().update(st, |s, marks| {
        s.table
            .set_rows_as(marks, rows.iter().copied().map(Slot::row), change);
    });
    delta.reset();
    phases.frame(false, delta);
}

/// An app-ordered table told of a filter ([`RowsChange::Filtered`]): with
/// no row in view left, it goes to its cursor's row, else to the top; one
/// that stayed keeps its place. A shift keeps the position, as before.
///
/// Breaks if a said filter leaves the view at the end of what is left.
#[test]
fn a_said_filter_shows_the_first_rows_left() {
    // Row 1,003 is in view; of the other list row 1,005 is the first below.
    let in_view: Vec<u32> = (0..2_000).filter(|k| k % 10 == 3).collect();
    let below: Vec<u32> = (0..2_000).filter(|k| k % 10 == 5).collect();
    // The rows written, how the change is told, the cursor's row, the top.
    let few: Vec<u32> = (0..20).collect();
    for (rows, change, cursor, want) in [
        (&few, RowsChange::Filtered, None, 0),
        (&few, RowsChange::Filtered, Some(15), 13),
        (&few, RowsChange::Shifted, None, 15),
        (&in_view, RowsChange::Filtered, None, 97),
        (&below, RowsChange::Filtered, None, 0),
        (&below, RowsChange::Shifted, None, 95),
    ] {
        let (mut phases, st, _, _, mut delta) = mount_interactive(
            2_000,
            24,
            (0..2_000_u32).map(Slot::row),
            (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
            &kui_widgets::probe::THEME,
            &[],
        );
        if let Some(key) = cursor {
            phases.lease().update(st, |s, marks| {
                let _ = s.table.select(marks, Some(key), 0);
            });
        }
        // To the top (the select scrolled), then 1,000 rows down.
        for dy in [1.0e9, -20_000.0] {
            let at = Point::new(50.0, 10.0);
            wheel(&mut phases, at, dy, Instant::now(), &mut delta);
        }
        let top = |phases: &mut Phases| {
            let lease = phases.lease();
            lease.state(st).expect("shelf").table.pos(&lease).row
        };
        assert_eq!(top(&mut phases), 1_000, "control: scrolled");
        write_rows_as(&mut phases, st, rows, change, &mut delta);
        assert_eq!(top(&mut phases), want, "{change:?}, cursor {cursor:?}");
    }
}

/// The cursor's row, which the app's own filter took out, comes into view
/// when the filter goes, the view at the top.
///
/// Breaks if an app-ordered table forgets which row was selected.
#[test]
fn a_said_filter_cleared_shows_a_hidden_cursor() {
    let (mut phases, st, _, _, mut delta) = mount_interactive(
        2_000,
        24,
        (0..2_000_u32).map(Slot::row),
        (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
        &kui_widgets::probe::THEME,
        &[],
    );
    phases.lease().update(st, |s, marks| {
        let _ = s.table.select(marks, Some(1_200), 0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let few: Vec<u32> = (0..20).collect();
    let all: Vec<u32> = (0..2_000).collect();
    let top = |phases: &mut Phases| {
        let lease = phases.lease();
        lease.state(st).expect("shelf").table.pos(&lease).row
    };
    write_rows_as(&mut phases, st, &few, RowsChange::Filtered, &mut delta);
    assert_eq!(top(&mut phases), 0, "control: hidden, at the top");
    write_rows_as(&mut phases, st, &all, RowsChange::Filtered, &mut delta);
    assert_eq!(top(&mut phases), 1_198, "5 rows, 2 of them past it");
}

/// An app-ordered table told that its filter is gone keeps the cursor's
/// row where it is on screen; told of a shift, at the top, it shows the top.
///
/// Breaks if a said filter goes by the top row alone.
#[test]
fn a_said_filter_cleared_keeps_the_cursors_row() {
    let hits: Vec<u32> = (0..2_000).filter(|k| k % 100 == 53).collect();
    let all: Vec<u32> = (0..2_000).collect();
    for (change, want) in [(RowsChange::Filtered, 251), (RowsChange::Shifted, 0)] {
        let (mut phases, st, _, _, mut delta) = mount_interactive(
            2_000,
            24,
            hits.iter().copied().map(Slot::row),
            (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
            &kui_widgets::probe::THEME,
            &[],
        );
        // The third hit, row 253, on screen row 2.
        phases.lease().update(st, |s, marks| {
            let _ = s.table.select(marks, Some(253), 0);
        });
        delta.reset();
        phases.frame(false, &mut delta);
        let top = |phases: &mut Phases| {
            let lease = phases.lease();
            lease.state(st).expect("shelf").table.pos(&lease).row
        };
        assert_eq!(top(&mut phases), 0, "control: at the top");
        write_rows_as(&mut phases, st, &all, change, &mut delta);
        assert_eq!(top(&mut phases), want, "{change:?}");
    }
}

/// A caller that says what changed scrolls the same whether the rows
/// fit the pool or not. Row 0 moved to the end shifts every other row up
/// one, with no swap among the rows a 12-slot pool realizes, so `set_rows`
/// alone would read a re-sort only where every row is realized.
#[test]
fn a_said_change_scrolls_alike_whatever_the_pool() {
    for slots in [64_u16, 12] {
        let (mut phases, st, _, _, mut delta) = mount_interactive(
            40,
            slots,
            (0..40_u32).map(Slot::row),
            (400, 120), // head 20 + scroll viewport 100 (5 visible rows)
            &kui_widgets::probe::THEME,
            &[],
        );
        let top = |phases: &mut Phases| {
            let lease = phases.lease();
            lease.state(st).expect("shelf").table.pos(&lease).row
        };
        wheel(
            &mut phases,
            Point::new(50.0, 10.0),
            -400.0,
            Instant::now(),
            &mut delta,
        );
        assert_eq!(top(&mut phases), 20);
        let moved: Vec<u32> = (1..40).chain([0]).collect();
        write_rows_as(&mut phases, st, &moved, RowsChange::Reordered, &mut delta);
        assert_eq!(
            top(&mut phases),
            20,
            "{slots} slots: a said re-sort keeps the position"
        );
        let back: Vec<u32> = (0..40).collect();
        write_rows_as(&mut phases, st, &back, RowsChange::Shifted, &mut delta);
        assert_eq!(
            top(&mut phases),
            21,
            "{slots} slots: a said shift keeps the top row's key on top"
        );
    }
}
