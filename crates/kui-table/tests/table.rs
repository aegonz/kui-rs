//! Integration tests for `kui-table` MT-12 (MT-D3 §6 tests 1-8, 10-11, 13).

use std::cell::Cell as StdCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::Local;
use kui_core::input::{Input, Pending, Point, Stamp, WheelPhase};
use kui_core::layout::{Align, Align2, Constraints, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::numeric::{Fixed, Num};
use kui_core::phase::{
    BUILD, Body, BuildCx, Config, MEASURE, Marks, MeasureCx, PAINT, PLACE, PROPS, PaintCx, Phases,
    PlaceCx, Rd, StateId, TextConfig, lane,
};
use kui_records::{DeltaCapacity, FrameDelta, GlyphRec, Paint, Paint32, QuadRec};
use kui_table::{
    Cell, Col, Cursor, HoverBody, Level, MAX_SLOTS, NO_KEY, RowInk, RowKey, RowsBody,
    SelectionBody, Shown, Slot, SlotLook, SlotRowBody, Source, Table, TableBody, TableHeadBody,
    TableState, Tone,
};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::{
    CornerRadii, Fill, Finish, Layer, Layout, Part, PartDraw, Recipe, State as WidgetState,
    StateLook, paint_part,
};
use kui_widgets::theme::{ALL as ALL_TOKENS, CHROME_TOKENS, Srgb};
use kui_widgets::{
    Component, Feel, InlineText, Label, LabelBody, LabelSlot, LabelValue, Scheme, ScrollAxes,
    ScrollFrameBody, ScrollPortBody, ScrollState, Theme, Token, Ui, Widget, WidgetProps,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Product {
    low: i64,
    high: i64,
    mid: i64,
    word: u8,
    text: InlineText<24>,
    level: Level,
}

impl Product {
    fn new(low: i64, text: &str) -> Self {
        Self {
            low,
            high: low + 10,
            mid: low + 5,
            word: 0,
            text: InlineText::from_str_truncating(text),
            level: Level::Live,
        }
    }
}

impl LabelValue for Product {
    fn measure_value(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> kui_core::phase::TextSize {
        cx.numeric(Num::scaled(Fixed::new(self.low, 2)), style)
    }

    fn paint_value(
        &self,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        cx.numeric(
            at,
            Num::scaled(Fixed::new(self.low, 2)),
            style,
            align,
            paint,
        );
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
        let buf = Num::scaled(Fixed::new(self.low, 2)).format();
        slot.paint_text(cx, at, buf.as_str(), style, align, paint);
    }
}

kui_core::state! {
    struct Shelf {
        table: TableState,
        rows: Box<[Local<Product>]>,
        link_live: Local<bool>,
        parent_bump: Local<u32>,
    }
}

static WORDS: [&str; 3] = ["LIVE", "WAIT", "DONE"];

static COLS: [Col; 4] = [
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
        priority: 0,
    },
    Col {
        id: 2,
        title: "STAT",
        chars: 6,
        align: Align::Min,
        priority: 1,
    },
    Col {
        id: 3,
        title: "NOTE",
        chars: 8,
        align: Align::Min,
        priority: 2,
    },
];

#[inline(never)]
fn shelf_row(state: &Shelf, key: RowKey) -> &Local<Product> {
    let idx = (key as usize).min(state.rows.len() - 1);
    &state.rows[idx]
}

#[inline(never)]
fn shelf_cell(row: &Product, col: u8) -> Cell {
    match col {
        0 => Cell::Num(Num::scaled(Fixed::new(row.low, 2)), Tone::Plain),
        1 => Cell::Num(Num::scaled(Fixed::new(row.high, 2)), Tone::Positive),
        2 => Cell::Word(row.word, Tone::Warning),
        3 => Cell::Text(row.text, Tone::Muted),
        _ => Cell::Empty,
    }
}

#[inline(never)]
fn shelf_ink(rd: &Rd<'_, lane::Paint>, state: &Shelf, row: &Product) -> RowInk {
    let live = *rd.local(&state.link_live);
    let level = if !live { Level::Stale } else { row.level };
    RowInk {
        level,
        alert_until: None,
    }
}

struct Styles {
    fonts: Arc<FontLibrary>,
    declared: DeclaredStyles,
    figures: StyleId,
    text: StyleId,
}

fn make_styles() -> Styles {
    let fonts = Arc::new(kui_text::testing::plex_sans());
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

fn wait_for_numeric(phases: &mut Phases, figures: StyleId) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let landed = {
            let engine = phases.text_mut().expect("text engine");
            engine.drain_numeric();
            engine.numeric(figures).is_some()
        };
        if landed {
            break;
        }
        assert!(Instant::now() < deadline, "NumericFace table did not land");
        std::thread::sleep(Duration::from_millis(1));
    }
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
struct TableScreen {
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    cols: &'static [Col],
    scrollbar: bool,
}

impl Component for TableScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            Table::new(self.cols, self.source, shelf_cell, shelf_ink)
                .words(&WORDS)
                .styles(self.figures, self.text)
                .scrollbar(self.scrollbar),
        );
    }
}

fn mount_shelf(
    total_keys: usize,
    slots: u16,
    row_h: f32,
    initial: impl IntoIterator<Item = Slot>,
    viewport: (u32, u32),
    theme: &Theme,
) -> (Phases, StateId<Shelf>, StyleId, StyleId, FrameDelta) {
    let styles = make_styles();
    let config = Config {
        nodes: 512,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(viewport.0, viewport.1, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = theme.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, slots, row_h),
            rows: (0..total_keys as i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "BOX")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, initial);
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(state), shelf_row);
    let mut phases = unrooted.root(themes.root(TableScreen {
        source,
        figures: styles.figures,
        text: styles.text,
        cols: &COLS,
        scrollbar: true,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    (phases, state, styles.figures, styles.text, delta)
}

/// MT-12 test 1: a tick with 256 dirty keys (20% shown = 50 slots) runs 0
/// B/M/P/Props and repaints strictly the shown slots whose row changed.
#[test]
fn tick_256_dirty_keys_repaints_only_shown_slots_with_zero_bmp() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        256,
        50,
        20.0,
        (0..50_u32).map(|i| Slot::row(i * 5)),
        (600, 1_100),
        &kui_widgets::probe::THEME,
    );

    let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
    let rows = nodes_of::<RowsBody<Shelf, Product>>(&phases)[0];

    // Full 256-key tick: 50 shown keys dirty, 206 unshown keys dirty.
    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        for (k, cell) in s.rows.iter_mut().enumerate() {
            cell.edit_if(marks, |r| {
                r.low += 1 + (k as i64 & 1);
                ((), true)
            });
        }
    });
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
        (0, 0, 0, 0, 50)
    );
    assert_eq!(delta.segments().len(), 50);
    assert!(
        !delta
            .segments()
            .iter()
            .any(|s| s.id.index() == head.index() || s.id.index() == rows.index()),
        "neither Head nor Rows may paint on a data tick"
    );

    // Partial tick: 13 shown keys + 100 unshown keys dirty -> exact 13 slot Paints.
    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        for i in 0..13_usize {
            s.rows[i * 5].edit(marks, |r| r.high += 1);
        }
        for k in 100..200_usize {
            if k % 5 != 0 {
                s.rows[k].edit(marks, |r| r.high += 1);
            }
        }
    });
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
        (0, 0, 0, 0, 13)
    );
}

/// MT-12 test 2: editing a key no slot shows visits nothing and produces 0
/// frames; an equal write (`edit_if` false) visits nothing and produces 0
/// frames.
#[test]
fn out_of_view_key_and_equal_write_visit_nothing_and_produce_zero_frames() {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut st_holder: Option<StateId<Shelf>> = None;
    let mut harness = Harness::with_root(Env::PANEL, config, |cx| {
        let lease = cx.lease();
        let themes = kui_widgets::probe::THEME.install(lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 16, 20.0),
            rows: (0..64_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "TAG")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..10_u32).map(Slot::row));
        });
        let source = Source::keyed(Shelf::table(st), shelf_row);
        st_holder = Some(st);
        themes.root(TableScreen {
            source,
            figures: styles.figures,
            text: styles.text,
            cols: &COLS,
            scrollbar: true,
        })
    });
    let st = st_holder.expect("shelf state inserted");
    // Settle initial mount + NumericFace worker.
    let _ = harness.steps(8);

    // 1. Out-of-view key edit: 0 frames, 0 visits.
    harness.edit(|lease| {
        lease.update(st, |s, marks| {
            for k in 10..64_usize {
                s.rows[k].edit(marks, |r| r.low += 25);
            }
        });
    });
    let out_step = harness.step();
    assert_eq!(out_step.frames, 0, "unshown key edit must produce 0 frames");
    assert_eq!(
        out_step.visits.total(),
        0,
        "unshown key edit must visit nothing"
    );

    // 2. Equal write (`edit_if` returning false) on a shown key: 0 frames, 0 visits.
    harness.edit(|lease| {
        lease.update(st, |s, marks| {
            s.rows[3].edit_if(marks, |_r| ((), false));
        });
    });
    let eq_step = harness.step();
    assert_eq!(eq_step.frames, 0, "equal edit_if must produce 0 frames");
    assert_eq!(
        eq_step.visits.total(),
        0,
        "equal edit_if must visit nothing"
    );

    // 3. Positive control: real change on shown key 3 -> 1 frame, 1 Paint.
    harness.edit(|lease| {
        lease.update(st, |s, marks| {
            s.rows[3].edit_if(marks, |r| {
                r.low += 5;
                ((), true)
            });
        });
    });
    let ctrl_step = harness.step();
    assert_eq!(
        ctrl_step.frames, 1,
        "positive control: shown edit produces 1 frame"
    );
    assert_eq!(ctrl_step.visits.lane(PAINT), 1);
    assert_eq!(
        (
            ctrl_step.visits.lane(BUILD),
            ctrl_step.visits.lane(MEASURE),
            ctrl_step.visits.lane(PLACE),
            ctrl_step.visits.lane(PROPS),
        ),
        (0, 0, 0, 0)
    );
}

/// MT-12 test 3: under both loose (including unbounded height) and tight
/// constraints, an append repaints 1 slot, updates `ScrollPort` extent via
/// Place, and never measures `Table` or `ScrollFrame`, nor resizes `Rows`
/// while the rows fit the viewport; a same-count re-centre runs 0 Measure
/// and repaints only the changed slots.
#[test]
#[allow(clippy::too_many_lines)]
fn append_under_loose_and_tight_constraints_never_measures_table_or_frame_and_recentre_measures_zero()
 {
    #[derive(Clone, Copy, PartialEq)]
    struct ConstraintBox {
        constraints: Constraints,
        source: Source<Shelf, Product>,
        figures: StyleId,
        text: StyleId,
    }
    struct ConstraintBoxBody {
        measures: StdCell<u32>,
    }
    impl Body for ConstraintBoxBody {
        fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            let p = rd.widget::<ConstraintBox>();
            let mut ui = Ui::new(cx.kids(), rd, p.look);
            ui.add(
                Table::new(&COLS, p.source, shelf_cell, shelf_ink)
                    .words(&WORDS)
                    .styles(p.figures, p.text),
            );
        }
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            self.measures.set(self.measures.get() + 1);
            let p = rd.widget::<ConstraintBox>();
            let child = cx.first_child().expect("table child");
            let child_size = cx.measure(child, p.constraints);
            cx.constraints().constrain(child_size)
        }
        fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
            if let Some(child) = cx.first_child() {
                cx.place(child, 0.0, 0.0);
            }
        }
    }
    impl Widget for ConstraintBox {
        type Body = ConstraintBoxBody;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 220))
        }
        fn make() -> ConstraintBoxBody {
            ConstraintBoxBody {
                measures: StdCell::new(0),
            }
        }
    }

    #[derive(PartialEq)]
    struct BoxScreen(ConstraintBox);
    impl Component for BoxScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(self.0);
        }
    }

    let cases = [
        (
            "tight",
            Constraints::tight(Size::new(500.0, 220.0)),
            220.0_f32,
        ),
        (
            "loose-bounded",
            Constraints {
                min: Size::ZERO,
                max: Size::new(500.0, 220.0),
            },
            220.0_f32,
        ),
        (
            "loose-unbounded-height",
            Constraints {
                min: Size::ZERO,
                max: Size::new(500.0, f32::INFINITY),
            },
            // head_h (20) + slots (16) * row_h (20) = 340, constant regardless of count!
            340.0_f32,
        ),
    ];

    for (label, c, expected_table_h) in cases {
        let styles = make_styles();
        let config = Config {
            nodes: 256,
            rows: 64,
            text: Some(TextConfig::new(styles.fonts, styles.declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(600, 600, 1.0);
        let (themes, state) = {
            let mut lease = unrooted.lease();
            let themes = kui_widgets::probe::THEME.install(&mut lease);
            let st = lease.insert_state(|cx| Shelf {
                table: TableState::new(cx, 16, 20.0),
                rows: (0..32_i64)
                    .map(|i| cx.local(Product::new(1000 + i * 5, "ROW")))
                    .collect(),
                link_live: cx.local(true),
                parent_bump: cx.local(0),
            });
            lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
                s.table.set_rows(marks, (0..6_u32).map(Slot::row));
            });
            (themes, st)
        };
        let source = Source::keyed(Shelf::table(state), shelf_row);
        let mut phases = unrooted.root(themes.root(BoxScreen(ConstraintBox {
            constraints: c,
            source,
            figures: styles.figures,
            text: styles.text,
        })));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        phases.frame(true, &mut delta);
        wait_for_numeric(&mut phases, styles.figures);
        delta.reset();
        phases.frame(false, &mut delta);

        let wrapper = nodes_of::<ConstraintBoxBody>(&phases)[0];
        let table_node = nodes_of::<TableBody<Shelf, Product>>(&phases)[0];
        let head_node = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
        let rows_node = nodes_of::<RowsBody<Shelf, Product>>(&phases)[0];
        let slot_nodes = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
        assert_eq!(slot_nodes.len(), 16);

        // Table size is constant (independent of count = 6).
        let rect_before = phases.rect(table_node).expect("table rect");
        assert_eq!(
            rect_before[3], expected_table_h,
            "{label}: table height must equal {expected_table_h}, got {}",
            rect_before[3]
        );
        let wrapper_measures_before = phases
            .body::<ConstraintBoxBody>(wrapper)
            .expect("wrapper")
            .measures
            .get();

        // Append one row (count 6 -> 7).
        let rect_rows_before = phases.rect(rows_node);
        let before = phases.visits();
        phases.lease().update(state, |s, marks| {
            s.table.set_rows(marks, (0..7_u32).map(Slot::row));
        });
        delta.reset();
        phases.frame(false, &mut delta);
        let v = phases.visits().since(before);

        assert_eq!(v.lane(BUILD), 0, "{label}: append runs 0 Build");
        let rect_after = phases.rect(table_node).expect("table rect after");
        assert_eq!(
            rect_after, rect_before,
            "{label}: Table size must never change on append"
        );
        let wrapper_measures_after = phases
            .body::<ConstraintBoxBody>(wrapper)
            .expect("wrapper")
            .measures
            .get();
        assert_eq!(
            wrapper_measures_after, wrapper_measures_before,
            "{label}: append must never climb to Table's parent"
        );

        // Resized nodes: strictly the newly activated SlotRow[6] (NEVER Table,
        // Head, ScrollFrame, or ScrollPort). Rows keeps its size: the port
        // gives a list body the viewport as its min (`VIEWPORT_MIN`, W6a-1:
        // the table scrolls through its `ListState`), and 7 rows of 20 fit
        // the 200-point viewport. Before W6a-1 Rows was the rows' height and
        // resized on every append.
        let resized = phases.resized();
        assert!(
            !resized.contains(&rows_node),
            "{label}: Rows keeps the viewport's height: {resized:?}"
        );
        assert!(
            resized.contains(&slot_nodes[6]),
            "{label}: newly appended slot 6 must be measured"
        );
        assert!(
            !resized.contains(&table_node) && !resized.contains(&head_node),
            "{label}: Table and Head must never resize on append: {resized:?}"
        );
        // Only Rows, 1 slot (slot 6) and the ScrollBar paint: the bar's
        // Paint reads the placed extent, which a new content height
        // rewrites, so it repaints on every count change, overflowing or
        // not. Head paints 0.
        assert_eq!(
            v.lane(PAINT),
            3,
            "{label}: append paints Rows, slot 6 and the scrollbar, nothing else"
        );
        let painted_slots: Vec<NodeId> = delta
            .segments()
            .iter()
            .filter_map(|w| {
                slot_nodes
                    .iter()
                    .copied()
                    .find(|n| n.index() == w.id.index())
            })
            .collect();
        assert_eq!(
            painted_slots,
            vec![slot_nodes[6]],
            "{label}: append must repaint strictly 1 slot (slot 6)"
        );
        assert!(
            !delta
                .segments()
                .iter()
                .any(|w| w.id.index() == head_node.index()),
            "{label}: Head must not paint on append"
        );
        // Rows is the viewport's height, past 7 * 20 = 140, before and after.
        assert_eq!(phases.rect(rows_node), rect_rows_before);
        assert!(rect_rows_before.expect("rows rect")[3] >= 140.0);

        // Same-count re-centre (count stays 7; 3 slots change): 0 Measure, 0 Place, 3 slot Paints.
        let before = phases.visits();
        phases.lease().update(state, |s, marks| {
            let mut next = [
                Slot::row(0),
                Slot::row(1),
                Slot::row(2),
                Slot::row(3),
                Slot::row(4),
                Slot::row(5),
                Slot::row(6),
            ];
            next[1] = Slot::row(20);
            next[3] = Slot::row(21);
            next[5] = Slot::row(22);
            s.table.set_rows(marks, next);
        });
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
            (0, 0, 0, 0, 3),
            "{label}: same-count re-centre of 3 slots must run 0 B/M/P/Props and 3 Paints"
        );
    }
}

/// MT-12 test 4: slots past `count` paint nothing and take no pointer hits.
#[test]
fn slots_past_count_paint_nothing_and_take_no_hits() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        32,
        12,
        20.0,
        (0..4_u32).map(Slot::row),
        (500, 400),
        &kui_widgets::probe::THEME,
    );
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    assert_eq!(slots.len(), 12);

    // Replay: only live slots 0..4 have painted segments; 4..12 have none.
    delta.reset();
    phases.replay(&mut delta);
    for (idx, &node) in slots.iter().enumerate() {
        let glyphs = segment_glyphs(&delta, node);
        if idx < 4 {
            assert!(!glyphs.is_empty(), "live slot {idx} must paint glyphs");
        } else {
            assert!(glyphs.is_empty(), "inactive slot {idx} must paint nothing");
            let r = phases.rect(node).unwrap_or([0.0; 4]);
            assert_eq!(
                (r[2], r[3]),
                (0.0, 0.0),
                "inactive slot {idx} must be unmeasured"
            );
        }
    }

    // Hit testing: row 2 (y = head 20 + 2.5 * 20 = 70) hits slot 2;
    // y = head 20 + 5.5 * 20 = 130 (past count=4) hits NO SlotRow!
    assert_eq!(
        hit_pos(&mut phases, state, &slots, Point::new(40.0, 70.0)),
        Some(2),
        "positive control: live slot 2 takes hits"
    );
    let hit_past = phases.hit(Point::new(40.0, 130.0));
    assert!(
        !hit_past.is_some_and(|n| slots.contains(&n)),
        "slot past count must take no hits, got {hit_past:?}"
    );

    // Shrink count 4 -> 2: slots 2 and 3 immediately stop painting and taking hits.
    phases.lease().update(state, |s, marks| {
        s.table.set_rows(marks, (0..2_u32).map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    for (idx, &node) in slots.iter().enumerate().skip(2) {
        assert!(
            segment_glyphs(&delta, node).is_empty(),
            "shrunk slot {idx} must paint nothing"
        );
    }
    let hit_shrunk = phases.hit(Point::new(40.0, 70.0));
    assert!(
        !hit_shrunk.is_some_and(|n| slots.contains(&n)),
        "shrunk slot 2 must take no hits, got {hit_shrunk:?}"
    );
}

/// MT-12 test 5: a figure wider than its track draws the overflow mark (`####`
/// in `Warning` ink), never `"…"` (byte-exact records); a `Cell::Text` wider
/// than its track ellipsizes.
#[test]
#[allow(clippy::too_many_lines)]
fn figure_overflow_draws_mark_never_ellipsis_and_text_ellipsizes() {
    static NARROW_COLS: [Col; 2] = [
        Col {
            id: 0,
            title: "VA",
            chars: 4,
            align: Align::Max,
            priority: 0,
        },
        Col {
            id: 3,
            title: "NOTE",
            chars: 5,
            align: Align::Min,
            priority: 1,
        },
    ];

    let styles = make_styles();
    let config = Config {
        nodes: 128,
        rows: 32,
        text: Some(TextConfig::new(
            Arc::clone(&styles.fonts),
            styles.declared.clone(),
        )),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 2, 20.0),
            rows: Box::new([
                // 123456.78 is 9 chars > 4 -> must draw "####" in Warning ink!
                // Text "LONG_ITEMS_DESCRIPTION" > 5 chars -> must ellipsize!
                cx.local(Product::new(12_345_678, "LONG_ITEMS_DESCRIPTION")),
                // Control row: 1.23 fits 4 chars; short text "OK" does not ellipsize.
                cx.local(Product::new(123, "OK")),
            ]),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, [Slot::row(0), Slot::row(1)]);
        });
        (themes, st)
    };
    let look = themes.look();
    let source = Source::keyed(Shelf::table(state), shelf_row);
    let mut phases = unrooted.root(themes.root(TableScreen {
        source,
        figures: styles.figures,
        text: styles.text,
        cols: &NARROW_COLS,
        scrollbar: false,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);

    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let overflow_glyphs = segment_glyphs(&delta, slots[0]);
    let fitting_glyphs = segment_glyphs(&delta, slots[1]);

    // Filter glyphs belonging to column 0 (Warning ink for overflow mark vs Text ink for 1.23).
    let warn_paint = look.paint(Token::Warning).word();
    let muted_paint = look.paint(Token::Muted).word();
    let warn_glyphs: Vec<GlyphRec> = overflow_glyphs
        .iter()
        .copied()
        .filter(|g| g.color() == warn_paint)
        .collect();
    assert_eq!(
        warn_glyphs.len(),
        4,
        "overflowing 4-char numeric track must draw 4 '#' glyphs in Warning ink"
    );

    // Build expected byte-exact `####` glyph ids from a standalone Label with Warning ink.
    let mut exp_unrooted = Phases::unrooted(
        Config {
            nodes: 32,
            rows: 16,
            text: Some(TextConfig::new(
                Arc::clone(&styles.fonts),
                styles.declared.clone(),
            )),
            ..Config::default()
        },
        || {},
        |_| {},
    );
    exp_unrooted.set_viewport(400, 200, 1.0);
    let exp_themes = kui_widgets::probe::THEME.install(&mut exp_unrooted.lease());
    #[derive(PartialEq)]
    struct MarkRef(StyleId, StyleId);
    impl Component for MarkRef {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().show(|ui| {
                ui.add(Label::text("####", self.0).ink(Token::Warning));
                ui.add(Label::text("LONG_ITEMS_DESCRIPTION", self.1).ink(Token::Muted));
            });
        }
    }
    let mut exp_phases = exp_unrooted.root(exp_themes.root(MarkRef(styles.figures, styles.text)));
    let mut exp_delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    exp_phases.frame(true, &mut exp_delta);
    let label_nodes = nodes_of::<LabelBody>(&exp_phases);
    let expected_mark = segment_glyphs(&exp_delta, label_nodes[0]);
    let expected_full_text = segment_glyphs(&exp_delta, label_nodes[1]);

    // Exact glyph keys (resolved from per-window slot assignments), paint word,
    // and relative positions of `####` match byte-for-byte.
    let resolve = |d: &FrameDelta, gs: &[GlyphRec]| -> Vec<([u32; 4], Paint32, i32)> {
        let x0 = gs[0].origin[0];
        gs.iter()
            .map(|g| {
                let key = d
                    .slot_assignments()
                    .iter()
                    .find(|a| a.slot == g.slot)
                    .expect("glyph slot assignment present on replay")
                    .key
                    .words();
                (key, g.color(), ((g.origin[0] - x0) * 16.0).round() as i32)
            })
            .collect()
    };
    assert_eq!(
        resolve(&delta, &warn_glyphs),
        resolve(&exp_delta, &expected_mark),
        "overflowing figure must emit exact #### records, never ellipsis"
    );
    assert!(
        fitting_glyphs.iter().all(|g| g.color() != warn_paint),
        "positive control: fitting figure 1.23 emits no Warning overflow mark"
    );

    // Cell::Text in column 3 must ellipsize: fewer glyphs than full unbounded text.
    let note_glyphs: Vec<GlyphRec> = overflow_glyphs
        .iter()
        .copied()
        .filter(|g| g.color() == muted_paint)
        .collect();
    assert!(
        !note_glyphs.is_empty() && note_glyphs.len() < expected_full_text.len(),
        "long Cell::Text must ellipsize ({} glyphs vs {} full)",
        note_glyphs.len(),
        expected_full_text.len()
    );
}

/// MT-12 test 6: the header never paints on ticks, and paints `TABLE_HEAD`'s
/// shadow strictly once per crossing of scroll offset 0.
#[test]
fn header_does_not_paint_on_tick_and_paints_only_on_at_start_crossing() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        64,
        40,
        20.0,
        (0..40_u32).map(Slot::row),
        (500, 200), // viewport 200: head 20 + scroll viewport 180 < content 800
        &kui_widgets::probe::THEME,
    );
    let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];

    // At offset 0: Head draws only its flat HeadBg quad (1 quad, no TABLE_HEAD shadow).
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(segment_quads(&delta, head).len(), 1);

    // Tick 10 rows: Head does not paint.
    phases.lease().update(state, |s, marks| {
        for i in 0..10_usize {
            s.rows[i].edit(marks, |r| r.low += 5);
        }
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert!(
        !delta
            .segments()
            .iter()
            .any(|w| w.id.index() == head.index()),
        "Head must not paint on a data tick"
    );

    let wheel = |phases: &mut Phases, dy: f32, delta: &mut FrameDelta| -> (u64, bool) {
        let before = phases.visits();
        let now = Instant::now();
        let mut pending = Pending::new();
        // Pointer over the sticky Head (y = 10 < head_h 20): scrolling never
        // hovers rows, so steady wheel runs 0 Paint and 2 Props, and crossing 0
        // paints Head alone (MT-D3 §3.3, §6 MT-13 test 6a).
        pending.push(Input::Move {
            at: Point::new(100.0, 10.0),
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
        let v = phases.visits().since(before);
        let head_painted = delta
            .segments()
            .iter()
            .any(|w| w.id.index() == head.index());
        (v.lane(PAINT), head_painted)
    };

    // Scroll down leaving 0 (0 -> 40): Head paints ONCE to show TABLE_HEAD shadow (2 quads).
    let (paints, head_painted) = wheel(&mut phases, -40.0, &mut delta);
    assert_eq!((paints, head_painted), (1, true));
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        segment_quads(&delta, head).len(),
        2,
        "scrolled Head must draw HeadBg + TABLE_HEAD shadow"
    );

    // Scroll further down (40 -> 80 -> 120): 0 Paint on Head and 0 Paint overall!
    for _ in 0..2 {
        let (paints, head_painted) = wheel(&mut phases, -40.0, &mut delta);
        assert_eq!((paints, head_painted), (0, false));
    }

    // Scroll back to 0 (120 -> 0): Head paints ONCE and drops TABLE_HEAD shadow (1 quad).
    let (paints, head_painted) = wheel(&mut phases, 200.0, &mut delta);
    assert_eq!((paints, head_painted), (1, true));
    delta.reset();
    phases.replay(&mut delta);
    assert_eq!(
        segment_quads(&delta, head).len(),
        1,
        "at-start Head must drop TABLE_HEAD shadow"
    );
}

/// MT-12 test 6b: all states MT-12 draws (plain, alt, muted, stale, blank,
/// head at-start & scrolled) under two distinct probe feels draw exact probe
/// records, and `cell` is never called for `Level::Blank` while `slot.head` is
/// kept.
#[test]
#[allow(clippy::too_many_lines)]
fn all_mt12_states_match_both_probe_feels_byte_exact() {
    static MARK_LAYOUT_A: Layout = Layout {
        insets: kui_core::layout::EdgeInsets::ZERO,
        min: Size::new(3.0, 3.0),
    };
    static MARK_LAYOUT_B: Layout = Layout {
        insets: kui_core::layout::EdgeInsets::ZERO,
        min: Size::new(5.0, 5.0),
    };
    static MARK_WARN_A: Recipe = Recipe::uniform(
        CornerRadii::ZERO,
        0.0,
        StateLook {
            border: Token::Clear,
            ink: Token::Text,
            layers: &[Layer::Face(Fill::Flat(Token::Warning))],
        },
        &MARK_LAYOUT_A,
    );
    static MARK_WARN_B: Recipe = Recipe::uniform(
        CornerRadii::ZERO,
        1.0,
        StateLook {
            border: Token::Danger,
            ink: Token::Text,
            layers: &[Layer::Face(Fill::Flat(Token::Accent))],
        },
        &MARK_LAYOUT_B,
    );
    static HEAD_A: Recipe =
        Recipe::flat(&[Layer::Face(Fill::Flat(Token::HeadShadow))], Token::Text);
    static HEAD_B: Recipe = Recipe::flat(&[Layer::Face(Fill::Flat(Token::PinShadow))], Token::Text);

    static FEEL_A: Feel = kui_widgets::probe::FEEL
        .derive("table-probe-a")
        .part(Part::ROW_MARK, &MARK_WARN_A)
        .part(Part::TABLE_HEAD, &HEAD_A);
    static FEEL_B: Feel = kui_widgets::probe::FEEL
        .derive("table-probe-b")
        .part(Part::ROW_MARK, &MARK_WARN_B)
        .part(Part::TABLE_HEAD, &HEAD_B);

    const SCHEME_A: Scheme = kui_widgets::probe::SCHEME;
    const SCHEME_B: Scheme = {
        let mut chrome = [Srgb::hex(0x20_24_2c); CHROME_TOKENS];
        let mut i = 0;
        while i < CHROME_TOKENS {
            chrome[i] = if ALL_TOKENS[i].is_opaque() {
                Srgb::hex(0x18_1c_24)
            } else {
                Srgb::rgba(200, 120, 80, 0.25)
            };
            i += 1;
        }
        Scheme::new("table-probe-b", true, chrome)
            .with(Token::RowBg, Srgb::hex(0x11_22_33))
            .with(Token::RowAlt, Srgb::hex(0x22_33_44))
            .with(Token::StickyBg, Srgb::hex(0x33_44_55))
            .with(Token::Text, Srgb::hex(0xee_ee_ee))
            .with(Token::Muted, Srgb::hex(0xaa_bb_cc))
            .with(Token::MutedDim, Srgb::hex(0x77_88_99))
            .with(Token::Warning, Srgb::hex(0xff_aa_00))
    };

    static BLANK_CELL_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[inline(never)]
    fn counting_cell(row: &Product, col: u8) -> Cell {
        if row.level == Level::Blank {
            BLANK_CELL_CALLS.fetch_add(1, Ordering::Relaxed);
        }
        shelf_cell(row, col)
    }

    #[derive(PartialEq)]
    struct ProbeScreen {
        source: Source<Shelf, Product>,
        figures: StyleId,
        text: StyleId,
    }
    impl Component for ProbeScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(
                Table::new(&COLS, self.source, counting_cell, shelf_ink)
                    .words(&WORDS)
                    .styles(self.figures, self.text),
            );
        }
    }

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

    let expected_recipe_quads =
        |theme: Theme, part: Part, finish: Finish, rect: [f32; 4]| -> Vec<QuadRec> {
            #[derive(Clone, Copy, PartialEq)]
            struct Swatch(Part, Finish, [f32; 4]);
            struct SwatchBody;
            impl Body for SwatchBody {
                fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
                    let s = rd.widget::<Swatch>();
                    let recipe = s.look.recipe(rd, s.0, s.1);
                    let _ = paint_part(cx, s.look, PartDraw::new(recipe, WidgetState::Idle, s.2));
                }
            }
            impl Widget for Swatch {
                type Body = SwatchBody;
                fn spec(&self) -> MountSpec {
                    MountSpec {
                        reserve: kui_core::node::RecordReserve::NONE
                            .records(kui_records::KindId::Quad, self.0.cap()),
                        ..MountSpec::new(NodeKind::of(CatalogId::TEST, 221)).segment(SegmentSpec {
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
            let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
            unrooted.set_viewport(600, 300, 1.0);
            let themes = theme.install(&mut unrooted.lease());
            let mut phases = unrooted.root(themes.root(One(Swatch(part, finish, rect))));
            let mut delta = FrameDelta::new();
            phases.frame(true, &mut delta);
            let sw = nodes_of::<SwatchBody>(&phases)[0];
            segment_quads(&delta, sw)
        };

    let run_probe = |theme: Theme| -> (Vec<QuadRec>, Vec<QuadRec>) {
        BLANK_CELL_CALLS.store(0, Ordering::Relaxed);
        let styles = make_styles();
        let config = Config {
            nodes: 256,
            rows: 64,
            text: Some(TextConfig::new(styles.fonts, styles.declared)),
            ..Config::default()
        };
        let mut unrooted = Phases::unrooted(config, || {}, |_| {});
        unrooted.set_viewport(500, 90, 1.0); // head 20 + vp 70 < 5 rows * 20 = 100 (scrollable!)
        let (themes, state) = {
            let mut lease = unrooted.lease();
            let themes = theme.install(&mut lease);
            let st = lease.insert_state(|cx| {
                let mut r0 = Product::new(1000, "PLAIN");
                r0.level = Level::Live;
                let mut r1 = Product::new(1100, "ALT");
                r1.level = Level::Live;
                let mut r2 = Product::new(1200, "MUTED");
                r2.level = Level::Muted;
                let mut r3 = Product::new(1300, "STALE");
                r3.level = Level::Stale;
                let mut r4 = Product::new(1400, "BLANK");
                r4.level = Level::Blank;
                Shelf {
                    table: TableState::new(cx, 5, 20.0),
                    rows: Box::new([
                        cx.local(r0),
                        cx.local(r1),
                        cx.local(r2),
                        cx.local(r3),
                        cx.local(r4),
                    ]),
                    link_live: cx.local(true),
                    parent_bump: cx.local(0),
                }
            });
            lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
                s.table.set_rows(
                    marks,
                    [
                        Slot::row(0),
                        Slot::row(1),
                        Slot::row(2),
                        Slot::row(3),
                        // Blank row with structural head cell kept in column 0.
                        Slot::row_with_head(4, Cell::Num(Num::uint(595), Tone::Accent)),
                    ],
                );
            });
            (themes, st)
        };
        let look = themes.look();
        let source = Source::keyed(Shelf::table(state), shelf_row);
        let mut phases = unrooted.root(themes.root(ProbeScreen {
            source,
            figures: styles.figures,
            text: styles.text,
        }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        phases.frame(true, &mut delta);
        wait_for_numeric(&mut phases, styles.figures);
        delta.reset();
        phases.frame(false, &mut delta);

        // Blank row must NEVER invoke `cell`.
        assert_eq!(
            BLANK_CELL_CALLS.load(Ordering::Relaxed),
            0,
            "Level::Blank must never call CellFn"
        );

        delta.reset();
        phases.replay(&mut delta);
        let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
        let rows = nodes_of::<RowsBody<Shelf, Product>>(&phases)[0];
        let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);

        // Plain/alt flat row fills from Rows.
        let rows_quads = segment_quads(&delta, rows);
        assert_eq!(rows_quads.len(), 5);
        assert_eq!(rows_quads[0].fill_paint(), Some(look.paint(Token::RowBg)));
        assert_eq!(rows_quads[1].fill_paint(), Some(look.paint(Token::RowAlt)));
        assert_eq!(rows_quads[2].fill_paint(), Some(look.paint(Token::RowBg)));

        // Plain, alt, muted, stale, blank slot paints.
        assert!(
            segment_quads(&delta, slots[0]).is_empty(),
            "plain draws 0 quads"
        );
        assert!(
            segment_quads(&delta, slots[1]).is_empty(),
            "alt draws 0 quads"
        );
        assert!(
            segment_quads(&delta, slots[2]).is_empty(),
            "muted draws 0 quads"
        );
        assert!(
            segment_quads(&delta, slots[4]).is_empty(),
            "blank draws 0 quads"
        );

        let muted_glyphs = segment_glyphs(&delta, slots[2]);
        assert!(
            !muted_glyphs.is_empty()
                && muted_glyphs
                    .iter()
                    .all(|g| g.color() == look.paint(Token::Muted).word()),
            "muted row glyphs must all use Token::Muted"
        );
        let stale_glyphs = segment_glyphs(&delta, slots[3]);
        assert!(
            !stale_glyphs.is_empty()
                && stale_glyphs
                    .iter()
                    .all(|g| g.color() == look.paint(Token::MutedDim).word()),
            "stale row glyphs must all use Token::MutedDim"
        );
        let blank_glyphs = segment_glyphs(&delta, slots[4]);
        let has_accent_head = blank_glyphs
            .iter()
            .any(|g| g.color() == look.paint(Token::Accent).word());
        let has_dim_dashes = blank_glyphs
            .iter()
            .filter(|g| g.color() == look.paint(Token::MutedDim).word())
            .count()
            >= 3;
        assert!(
            has_accent_head && has_dim_dashes,
            "blank row must keep Accent head cell and draw MutedDim dashes for row columns"
        );

        // Stale row's ROW_MARK(Finish::Warning) quad matches probe recipe byte-exact!
        let stale_quads = segment_quads(&delta, slots[3]);
        assert_eq!(stale_quads.len(), 1);
        // A slot is a segment root (W6a-1): its records are in its own
        // units, so the mark sits at the slot's top whatever its row.
        let stale_y = 0.0;
        let mark_w = theme
            .feel()
            .recipe(Part::ROW_MARK, Finish::Warning)
            .layout
            .min
            .width;
        let want_stale = expected_recipe_quads(
            theme,
            Part::ROW_MARK,
            Finish::Warning,
            [0.0, stale_y, mark_w, stale_y + 20.0],
        );
        assert_eq!(
            stale_quads.iter().map(quad_fields).collect::<Vec<_>>(),
            want_stale.iter().map(quad_fields).collect::<Vec<_>>(),
            "stale ROW_MARK must match probe recipe exact"
        );

        // Head at offset 0: flat StickyBg only.
        let head_start_quads = segment_quads(&delta, head);
        assert_eq!(head_start_quads.len(), 1);
        assert_eq!(
            head_start_quads[0].fill_paint(),
            Some(look.paint(Token::StickyBg))
        );

        // Scroll down by 20 pt: Head draws flat StickyBg + TableHead recipe byte-exact!
        let now = Instant::now();
        let mut pending = Pending::new();
        pending.push(Input::Move {
            at: Point::new(100.0, 50.0),
            stamp: Stamp::at(now),
        });
        pending.push(Input::Wheel {
            delta: Point::new(0.0, -20.0),
            phase: WheelPhase::None,
            stamp: Stamp::at(now),
        });
        phases.dispatch(&mut pending, now);
        delta.reset();
        phases.frame(false, &mut delta);
        delta.reset();
        phases.replay(&mut delta);
        let head_scrolled_quads = segment_quads(&delta, head);
        assert_eq!(head_scrolled_quads.len(), 2);
        let want_head = expected_recipe_quads(
            theme,
            Part::TABLE_HEAD,
            Finish::Neutral,
            [0.0, 0.0, 500.0, 20.0],
        );
        assert_eq!(
            head_scrolled_quads[1..]
                .iter()
                .map(quad_fields)
                .collect::<Vec<_>>(),
            want_head.iter().map(quad_fields).collect::<Vec<_>>(),
            "scrolled TableHead must match probe recipe exact"
        );

        (stale_quads, head_scrolled_quads)
    };

    let (stale_a, head_scrolled_a) =
        run_probe(Theme::new(SCHEME_A, kui_widgets::probe::PALETTE, &FEEL_A));
    let (stale_b, head_scrolled_b) =
        run_probe(Theme::new(SCHEME_B, kui_widgets::probe::PALETTE, &FEEL_B));

    // Positive control: probe_a and probe_b must genuinely differ in ROW_MARK width/paint
    // and in TABLE_HEAD shadow paint (so any hardcoded literal fails).
    assert_ne!(
        stale_a[0].rect[2], stale_b[0].rect[2],
        "probe_a vs probe_b ROW_MARK width must differ"
    );
    assert_ne!(
        stale_a[0].fill(),
        stale_b[0].fill(),
        "probe_a vs probe_b ROW_MARK fill must differ"
    );
    assert_ne!(
        head_scrolled_a[1].fill(),
        head_scrolled_b[1].fill(),
        "probe_a vs probe_b TABLE_HEAD shadow fill must differ"
    );
}

/// MT-12 test 7: a link-state flip repaints each live slot once (0 B/M/P/Props,
/// 0 on Head, 0 on Rows, 0 on inactive slots).
#[test]
fn link_state_flip_repaints_each_live_slot_once() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        32,
        16,
        20.0,
        (0..10_u32).map(Slot::row),
        (500, 400),
        &kui_widgets::probe::THEME,
    );
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
    let rows = nodes_of::<RowsBody<Shelf, Product>>(&phases)[0];

    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        s.link_live.set(marks, false);
    });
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
        (0, 0, 0, 0, 10)
    );
    assert_eq!(delta.segments().len(), 10);
    assert!(
        !delta
            .segments()
            .iter()
            .any(|w| w.id.index() == head.index() || w.id.index() == rows.index())
    );
    for (idx, &node) in slots.iter().enumerate() {
        let level = phases
            .body::<SlotRowBody<Shelf, Product>>(node)
            .expect("slot body")
            .last_level();
        if idx < 10 {
            assert_eq!(level, Level::Stale, "live slot {idx} must turn Stale");
        } else {
            assert_eq!(level, Level::Live, "inactive slot {idx} was never painted");
        }
    }
}

/// MT-12 test 8: selection lives in `TableState`, so writing to a row for the
/// selected key preserves both cursor and slot look; a reorder moves the key's
/// slot to the key's new position, and the look stays on that slot.
#[test]
fn selection_survives_row_write_and_reorder() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        16,
        8,
        20.0,
        (0..8_u32).map(Slot::row),
        (500, 300),
        &kui_widgets::probe::THEME,
    );
    let source = Source::keyed(Shelf::table(state), shelf_row);

    // Select key 5 (currently at slot 5).
    assert_eq!(
        source.select(&mut phases.lease(), Some(5), 0),
        Shown::Yes(5)
    );
    let before = phases.visits();
    delta.reset();
    phases.frame(false, &mut delta);
    // A slot draws nothing from its look, so it does not read it: the
    // selection repaints the selection node only.
    assert_eq!(phases.visits().since(before).lane(PAINT), 1);

    // Overwrite key 5's row completely.
    phases.lease().update(state, |s, marks| {
        s.rows[5].set(marks, Product::new(9_999, "UPDATED"));
    });
    delta.reset();
    phases.frame(false, &mut delta);

    {
        let lease = phases.lease();
        let st = &lease.state(state).expect("shelf").table;
        assert_eq!(
            st.cursor(&lease),
            Cursor {
                key: Some(5),
                band: 0
            }
        );
        assert_eq!(st.slot_of(&lease, 5), Some(5));
        assert_eq!(
            st.look_of(&lease, 5).and_then(SlotLook::selected_band),
            Some(0),
            "selection look must survive row write"
        );
    }

    // Reorder: move key 5 from position 5 to position 1. Its slot goes
    // with it (slots are keyed, W6a-1).
    phases.lease().update(state, |s, marks| {
        let mut order = [0_u32, 1, 2, 3, 4, 5, 6, 7];
        order.swap(1, 5);
        s.table.set_rows(marks, order.into_iter().map(Slot::row));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    {
        let lease = phases.lease();
        let st = &lease.state(state).expect("shelf").table;
        assert_eq!(
            st.cursor(&lease),
            Cursor {
                key: Some(5),
                band: 0
            }
        );
        assert_eq!(st.slot_of(&lease, 5), Some(5));
        assert_eq!(st.slot_pos(&lease, 5), Some(1));
        assert_eq!(
            st.look_of(&lease, 5).and_then(SlotLook::selected_band),
            Some(0)
        );
        assert_eq!(
            st.look_of(&lease, 1).and_then(SlotLook::selected_band),
            None
        );
    }
}

/// MT-12 test 10: `Source::at(k)` compares equal for equal `k` and differs for
/// unequal `k`, and a `Label::of(source.at(k)).fixed_chars(8)` repaints only on
/// `k`'s tick with 0 B/M/P.
#[test]
fn source_at_equality_and_fixed_chars_label_repaints_only_on_own_key() {
    let styles = make_styles();
    let config = Config {
        nodes: 256,
        rows: 64,
        text: Some(TextConfig::new(styles.fonts, styles.declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(600, 300, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 6, 20.0),
            rows: (0..10_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "TAG")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..6_u32).map(Slot::row));
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(state), shelf_row);
    assert_eq!(source.at(3), source.at(3));
    assert_ne!(source.at(3), source.at(4));

    #[derive(PartialEq)]
    struct FormBesideTable {
        source: Source<Shelf, Product>,
        figures: StyleId,
        text: StyleId,
    }
    impl Component for FormBesideTable {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.column().show(|ui| {
                ui.add(Label::of(self.source.at(3), self.figures).fixed_chars(8));
                ui.sized(SizedBox::fixed(Size::new(500.0, 200.0)))
                    .show(|ui| {
                        ui.add(
                            Table::new(&COLS, self.source, shelf_cell, shelf_ink)
                                .words(&WORDS)
                                .styles(self.figures, self.text),
                        );
                    });
            });
        }
    }

    let mut phases = unrooted.root(themes.root(FormBesideTable {
        source,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);

    let label = nodes_of::<LabelBody<kui_core::phase::LensAt<Shelf, Local<Product>>>>(&phases)[0];

    // Tick key 4 (not key 3): table slot 4 paints, form label does NOT paint.
    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        s.rows[4].edit(marks, |r| r.low += 5);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0, 1)
    );
    assert!(
        !delta
            .segments()
            .iter()
            .any(|w| w.id.index() == label.index()),
        "label over source.at(3) must not paint on key 4 tick"
    );

    // Tick key 3: both table slot 3 and fixed_chars label paint with 0 B/M/P!
    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        s.rows[3].edit(marks, |r| r.low += 5);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    assert_eq!(
        (v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)),
        (0, 0, 0, 2)
    );
    assert!(
        delta
            .segments()
            .iter()
            .any(|w| w.id.index() == label.index()),
        "label over source.at(3) must paint on key 3 tick"
    );
}

/// MT-12 test 11: rebuilding the parent with an equal `Source` skips `Table`
/// whole and rebinds nothing.
#[test]
fn rebuilding_parent_with_equal_source_rebinds_nothing() {
    #[derive(PartialEq)]
    struct ParentWithTable {
        state: StateId<Shelf>,
        figures: StyleId,
        text: StyleId,
    }
    impl Component for ParentWithTable {
        fn view(&self, ui: &mut Ui<'_>) {
            let _bump = *ui.read(&ui.state(self.state).parent_bump);
            let source = Source::keyed(Shelf::table(self.state), shelf_row);
            ui.add(
                Table::new(&COLS, source, shelf_cell, shelf_ink)
                    .words(&WORDS)
                    .styles(self.figures, self.text),
            );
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
    unrooted.set_viewport(500, 300, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 6, 20.0),
            rows: (0..8_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "TAG")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..6_u32).map(Slot::row));
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(ParentWithTable {
        state,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);

    let before = phases.visits();
    phases.lease().update(state, |s, marks| {
        s.parent_bump.edit(marks, |n| *n += 1);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let v = phases.visits().since(before);
    // Only the parent component runs Build (1); Table compares equal and skips!
    assert_eq!(v.lane(BUILD), 1, "only parent runs Build, never Table/Rows");
    assert_eq!(
        (v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT), v.lane(PROPS)),
        (0, 0, 0, 0)
    );
    assert!(v.skips() >= 1, "equal Table props must be skipped");
}

/// MT-12 test 13: a nested `ScrollState` addressed through `ScrollAt` scrolls
/// by wheel and by `set_offset`, and flips `at_start` only when the clamped
/// offset crosses 0.
#[test]
#[allow(clippy::too_many_lines)]
fn nested_scroll_state_scrolls_by_wheel_and_tracks_at_start() {
    kui_core::state! {
        struct NestedApp {
            scroll: ScrollState,
            content_h: Local<f32>,
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct TallContent(StateId<NestedApp>);
    struct TallContentBody;
    impl Body for TallContentBody {
        fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            let p = rd.widget::<TallContent>();
            let h = *rd.local(&rd.state(p.0).content_h);
            cx.constraints().constrain(Size::new(200.0, h))
        }
    }
    impl Widget for TallContent {
        type Body = TallContentBody;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 222))
        }
        fn make() -> TallContentBody {
            TallContentBody
        }
    }

    #[derive(Clone, Copy, PartialEq)]
    struct StartWatcher(kui_core::phase::Lens<NestedApp, ScrollState>);
    struct StartWatcherBody {
        paints: u32,
        last_at_start: bool,
    }
    impl Body for StartWatcherBody {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            cx.constraints().constrain(Size::new(200.0, 20.0))
        }
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
            let w = rd.widget::<StartWatcher>();
            self.last_at_start = *rd.local(&rd.field(w.0).at_start()[1]);
            self.paints += 1;
        }
    }
    impl Widget for StartWatcher {
        type Body = StartWatcherBody;
        fn spec(&self) -> MountSpec {
            MountSpec::new(NodeKind::of(CatalogId::TEST, 223)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
        fn make() -> StartWatcherBody {
            StartWatcherBody {
                paints: 0,
                last_at_start: true,
            }
        }
    }

    #[derive(PartialEq)]
    struct NestedScreen(StateId<NestedApp>);
    impl Component for NestedScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let lens = NestedApp::scroll(self.0);
            ui.column().show(|ui| {
                ui.add(StartWatcher(lens));
                ui.sized(SizedBox::fixed(Size::new(200.0, 100.0)))
                    .show(|ui| {
                        ui.scroll(lens).vertical().show(|ui| {
                            ui.add(TallContent(self.0));
                        });
                    });
            });
        }
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 120, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| NestedApp {
            scroll: ScrollState::new(cx),
            content_h: cx.local(400.0),
        });
        (themes, st)
    };
    let lens = NestedApp::scroll(st);
    let mut phases = unrooted.root(themes.root(NestedScreen(st)));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);

    // Mount check: specialized ScrollFrameBody<Lens<..>> & ScrollPortBody<Lens<..>> mounted.
    assert_eq!(
        nodes_of::<ScrollFrameBody<kui_core::phase::Lens<NestedApp, ScrollState>>>(&phases).len(),
        1
    );
    assert_eq!(
        nodes_of::<ScrollPortBody<kui_core::phase::Lens<NestedApp, ScrollState>>>(&phases).len(),
        1
    );
    let watcher = nodes_of::<StartWatcherBody>(&phases)[0];
    assert_eq!(phases.body::<StartWatcherBody>(watcher).unwrap().paints, 1);
    assert!(
        phases
            .body::<StartWatcherBody>(watcher)
            .unwrap()
            .last_at_start
    );

    let send_wheel = |phases: &mut Phases, dy: f32, delta: &mut FrameDelta| {
        let now = Instant::now();
        let mut pending = Pending::new();
        pending.push(Input::Move {
            at: Point::new(50.0, 60.0),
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
    };

    // Wheel down 0 -> 50: crosses 0 -> watcher paints once (`last_at_start == false`).
    send_wheel(&mut phases, -50.0, &mut delta);
    assert_eq!(ScrollState::get_offset(&phases.lease(), lens), [0.0, 50.0]);
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), lens, ScrollAxes::Vertical),
        [0.0, 50.0]
    );
    assert_eq!(phases.body::<StartWatcherBody>(watcher).unwrap().paints, 2);
    assert!(
        !phases
            .body::<StartWatcherBody>(watcher)
            .unwrap()
            .last_at_start
    );

    // Wheel down 50 -> 90: does NOT cross 0 -> watcher paints 0 times!
    send_wheel(&mut phases, -40.0, &mut delta);
    assert_eq!(ScrollState::get_offset(&phases.lease(), lens), [0.0, 90.0]);
    assert_eq!(phases.body::<StartWatcherBody>(watcher).unwrap().paints, 2);

    // Shrink content below viewport (400 -> 80) while stored_offset is 90:
    // clamped offset becomes 0 -> Place updates at_start[1] back to true!
    phases.lease().update(st, |s, marks| {
        s.content_h.set(marks, 80.0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), lens, ScrollAxes::Vertical),
        [0.0, 0.0]
    );
    assert_eq!(phases.body::<StartWatcherBody>(watcher).unwrap().paints, 3);
    assert!(
        phases
            .body::<StartWatcherBody>(watcher)
            .unwrap()
            .last_at_start
    );

    // Content back to 400 at offset 0: no crossing, no paint.
    ScrollState::set_offset(&mut phases.lease(), lens, 0.0, 0.0);
    phases.lease().update(st, |s, marks| {
        s.content_h.set(marks, 400.0);
    });
    delta.reset();
    phases.frame(false, &mut delta);
    assert_eq!(phases.body::<StartWatcherBody>(watcher).unwrap().paints, 3);

    // `set_offset` (a programmatic scroll, no wheel) flips `at_start` itself:
    // 0 -> 50 crosses (one paint), 50 -> 70 does not, 70 -> 0 crosses back.
    let set_offset = |phases: &mut Phases, y: f32, delta: &mut FrameDelta| {
        ScrollState::set_offset(&mut phases.lease(), lens, 0.0, y);
        delta.reset();
        phases.frame(false, delta);
    };
    set_offset(&mut phases, 50.0, &mut delta);
    let body = phases.body::<StartWatcherBody>(watcher).unwrap();
    assert_eq!((body.paints, body.last_at_start), (4, false));
    set_offset(&mut phases, 70.0, &mut delta);
    let body = phases.body::<StartWatcherBody>(watcher).unwrap();
    assert_eq!((body.paints, body.last_at_start), (4, false));
    set_offset(&mut phases, 0.0, &mut delta);
    let body = phases.body::<StartWatcherBody>(watcher).unwrap();
    assert_eq!((body.paints, body.last_at_start), (5, true));
}

#[test]
#[should_panic(expected = "exceeds MAX_SLOTS")]
fn table_state_refuses_over_max_slots() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let _ = lease.insert_state(|cx| TableState::new(cx, MAX_SLOTS + 1, 20.0));
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "duplicate RowKey")]
fn set_rows_stops_debug_build_on_duplicate_key() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let st = lease.insert_state(|cx| TableState::new(cx, 4, 20.0));
    lease.update(st, |s, marks| {
        s.set_rows(marks, [Slot::row(7), Slot::row(7)]);
    });
}

#[test]
fn slot_of_ignores_no_key_and_tracks_live_slots() {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let st = lease.insert_state(|cx| TableState::new(cx, 4, 20.0));
    lease.update(st, |s, marks| {
        s.set_rows(marks, [Slot::row(10), Slot::rung(20, 30, Cell::Dash)]);
    });
    let table = lease.state(st).expect("table");
    assert_eq!(table.count(&lease), 2);
    assert_eq!(table.slot_of(&lease, NO_KEY), None);
    assert_eq!(table.slot_of(&lease, 10), Some(0));
    assert_eq!(table.slot_of(&lease, 20), Some(1));
    assert_eq!(table.slot_of(&lease, 30), Some(1));
    assert_eq!(table.slot_of(&lease, 99), None);
}

#[derive(PartialEq)]
struct HeadScreen {
    cols: &'static [Col],
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
    head_h: f32,
}

impl Component for HeadScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(
            Table::new(self.cols, self.source, shelf_cell, shelf_ink)
                .words(&WORDS)
                .styles(self.figures, self.text)
                .head_height(self.head_h),
        );
    }
}

/// What [`mount_head`] saw: the header node's rect, and the glyphs and
/// quads its segment holds after the first frame.
struct HeadMount {
    rect: [f32; 4],
    glyphs: usize,
    quads: usize,
}

/// A 20-point-row table over `cols` whose header is `head_h` tall, its
/// figures and text styles at `figures_pt` and `text_pt` (line height 1.25),
/// mounted and laid out.
fn mount_head_styled(
    cols: &'static [Col],
    head_h: f32,
    figures_pt: f32,
    text_pt: f32,
) -> HeadMount {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(
        &TextStyle::default()
            .font_size(figures_pt)
            .line_height(1.25)
            .numeric()
            .single_line(),
    );
    let text = declared.declare(
        &TextStyle::default()
            .font_size(text_pt)
            .line_height(1.25)
            .single_line()
            .overflow(TextOverflow::Ellipsis),
    );
    let config = Config {
        nodes: 512,
        rows: 64,
        text: Some(TextConfig::new(fonts, declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(600, 400, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 8, 20.0),
            rows: (0..8_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "BOX")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..8_u32).map(Slot::row));
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(state), shelf_row);
    let mut phases = unrooted.root(themes.root(HeadScreen {
        cols,
        source,
        figures,
        text,
        head_h,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    let head = nodes_of::<TableHeadBody<Shelf>>(&phases)[0];
    HeadMount {
        rect: phases.rect(head).expect("header rect"),
        glyphs: segment_glyphs(&delta, head).len(),
        quads: segment_quads(&delta, head).len(),
    }
}

/// [`mount_head_styled`] with both styles at 12 points (a 15-point line).
fn mount_head(head_h: f32) -> HeadMount {
    mount_head_styled(&COLS, head_h, 12.0, 12.0)
}

/// F-644: the header checks its titles' line height (15 points here) against
/// its own height, not a row's (20): an 8-point header stops a debug build.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "exceeds the height it is drawn in (8)")]
fn a_header_shorter_than_its_text_stops_a_debug_build() {
    let _ = mount_head(8.0);
}

/// F-644's controls: a zero header (hidden) and headers at or above the text's
/// line height mount, each measured at its own height. The hidden one draws
/// nothing (no title glyph, no fill); the shown ones draw their titles.
#[test]
fn a_zero_or_fitting_header_height_mounts_at_its_own_height() {
    for head_h in [0.0_f32, 16.0, 40.0] {
        let head = mount_head(head_h);
        assert_eq!(head.rect[3], head_h, "header height {head_h}");
        if head_h == 0.0 {
            assert_eq!(
                (head.glyphs, head.quads),
                (0, 0),
                "a hidden header draws nothing"
            );
        } else {
            assert!(
                head.glyphs > 0 && head.quads > 0,
                "a {head_h}-point header draws its fill and titles: {} glyphs, {} quads",
                head.glyphs,
                head.quads
            );
        }
    }
}

/// The header draws no figure, so a figures style taller than the header
/// (18.75-point line in a 16-point header) mounts while its titles fit
/// (13.75-point line); the rows (20 points) hold both styles.
#[test]
fn a_header_is_not_checked_against_the_figures_style() {
    let head = mount_head_styled(&COLS, 16.0, 15.0, 11.0);
    assert_eq!(head.rect[3], 16.0);
    assert!(head.glyphs > 0, "the header draws its titles");
}

/// A figures style taller than a row (a 25-point line in 20-point rows)
/// stops a debug build when a column draws figures.
#[test]
#[cfg(debug_assertions)]
#[should_panic(
    expected = "figures style's line height (25) exceeds the height it is drawn in (20)"
)]
fn a_figures_style_taller_than_a_row_stops_a_debug_build() {
    let _ = mount_head_styled(&COLS, 16.0, 20.0, 12.0);
}

/// One narrow column, repeated to build tables at and past the column cap.
const NARROW: Col = Col {
    id: 0,
    title: "",
    chars: 1,
    align: Align::Min,
    priority: 0,
};
static COLS_32: [Col; 32] = [NARROW; 32];
static COLS_33: [Col; 33] = [NARROW; 33];

/// Build a [`Table`] over `cols` (never mounted).
fn table_over(cols: &'static [Col]) -> Table<Shelf, Product> {
    let mut phases = Phases::new(Config::default(), || {}, ());
    let mut lease = phases.lease();
    let state = lease.insert_state(|cx| Shelf {
        table: TableState::new(cx, 1, 20.0),
        rows: Box::new([cx.local(Product::new(1000, "BOX"))]),
        link_live: cx.local(true),
        parent_bump: cx.local(0),
    });
    Table::new(
        cols,
        Source::keyed(Shelf::table(state), shelf_row),
        shelf_cell,
        shelf_ink,
    )
}

/// A table over 33 columns stops where it is built, before any frame
/// measures it.
#[test]
#[should_panic(expected = "at most 32 columns")]
fn a_table_over_32_columns_stops_where_it_is_built() {
    let _ = table_over(&COLS_33);
}

/// The control: 32 columns build.
#[test]
fn a_table_of_32_columns_builds() {
    let _ = table_over(&COLS_32);
}

/// The timing check's tick (`ab::TickLoad`, under Soft Rubber) holds its own
/// asserts each step: 0 Build, Measure, Place and Props, 50 slot Paints into
/// 50 segments, and its glyph floor.
#[test]
fn the_timing_checks_tick_holds_its_asserts() {
    let mut load = kui_table::ab::TickLoad::new(
        &kui_theme_rubber::THEME,
        Arc::new(kui_text::testing::plex_sans_with(
            kui_theme_rubber::RUBBER_GLYPHS.sets(),
        )),
    );
    for _ in 0..8 {
        assert_eq!(load.step(), 50);
    }
}

/// A column wider than 48 characters stops where its table is built: a
/// track is sized from that many figure zeros, and a figure holds at most
/// 48 bytes.
#[test]
#[should_panic(expected = "at most 48 characters a column")]
fn a_column_over_48_characters_stops_where_it_is_built() {
    static WIDE: [Col; 1] = [Col {
        chars: 49,
        ..NARROW
    }];
    let _ = table_over(&WIDE);
}

/// The control: a 48-character column builds.
#[test]
fn a_column_of_48_characters_builds() {
    static WIDE: [Col; 1] = [Col {
        chars: 48,
        ..NARROW
    }];
    let _ = table_over(&WIDE);
}

/// A 20-point-row table over `COLS` with its figures and text styles
/// declared as given, mounted and laid out (the style checks run in its
/// first Measure).
fn mount_with_styles(figures: TextStyle, text: TextStyle) {
    let fonts = Arc::new(kui_text::testing::plex_sans());
    let mut declared = DeclaredStyles::new();
    let figures = declared.declare(&figures);
    let text = declared.declare(&text);
    let config = Config {
        nodes: 512,
        rows: 64,
        text: Some(TextConfig::new(fonts, declared)),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(600, 400, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 4, 20.0),
            rows: (0..4_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "BOX")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..4_u32).map(Slot::row));
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(TableScreen {
        source: Source::keyed(Shelf::table(state), shelf_row),
        figures,
        text,
        cols: &COLS,
        scrollbar: true,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
}

fn style_12() -> TextStyle {
    TextStyle::default().font_size(12.0).line_height(1.25)
}

/// The control: the stack's own styles (numeric single-line figures,
/// single-line text) mount.
#[test]
fn numeric_figures_and_single_line_text_mount() {
    mount_with_styles(style_12().numeric().single_line(), style_12().single_line());
}

/// A text style that can wrap (`max_lines` 0, the default) would draw over the
/// next row, so a debug build stops at the first Measure.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "text style must be single-line")]
fn a_wrapping_text_style_stops_a_debug_build() {
    mount_with_styles(style_12().numeric().single_line(), style_12());
}

/// A figures style that is not numeric would shape (and allocate) in a tick's
/// Paint, so a debug build stops at the first Measure.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "figures style must be numeric")]
fn a_figures_style_that_is_not_numeric_stops_a_debug_build() {
    mount_with_styles(style_12().single_line(), style_12().single_line());
}

/// An underlined figures style breaks the numeric glyph runs, so a debug build
/// stops at the first Measure.
#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "figures style must be numeric")]
fn a_decorated_figures_style_stops_a_debug_build() {
    let mut figures = style_12().numeric().single_line();
    figures.decoration = kui_text::TextDecoration::UNDERLINE;
    mount_with_styles(figures, style_12().single_line());
}

/// At a row height whose device height is fractional (20.4 points at 1x), the
/// slot boxes still tile `Rows`: each starts where the last ends (no 1-pixel
/// dead strip, no overlap). The rows step by the pitch snapped to the device
/// grid, as a list's do (W6a-1: the table is placed by its `ListState`), so
/// every box is 20 pixels and ten span 200, where the unsnapped rows took
/// 20 or 21 and spanned 204.
#[test]
fn slot_boxes_tile_at_a_fractional_row_height() {
    let (phases, _state, _, _, _delta) = mount_shelf(
        32,
        16,
        20.4,
        (0..10_u32).map(Slot::row),
        (500, 400),
        &kui_widgets::probe::THEME,
    );
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let rects: Vec<[f32; 4]> = slots[..10]
        .iter()
        .map(|&n| phases.rect(n).expect("slot rect"))
        .collect();
    assert_eq!(rects[0][1], 0.0);
    for pair in rects.windows(2) {
        assert_eq!(
            pair[0][1] + pair[0][3],
            pair[1][1],
            "slot boxes must tile: {pair:?}"
        );
    }
    for r in &rects {
        assert_eq!(r[3], 20.0, "slot height");
    }
    assert_eq!(rects[9][1] + rects[9][3], 200.0);
}

/// At the same fractional row height the selection draws over its slot's
/// snapped box, not the unsnapped row (61.2 to 81.6 for slot 3).
#[test]
fn the_selection_covers_its_slots_snapped_box_at_a_fractional_row_height() {
    let (mut phases, state, _, _, mut delta) = mount_shelf(
        32,
        16,
        20.4,
        (0..10_u32).map(Slot::row),
        (500, 400),
        &kui_widgets::probe::THEME,
    );
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let selection = nodes_of::<SelectionBody<Shelf>>(&phases)[0];
    phases.lease().update(state, |s, marks| {
        assert_eq!(s.table.select(marks, Some(3), 0), Shown::Yes(3));
    });
    delta.reset();
    phases.frame(false, &mut delta);
    let slot = phases.rect(slots[3]).expect("slot rect");
    let quads = segment_quads(&delta, selection);
    assert!(!quads.is_empty(), "the selection must paint");
    let top = quads
        .iter()
        .map(|q| q.rect[1])
        .fold(f32::INFINITY, f32::min);
    let bottom = quads
        .iter()
        .map(|q| q.rect[3])
        .fold(f32::NEG_INFINITY, f32::max);
    assert_eq!(
        [top, bottom],
        [slot[1], slot[1] + slot[3]],
        "the selection must cover slot 3's box {slot:?}"
    );
}

/// Flipping `.alerts()` on a mounted table remounts its slots (the flag decides
/// their mount-fixed `WAKES` bit) instead of rebinding them, which stopped a
/// debug build and dropped the alert wake in release.
#[test]
fn flipping_alerts_on_a_mounted_table_remounts_its_slots_with_wakes() {
    #[derive(PartialEq)]
    struct AlertsParent {
        state: StateId<Shelf>,
        figures: StyleId,
        text: StyleId,
    }
    impl Component for AlertsParent {
        fn view(&self, ui: &mut Ui<'_>) {
            let alerts = *ui.read(&ui.state(self.state).parent_bump) % 2 == 1;
            let source = Source::keyed(Shelf::table(self.state), shelf_row);
            ui.add(
                Table::new(&COLS, source, shelf_cell, shelf_ink)
                    .words(&WORDS)
                    .styles(self.figures, self.text)
                    .alerts(alerts),
            );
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
    unrooted.set_viewport(500, 300, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 6, 20.0),
            rows: (0..8_i64)
                .map(|i| cx.local(Product::new(1000 + i * 5, "TAG")))
                .collect(),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(marks, (0..6_u32).map(Slot::row));
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(AlertsParent {
        state,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);

    let wakes = |phases: &Phases| -> Vec<bool> {
        nodes_of::<SlotRowBody<Shelf, Product>>(phases)
            .into_iter()
            .map(|n| {
                phases
                    .nodes()
                    .node(n)
                    .expect("slot node")
                    .flags()
                    .contains(NodeFlags::WAKES)
            })
            .collect()
    };
    assert_eq!(wakes(&phases), vec![false; 6]);

    for (bump, on) in [(1_u32, true), (2, false)] {
        let before = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
        phases.lease().update(state, |s, marks| {
            s.parent_bump.set(marks, bump);
        });
        delta.reset();
        phases.frame(false, &mut delta);
        let after = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
        assert_eq!(after.len(), before.len());
        assert!(
            before.iter().zip(&after).all(|(old, new)| old != new),
            "alerts {on}: every slot is a new node, not a rebound one"
        );
        assert_eq!(wakes(&phases), vec![on; 6], "alerts {on}");
    }
}

/// At a fractional row height (20.4 points at 1x) the hover draws over its
/// slot's snapped box, not the unsnapped row (61.2 to 81.6 for slot 3).
#[test]
fn the_hover_covers_its_slots_snapped_box_at_a_fractional_row_height() {
    let (mut phases, _state, _, _, mut delta) = mount_shelf(
        32,
        16,
        20.4,
        (0..10_u32).map(Slot::row),
        (500, 400),
        &kui_widgets::probe::THEME,
    );
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let hover = nodes_of::<HoverBody<Shelf, Product>>(&phases)[0];
    let at = (0..400_u16)
        .map(|y| Point::new(50.0, f32::from(y) + 0.5))
        .find(|&at| phases.hit(at) == Some(slots[3]))
        .expect("a point over slot 3");
    let now = Instant::now();
    let mut pending = Pending::new();
    pending.push(Input::Move {
        at,
        stamp: Stamp::at(now),
    });
    phases.dispatch(&mut pending, now);
    delta.reset();
    phases.frame(false, &mut delta);
    let slot = phases.rect(slots[3]).expect("slot rect");
    let quads = segment_quads(&delta, hover);
    assert!(!quads.is_empty(), "the hover must paint");
    let top = quads
        .iter()
        .map(|q| q.rect[1])
        .fold(f32::INFINITY, f32::min);
    let bottom = quads
        .iter()
        .map(|q| q.rect[3])
        .fold(f32::NEG_INFINITY, f32::max);
    assert_eq!(
        [top, bottom],
        [slot[1], slot[1] + slot[3]],
        "the hover must cover slot 3's box {slot:?}"
    );
}

/// The texts a [`Cell::Ref`] names in [`a_ref_cell_draws_the_text_its_id_names`].
static REF_TEXTS: [&str; 2] = ["ALPHA", "BETA"];

fn ref_texts(_: &Shelf, id: u32) -> &str {
    REF_TEXTS.get(id as usize).copied().unwrap_or("")
}

/// The note as text (column 3) and, by id, as a reference (column 4): the
/// id is the row's `word`.
#[inline(never)]
fn ref_cell(row: &Product, col: u8) -> Cell {
    match col {
        3 => Cell::Text(row.text, Tone::Muted),
        4 => Cell::Ref(u32::from(row.word), Tone::Muted),
        _ => Cell::Empty,
    }
}

#[derive(PartialEq)]
struct RefScreen {
    source: Source<Shelf, Product>,
    figures: StyleId,
    text: StyleId,
}

impl Component for RefScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        static REF_COLS: [Col; 2] = [
            Col {
                id: 3,
                title: "NOTE",
                chars: 8,
                align: Align::Min,
                priority: 0,
            },
            Col {
                id: 4,
                title: "REF",
                chars: 8,
                align: Align::Min,
                priority: 0,
            },
        ];
        ui.add(
            Table::new(&REF_COLS, self.source, ref_cell, shelf_ink)
                .texts(ref_texts)
                .styles(self.figures, self.text),
        );
    }
}

/// A [`Cell::Ref`] draws the text [`Table::texts`] gives its id, as a
/// [`Cell::Text`] of that string draws it, and an id it does not know
/// draws nothing; a keyless rung's head `Cell::Ref` draws its text too.
#[test]
fn a_ref_cell_draws_the_text_its_id_names() {
    let styles = make_styles();
    let config = Config {
        nodes: 128,
        rows: 32,
        text: Some(TextConfig::new(
            Arc::clone(&styles.fonts),
            styles.declared.clone(),
        )),
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let (themes, state) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| Shelf {
            table: TableState::new(cx, 3, 20.0),
            rows: Box::new([
                // Text "BETA" and the reference to "BETA".
                cx.local(Product {
                    word: 1,
                    ..Product::new(100, "BETA")
                }),
                // Text "BETA" and a reference no text answers.
                cx.local(Product {
                    word: 9,
                    ..Product::new(200, "BETA")
                }),
            ]),
            link_live: cx.local(true),
            parent_bump: cx.local(0),
        });
        lease.update(st, |s: &mut Shelf, marks: &mut Marks| {
            s.table.set_rows(
                marks,
                [
                    Slot::row(0),
                    Slot::row(1),
                    // A rung with no row: its head is a reference to "BETA".
                    Slot::rung(NO_KEY, NO_KEY, Cell::Ref(1, Tone::Muted)),
                ],
            );
        });
        (themes, st)
    };
    let source = Source::keyed(Shelf::table(state), shelf_row);
    let mut phases = unrooted.root(themes.root(RefScreen {
        source,
        figures: styles.figures,
        text: styles.text,
    }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    wait_for_numeric(&mut phases, styles.figures);
    delta.reset();
    phases.frame(false, &mut delta);
    delta.reset();
    phases.replay(&mut delta);
    let slots = nodes_of::<SlotRowBody<Shelf, Product>>(&phases);
    let named = segment_glyphs(&delta, slots[0]);
    let unknown = segment_glyphs(&delta, slots[1]);
    assert_eq!(
        unknown.len(),
        4,
        "the text alone: an unknown id draws nothing"
    );
    assert_eq!(named.len(), 8, "the text and the reference both draw BETA");
    assert_eq!(
        segment_glyphs(&delta, slots[2]).len(),
        4,
        "a keyless rung's head reference draws BETA"
    );
    let (text, by_ref) = named.split_at(4);
    let raster = |g: &GlyphRec| {
        delta
            .slot_assignments()
            .iter()
            .find(|a| a.slot == g.slot)
            .map(|a| a.key.words())
    };
    assert_eq!(
        text.iter().map(raster).collect::<Vec<_>>(),
        by_ref.iter().map(raster).collect::<Vec<_>>(),
        "the same glyphs"
    );
}
