//! Behavioral, hit-test clipping, descendant translation, rehover, wheel
//! clamping, trackpad momentum latching, zero-literal-colour record gate,
//! F-398 scale invariance, resize clamping, and incremental==fresh oracle
//! tests for `W2a` (`Scroll`, `ScrollState`, `ScrollAxes`, `Ui::scroll`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    WheelPhase,
};
use kui_core::layout::{Axis, Constraints, EdgeInsets, Size, SizedBox};
use kui_core::node::{CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, Frame, MEASURE, Marks, MeasureCx, PAINT, PLACE,
    PROPS, PaintCx, Phases, PlaceCx, PropsCx, Rd, StateId, TextConfig, lane,
};
use kui_core::slots::At;
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, GlyphRec, LineRec, Paint, Paint32, PaletteEntry,
    QuadRec, RowIndex, RowKind, RowLocal, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_types::Color;
use kui_widgets::feel::{BarLook, BarLooks, Recipe, ScrollMetrics};
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, ButtonBody, Component, Elevation, Feel, FeelId, Finish, Label, Palette, PaletteId,
    Part, Placed, Root, Scheme, SchemeId, ScrollAt, ScrollAxes, ScrollBarBody, ScrollExtent,
    ScrollFrameBody, ScrollGripBody, ScrollGripSlotBody, ScrollModel, ScrollPortBody, ScrollReads,
    ScrollState, ScrollSteps, Shown, Theme, Themes, Toggle, ToggleBody, Token, Ui, Widget,
    scroll_key, scroll_step,
};

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("scroll slate")
    .with(Token::Bay, Srgb::hex(0x13_17_1e));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("scroll teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_BAY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(10.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral)
};
static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("scroll alt")
    .part(Part::SUNKEN, &ALT_BAY)
    .with_scroll_metrics(ScrollMetrics {
        thickness: 8.0,
        inset: 3.0,
        min_thumb: 28.0,
    })
    .with_bar_looks(BarLooks {
        hover: BarLook {
            // More than its margin: the bar grows by the margin.
            grow: 100.0,
            ..BarLooks::DEFAULT.hover
        },
        ..BarLooks::DEFAULT
    });

const CAP: DeltaCapacity = DeltaCapacity {
    arena_bytes: 512 << 10,
    segments: 256,
    runs: 1_024,
    edits: 256,
    ids: 512,
};

fn library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn text_config() -> (Config, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 512,
        rows: 128,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, style)
}

fn step_frame_full(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> (Visits, Frame) {
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame(full, delta);
    phases.rehover(Instant::now());
    (phases.visits().since(before), frame)
}

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> (Visits, bool) {
    let (v, frame) = step_frame_full(phases, delta, full);
    assert_eq!(
        frame.deferred, 0,
        "scroll frame must not defer phase writes"
    );
    (v, frame.shown)
}

fn send_inputs(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    inputs: &[Input],
) -> (Visits, bool) {
    for &inp in inputs {
        pending.push(inp);
    }
    phases.dispatch(pending, Instant::now());
    step_frame(phases, delta, false)
}

fn lane_counts(v: Visits) -> [u64; 5] {
    [
        v.lane(BUILD),
        v.lane(MEASURE),
        v.lane(PLACE),
        v.lane(PAINT),
        v.lane(PROPS),
    ]
}

fn move_to(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
    }
}

fn down(at: Point) -> Input {
    Input::Down {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn up(at: Point) -> Input {
    Input::Up {
        button: Pointer::Primary,
        at,
        modifiers: Modifiers::NONE,
        stamp: Stamp::at(Instant::now()),
    }
}

fn click(at: Point) -> [Input; 2] {
    [down(at), up(at)]
}

fn wheel(dx: f32, dy: f32, phase: WheelPhase) -> Input {
    Input::Wheel {
        delta: Point::new(dx, dy),
        phase,
        stamp: Stamp::at(Instant::now()),
    }
}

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

fn replay_delta(phases: &Phases) -> FrameDelta {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    delta
}

fn segment_records(delta: &FrameDelta, node: NodeId) -> (Vec<QuadRec>, Vec<GlyphRec>) {
    let Some(seg) = delta
        .segments()
        .iter()
        .find(|s| s.id.index() == node.index())
    else {
        return (Vec::new(), Vec::new());
    };
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for run in delta.runs_of(seg) {
        if let Some(qs) = delta.run_records::<QuadRec>(run) {
            quads.extend_from_slice(qs);
        }
        if let Some(gs) = delta.run_records::<GlyphRec>(run) {
            glyphs.extend_from_slice(gs);
        }
    }
    (quads, glyphs)
}

fn assert_no_literal_records(delta: &FrameDelta) -> (usize, usize) {
    let mut quads = 0;
    let mut glyphs = 0;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                for q in qs {
                    quads += 1;
                    assert_eq!(
                        q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                        0,
                        "Quad literal colour: {q:?}"
                    );
                }
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    glyphs += 1;
                    assert_eq!(g.flags() & flags::LIT0, 0, "Glyph LIT0: {g:?}");
                }
            }
            if let Some(ls) = delta.run_records::<LineRec>(run) {
                for l in ls {
                    assert_eq!(l.flags() & flags::LIT0, 0, "Line LIT0: {l:?}");
                }
            }
        }
    }
    (quads, glyphs)
}

#[derive(Default)]
struct SlotTracker {
    slots: Vec<Option<(u8, GlyphKey)>>,
}

impl SlotTracker {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) || delta.flags.contains(DeltaFlags::SLOTS_RESET) {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            let idx = assign.slot.index() as usize;
            if self.slots.len() <= idx {
                self.slots.resize(idx + 1, None);
            }
            let key = GlyphKey::from_bits(assign.key.words()).expect("valid glyph key");
            self.slots[idx] = Some((assign.slot.generation(), key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> Option<GlyphKey> {
        let (generation, key) = (*self.slots.get(slot.index() as usize)?)?;
        (generation == slot.generation()).then_some(key)
    }
}

// =============================================================================
// 1. Hit-test clipping, descendant translation, HitIndex (>32 rows), & rehover
// =============================================================================

kui_core::state! {
    struct ListClickState {
        last_clicked: Local<Option<u32>>,
        total_clicks: Local<u32>,
        toggled_row: Local<Option<u32>>,
    }
}

fn on_row_click(cx: &mut ActionCx<'_>, st: StateId<ListClickState>, row: u32, (): ()) {
    cx.update(st, |m, marks| {
        m.last_clicked.set(marks, Some(row));
        m.total_clicks.edit(marks, |n| *n += 1);
    });
}

fn on_row_toggle(cx: &mut ActionCx<'_>, st: StateId<ListClickState>, row: u32, (): ()) {
    cx.update(st, |m, marks| {
        m.toggled_row.set(marks, Some(row));
    });
}

const HIT_ROWS: u32 = 60;
const ROW_H: f32 = 30.0;
const VP_ORIGIN: [f32; 2] = [20.0, 30.0];
const VP_SIZE: [f32; 2] = [280.0, 200.0];

#[derive(PartialEq)]
struct HitListScreen {
    scroll: StateId<ScrollState>,
    clicks: StateId<ListClickState>,
    style: StyleId,
}

impl Component for HitListScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll_st = self.scroll;
        let click_st = self.clicks;
        ui.padding(EdgeInsets {
            top: VP_ORIGIN[1],
            left: VP_ORIGIN[0],
            right: 0.0,
            bottom: 0.0,
        })
        .show(|ui| {
            ui.sized(SizedBox::fixed(Size::new(VP_SIZE[0], VP_SIZE[1])))
                .show(|ui| {
                    ui.scroll(scroll_st).chassis(Elevation::Sunken).show(|ui| {
                        ui.column().show(|ui| {
                            for row in 0..HIT_ROWS {
                                ui.keyed(u64::from(row), |ui| {
                                    ui.sized(SizedBox::fixed(Size::new(VP_SIZE[0], ROW_H)))
                                        .show(|ui| {
                                            ui.row().gap(8.0).show(|ui| {
                                                ui.sized(SizedBox::fixed(Size::new(120.0, ROW_H)))
                                                    .show(|ui| {
                                                        ui.add(
                                                            Button::labeled(
                                                                "Act",
                                                                self.style,
                                                                Action::new(
                                                                    click_st,
                                                                    row,
                                                                    on_row_click,
                                                                ),
                                                            )
                                                            // Row 11 disabled for cursor rehover check.
                                                            .enabled(row != 11),
                                                        );
                                                    });
                                                ui.sized(SizedBox::fixed(Size::new(120.0, ROW_H)))
                                                    .show(|ui| {
                                                        ui.add(Toggle::labeled(
                                                            false,
                                                            "Pin",
                                                            self.style,
                                                            Action::new(
                                                                click_st,
                                                                row,
                                                                on_row_toggle,
                                                            ),
                                                        ));
                                                    });
                                            });
                                        });
                                });
                            }
                        });
                    });
                });
        });
    }
}

#[test]
fn scroll_hit_testing_clips_to_viewport_and_translates_children_plus_rehover() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 320, 1.0);
    let (themes, scroll_st, click_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll_st = lease.insert_state(ScrollState::new);
        let click_st = lease.insert_state(|cx| ListClickState {
            last_clicked: cx.local(None),
            total_clicks: cx.local(0),
            toggled_row: cx.local(None),
        });
        (themes, scroll_st, click_st)
    };
    let mut phases = unrooted.root(themes.root(HitListScreen {
        scroll: scroll_st,
        clicks: click_st,
        style,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let scroll_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let buttons = nodes_of::<ButtonBody<Action<ListClickState, u32, ()>>>(&phases);
    let toggles = nodes_of::<ToggleBody<Action<ListClickState, u32, ()>>>(&phases);
    assert_eq!(buttons.len(), HIT_ROWS as usize);
    assert_eq!(toggles.len(), HIT_ROWS as usize);
    // Column has 60 children (> HitIndex::DEFAULT.above == 32), so HitIndex is active!
    assert!(phases.hit_indexes() >= 1, "60 rows must activate HitIndex");

    // Inside viewport: row 0 button at (20+60, 30+15) = (80, 45).
    let row0_pt = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] + 15.0);
    assert_eq!(phases.hit(row0_pt), Some(buttons[0]));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(row0_pt), down(row0_pt), up(row0_pt)],
    );
    {
        let lease = phases.lease();
        let m = lease.state(click_st).unwrap();
        assert_eq!(*m.last_clicked.get(&lease), Some(0));
        assert_eq!(*m.total_clicks.get(&lease), 1);
    }

    // Outside viewport bottom (y = 30 + 205 = 235, where row 7 sits in unclipped layout):
    // must NOT hit any child inside Scroll!
    let below_vp = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] + VP_SIZE[1] + 5.0);
    assert_eq!(phases.hit(below_vp), None, "clipped-off row below viewport");
    let above_vp = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] - 5.0);
    assert_eq!(
        phases.hit(above_vp),
        None,
        "clipped-off area above viewport"
    );
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(below_vp), down(below_vp), up(below_vp)],
    );
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(click_st).unwrap().total_clicks.get(&lease), 1);
    }

    // Move pointer into viewport first (hovering row 0 button), then wheel down by
    // 300.0 pt (negative delta.y moves content up -> offset_y = 300.0) in its own
    // frame so we verify the wheel step itself runs ONLY Props!
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(row0_pt)]);
    let (v, shown) = send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -300.0, WheelPhase::None)],
    );
    assert!(shown);
    assert_eq!(
        lane_counts(v),
        [0, 0, 0, 0, 1],
        "wheel scroll runs ONLY Props: {v:?}"
    );
    assert!(delta.segments().is_empty(), "scroll emits 0 segment edits");
    assert_eq!(delta.rows().len(), 1, "scroll emits exactly 1 RowWrite");
    assert_eq!(phases.child_offset(scroll_node), [0.0, -300.0]);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 300.0]
    );

    // Row 10 (content y = 300..330) is now at viewport y = 0..30 (window y = 30..60).
    assert_eq!(phases.hit(row0_pt), Some(buttons[10]));
    let row10_tog_pt = Point::new(VP_ORIGIN[0] + 180.0, VP_ORIGIN[1] + 15.0);
    assert_eq!(phases.hit(row10_tog_pt), Some(toggles[10]));
    send_inputs(&mut phases, &mut pending, &mut delta, &click(row0_pt));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(row10_tog_pt), down(row10_tog_pt), up(row10_tog_pt)],
    );
    {
        let lease = phases.lease();
        let m = lease.state(click_st).unwrap();
        assert_eq!(*m.last_clicked.get(&lease), Some(10));
        assert_eq!(*m.total_clicks.get(&lease), 2);
        assert_eq!(*m.toggled_row.get(&lease), Some(10));
    }

    assert_partial_rehover_and_capture(
        &mut phases,
        &mut pending,
        &mut delta,
        click_st,
        row0_pt,
        &buttons,
    );
}

fn assert_partial_rehover_and_capture(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    click_st: StateId<ListClickState>,
    row0_pt: Point,
    buttons: &[NodeId],
) {
    // Partial clipping at viewport bottom: at offset_y = 300, row 16 spans
    // content y = 480..510 -> viewport y = 180..210. Inside (190) hits row 16;
    // outside (205) hits nothing!
    let partial_in = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] + 190.0);
    let partial_out = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] + 205.0);
    assert_eq!(phases.hit(partial_in), Some(buttons[16]));
    assert_eq!(phases.hit(partial_out), None);

    // Rehover at stationary pointer: hover row 10 (enabled -> Pointer cursor),
    // then scroll down by 30.0 pt WITHOUT moving pointer -> row 11 (disabled)
    // slides under the cursor and rehover flips cursor to NotAllowed!
    send_inputs(phases, pending, delta, &[move_to(row0_pt)]);
    let _ = phases.take_cursor();
    send_inputs(
        phases,
        pending,
        delta,
        &[wheel(0.0, -30.0, WheelPhase::None)],
    );
    assert_eq!(phases.hovered().last(), Some(buttons[11]));
    assert_eq!(phases.take_cursor(), Some(CursorIcon::NotAllowed));

    // Capture & drag while scrolled: pressing row 12 (now at viewport y = 30..60),
    // moving slightly within button, and releasing fires row 12's click (verifies
    // origin_of & fill_path include scroll ancestor's child_offset!).
    let row12_pt = Point::new(VP_ORIGIN[0] + 60.0, VP_ORIGIN[1] + 45.0);
    let row12_moved = Point::new(VP_ORIGIN[0] + 62.0, VP_ORIGIN[1] + 47.0);
    send_inputs(
        phases,
        pending,
        delta,
        &[
            move_to(row12_pt),
            down(row12_pt),
            move_to(row12_moved),
            up(row12_moved),
        ],
    );
    {
        let lease = phases.lease();
        assert_eq!(
            *lease.state(click_st).unwrap().last_clicked.get(&lease),
            Some(12)
        );
    }
    assert_eq!(phases.recheck_paint(), []);
}

// =============================================================================
// 2. Nested scroll containers, wheel clamping, axis routing & trackpad momentum
// =============================================================================

#[derive(PartialEq)]
struct NestedScrollScreen {
    outer: StateId<ScrollState>,
    inner_v: StateId<ScrollState>,
    inner_h: StateId<ScrollState>,
}

impl Component for NestedScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let outer = self.outer;
        let inner_v = self.inner_v;
        let inner_h = self.inner_h;
        ui.sized(SizedBox::fixed(Size::new(300.0, 200.0)))
            .show(|ui| {
                ui.scroll(outer).vertical().show(|ui| {
                    ui.column().gap(10.0).show(|ui| {
                        ui.sized(SizedBox::fixed(Size::new(260.0, 100.0)))
                            .show(|ui| {
                                ui.scroll(inner_v).vertical().show(|ui| {
                                    ui.add(kui_widgets::Spacer::fixed(Size::new(260.0, 220.0)));
                                });
                            });
                        ui.sized(SizedBox::fixed(Size::new(260.0, 80.0)))
                            .show(|ui| {
                                ui.scroll(inner_h).horizontal().show(|ui| {
                                    ui.add(kui_widgets::Spacer::fixed(Size::new(600.0, 80.0)));
                                });
                            });
                        ui.add(kui_widgets::Spacer::fixed(Size::new(260.0, 400.0)));
                    });
                });
            });
    }
}

#[test]
fn nested_scroll_containers_wheel_clamping_axis_routing_and_trackpad_momentum() {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 240, 1.0);
    let (themes, outer_st, vert_inner, horiz_inner) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let outer = lease.insert_state(ScrollState::new);
        let inner_v = lease.insert_state(ScrollState::new);
        let inner_h = lease.insert_state(ScrollState::new);
        (themes, outer, inner_v, inner_h)
    };
    let mut phases = unrooted.root(themes.root(NestedScrollScreen {
        outer: outer_st,
        inner_v: vert_inner,
        inner_h: horiz_inner,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let over_vert = Point::new(80.0, 50.0);
    let over_horiz = Point::new(80.0, 140.0);

    // 1. Trackpad sequence on vert_inner: preserves precise fractional f32 offset
    //    (never rounded in ScrollState per F-310), and clamps at max_y = 120.0
    //    WITHOUT leaking momentum to outer!
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(over_vert),
            wheel(0.0, 0.0, WheelPhase::Began),
            wheel(0.0, -45.25, WheelPhase::Changed),
            wheel(0.0, 0.0, WheelPhase::Ended),
            wheel(0.0, -30.5, WheelPhase::MomentumBegan),
            wheel(0.0, -100.0, WheelPhase::Momentum),
            wheel(0.0, -50.0, WheelPhase::Momentum),
            wheel(0.0, 0.0, WheelPhase::MomentumEnded),
        ],
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), vert_inner),
        [0.0, 120.0],
        "vert_inner clamped cleanly to max_y = 220 - 100"
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), outer_st),
        [0.0, 0.0],
        "latched momentum must NOT leak to outer scroller"
    );

    // 2. Discrete wheel click at vert_inner's bottom edge bubbles to outer!
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -40.75, WheelPhase::None)],
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), outer_st),
        [0.0, 40.75],
        "precise fractional offset kept unrounded in ScrollState"
    );

    // 3. Horizontal wheel over horiz_inner scrolls horizontally; vertical wheel over
    //    horizontal-only horiz_inner bubbles to outer vertical scroller!
    //    (Sent in separate batches so Pending does not coalesce them into one
    //    diagonal wheel event.)
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(over_horiz), wheel(-95.5, 0.0, WheelPhase::None)],
    );
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -25.0, WheelPhase::None)],
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), horiz_inner),
        [95.5, 0.0]
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), outer_st),
        [0.0, 65.75]
    );

    // 4. R2-1: a wheel at the limit with a stale stored offset (> max) settles
    //    the inner scroller's stored offset AND still returns `Handled::No` so
    //    the wheel chains to the outer scroller!
    ScrollState::set_offset(&mut phases.lease(), vert_inner, 0.0, 1_500.0);
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), vert_inner),
        [0.0, 1_500.0]
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), vert_inner, ScrollAxes::Vertical),
        [0.0, 120.0]
    );
    // `outer_st` has scrolled down by 65.75 pt, so `inner_v` (content y 0..100)
    // now occupies viewport y 0..34.25.
    let over_vert_scrolled = Point::new(80.0, 15.0);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(over_vert_scrolled),
            wheel(0.0, -25.0, WheelPhase::None),
        ],
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), vert_inner),
        [0.0, 120.0],
        "wheel at limit must settle stale stored offset to clamped limit"
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), outer_st),
        [0.0, 90.75],
        "settling stale stored offset must preserve Handled::No chaining to parent"
    );
}

// =============================================================================
// 3. Zero literal colours across chassis elevations + planted control
// =============================================================================

#[derive(PartialEq)]
struct ChromeScrollScreen {
    states: [StateId<ScrollState>; 5],
    style: StyleId,
}

impl Component for ChromeScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let states = self.states;
        ui.column().gap(6.0).show(|ui| {
            for (i, &elev) in Elevation::ALL.iter().enumerate() {
                ui.keyed(i as u64, |ui| {
                    ui.sized(SizedBox::fixed(Size::new(160.0, 80.0)))
                        .show(|ui| {
                            ui.scroll(states[i])
                                .both()
                                .chassis(elev)
                                .scrollbar(true)
                                .show(|ui| {
                                    ui.add(kui_widgets::Spacer::fixed(Size::new(320.0, 240.0)));
                                });
                        });
                });
            }
            ui.sized(SizedBox::fixed(Size::new(160.0, 60.0)))
                .show(|ui| {
                    ui.scroll(states[4]).chassis(Elevation::Sunken).show(|ui| {
                        ui.add(Label::text("Themed", self.style));
                    });
                });
        });
    }
}

#[derive(PartialEq)]
struct PlantedLiteralScroll;
struct PlantedLiteralScrollBody;

impl Body for PlantedLiteralScrollBody {
    fn measure(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut kui_core::phase::MeasureCx<'_>,
    ) -> Size {
        cx.constraints().constrain(Size::new(80.0, 40.0))
    }

    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        cx.fill_rect([0.0, 0.0, 80.0, 40.0], Paint::Literal(Color::RED));
    }
}

impl Widget for PlantedLiteralScroll {
    type Body = PlantedLiteralScrollBody;
    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::of(CatalogId::TEST, 20)).segment(SegmentSpec {
            overlay: false,
            root: true,
        })
    }
    fn make() -> PlantedLiteralScrollBody {
        PlantedLiteralScrollBody
    }
}

#[derive(PartialEq)]
struct PlantedScrollScreen;
impl Component for PlantedScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.add(PlantedLiteralScroll);
    }
}

#[test]
fn scroll_chassis_has_zero_literal_colours_plus_planted_control() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 460, 1.0);
    let (themes, states) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let states = [
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 0.0, 0.0)),
        ];
        (themes, states)
    };
    let mut phases = unrooted.root(themes.root(ChromeScrollScreen { states, style }));

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    assert_eq!(nodes_of::<ScrollFrameBody>(&phases).len(), 5);
    assert_eq!(nodes_of::<ScrollPortBody>(&phases).len(), 5);
    assert_eq!(nodes_of::<ScrollBarBody>(&phases).len(), 4);

    // Every record across all 5 scroll widgets (all 4 elevations + 4 active
    // both-axis scrollbars + label) must have 0 literal colours.
    let full = replay_delta(&phases);
    let (quads, glyphs) = assert_no_literal_records(&full);
    assert!(
        quads >= 21 && glyphs >= 5,
        "checked {quads} quads, {glyphs} glyphs"
    );

    // Positive control: planted literal record fails the exact same gate.
    let (cfg2, _) = text_config();
    let mut bad_unrooted = Phases::unrooted(cfg2, || {}, |_| {});
    bad_unrooted.set_viewport(120, 80, 1.0);
    let bad_themes = THEME.install(&mut bad_unrooted.lease());
    let mut bad = bad_unrooted.root(bad_themes.root(PlantedScrollScreen));
    step_frame(&mut bad, &mut delta, true);
    let bad_replay = replay_delta(&bad);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_no_literal_records(&bad_replay);
    }));
    assert!(caught.is_err(), "planted literal record must fail gate");
}

// =============================================================================
// 4. F-398 2x -> 1x -> 2x scale invariance + resize/content-shrink clamping
// =============================================================================

kui_core::state! {
    struct ResizeState {
        viewport_h: Local<f32>,
        content_h: Local<f32>,
    }
}

#[derive(PartialEq)]
struct ScaleScrollScreen {
    scroll: StateId<ScrollState>,
    resize: StateId<ResizeState>,
    style: StyleId,
}

impl Component for ScaleScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let resize = self.resize;
        let m = ui.state(resize);
        let vp_h = *ui.read(&m.viewport_h);
        let content_h = *ui.read(&m.content_h);
        ui.sized(SizedBox::fixed(Size::new(220.0, vp_h)))
            .show(|ui| {
                ui.scroll(scroll).chassis(Elevation::Sunken).show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(220.0, content_h)))
                        .show(|ui| {
                            ui.column().gap(4.0).show(|ui| {
                                ui.add(Label::text("Alpha", self.style));
                                ui.add(Button::labeled("Go", self.style, ()));
                            });
                        });
                });
            });
    }
}

#[derive(Debug, PartialEq)]
struct ScrollSnap {
    rect: [f32; 4],
    scroll_row: RowLocal,
    child_offset: [f32; 2],
    quads: Vec<QuadRec>,
    glyphs: Vec<([f32; 2], GlyphKey, Paint32)>,
}

fn snap_scroll_frame(
    phases: &Phases,
    row_delta: &FrameDelta,
    seg_delta: &FrameDelta,
    tracker: &SlotTracker,
    scroll_node: NodeId,
    paint_nodes: &[NodeId],
) -> ScrollSnap {
    let scroll_row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let scroll_row = row_delta
        .rows()
        .iter()
        .find(|w| w.id == scroll_row_id)
        .expect("scroll row emitted")
        .row;
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for &n in paint_nodes {
        let (q, g) = segment_records(seg_delta, n);
        quads.extend(q);
        for rec in g {
            glyphs.push((
                rec.origin,
                tracker.resolve(rec.slot).expect("slot"),
                rec.color(),
            ));
        }
    }
    ScrollSnap {
        rect: phases.rect(scroll_node).unwrap(),
        scroll_row,
        child_offset: phases.child_offset(scroll_node),
        quads,
        glyphs,
    }
}

#[test]
fn scroll_f398_scale_invariance_two_to_one_to_two_and_resize_clamping() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(600, 500, 2.0);
    let (themes, scroll_st, resize_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll_st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 120.5));
        let resize_st = lease.insert_state(|cx| ResizeState {
            viewport_h: cx.local(150.0),
            content_h: cx.local(500.0),
        });
        (themes, scroll_st, resize_st)
    };
    let mut phases = unrooted.root(themes.root(ScaleScrollScreen {
        scroll: scroll_st,
        resize: resize_st,
        style,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let frame_node = nodes_of::<ScrollFrameBody>(&phases)[0];
    let scroll_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let mut paint_nodes = vec![frame_node];
    paint_nodes.extend(nodes_of::<kui_widgets::LabelBody<kui_widgets::Text>>(
        &phases,
    ));
    paint_nodes.extend(nodes_of::<ButtonBody<()>>(&phases));

    let mut tracker = SlotTracker::default();
    let replay_2x_a = replay_delta(&phases);
    tracker.apply(&replay_2x_a);
    let snap_2x_a = snap_scroll_frame(
        &phases,
        &delta,
        &replay_2x_a,
        &tracker,
        scroll_node,
        &paint_nodes,
    );
    // SUNKEN chassis insets the inner port by 4.0 pt on each side (R7: rim + 10 pt corner arc).
    assert_eq!(snap_2x_a.scroll_row.row_kind(), Some(RowKind::Scroll));
    assert_eq!(snap_2x_a.scroll_row.params, [0.0, 0.0, 212.0, 142.0]);
    assert_eq!(snap_2x_a.child_offset, [0.0, -120.5]);

    // Scale 2x -> 1x at the same logical size: Place runs and publishes the
    // new scale with the unchanged extent, so the port's Props alone re-runs
    // and re-snaps (120.5 pt is a whole 241 px at 2x, and is drawn at 121 px
    // at 1x); Paint + slots reset!
    phases.set_viewport(300, 250, 1.0);
    let (v_1x, _) = step_frame(&mut phases, &mut delta, false);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(
        v_1x.lane(PROPS),
        1,
        "a scale switch re-runs the scroll port's Props alone"
    );
    assert_eq!(phases.child_offset(scroll_node), [0.0, -121.0]);
    let mut full_1x = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut full_1x, true);
    tracker.apply(&full_1x);
    let _snap_1x = snap_scroll_frame(
        &phases,
        &full_1x,
        &full_1x,
        &tracker,
        scroll_node,
        &paint_nodes,
    );

    // Scale 1x -> 2x: returns bit-exact to initial 2x snapshot!
    phases.set_viewport(600, 500, 2.0);
    step_frame(&mut phases, &mut delta, false);
    let mut full_2x_b = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut full_2x_b, true);
    tracker.apply(&full_2x_b);
    let snap_2x_b = snap_scroll_frame(
        &phases,
        &full_2x_b,
        &full_2x_b,
        &tracker,
        scroll_node,
        &paint_nodes,
    );
    assert_eq!(
        snap_2x_b, snap_2x_a,
        "F-398 2x -> 1x -> 2x must be bit-exact"
    );

    assert_viewport_and_content_resize_clamping(
        &mut phases,
        &mut delta,
        scroll_node,
        scroll_st,
        resize_st,
    );
}

fn assert_viewport_and_content_resize_clamping(
    phases: &mut Phases,
    delta: &mut FrameDelta,
    scroll_node: NodeId,
    scroll_st: StateId<ScrollState>,
    resize_st: StateId<ResizeState>,
) {
    // Viewport resize updates RowKind::Scroll params automatically in the same frame.
    phases
        .lease()
        .update(resize_st, |m, marks| m.viewport_h.set(marks, 180.0));
    let (v_vp, _) = step_frame(phases, delta, false);
    assert_eq!(v_vp.lane(PROPS), 1, "viewport resize triggers Scroll Props");
    let row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let resized_row = delta.rows().iter().find(|w| w.id == row_id).unwrap().row;
    assert_eq!(resized_row.params, [0.0, 0.0, 212.0, 172.0]);

    // Content shrink below current offset (content_h 500 -> 200, inner viewport_h 172 => max_y 28)
    // automatically triggers Props via ScrollState::extent (0 Paint) and clamps offset to -28!
    phases
        .lease()
        .update(resize_st, |m, marks| m.content_h.set(marks, 200.0));
    let (v_shrink, _) = step_frame(phases, delta, false);
    assert_eq!(v_shrink.lane(PROPS), 1, "content shrink triggers Props");
    assert_eq!(v_shrink.lane(PAINT), 0, "content shrink runs 0 Paint");
    let shrunk_row = delta.rows().iter().find(|w| w.id == row_id).unwrap().row;
    assert_eq!(shrunk_row.affine[2], [0.0, -28.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, -28.0]);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 120.5],
        "stored raw offset is preserved until wheel/set_offset"
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 28.0],
        "shown_offset returns the clamped drawn offset"
    );
    assert_eq!(
        ScrollState::extent(&phases.lease(), scroll_st),
        ScrollExtent {
            content: Size::new(212.0, 200.0),
            viewport: Size::new(212.0, 172.0),
        }
    );

    // R2-1: shrink content below viewport (max_y == 0), then wheel while at 0:
    // the wheel settles the stale stored offset (120.5 -> 0.0) so regrowing
    // content later does NOT jump back to 120.5!
    phases
        .lease()
        .update(resize_st, |m, marks| m.content_h.set(marks, 100.0));
    step_frame(phases, delta, false);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 120.5],
        "without wheel input, stored offset still survives transient shrink"
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 0.0]
    );
    let mut pending = Pending::new();
    let inside = Point::new(40.0, 40.0);
    send_inputs(
        phases,
        &mut pending,
        delta,
        &[move_to(inside), wheel(0.0, -20.0, WheelPhase::None)],
    );
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 0.0],
        "wheel input while shrunk must settle stale stored offset"
    );
    phases
        .lease()
        .update(resize_st, |m, marks| m.content_h.set(marks, 500.0));
    step_frame(phases, delta, false);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 0.0],
        "regrowing content after wheel must stay at 0 instead of jumping back"
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 0.0]
    );
    assert_eq!(phases.child_offset(scroll_node), [0.0, 0.0]);
    let regrown_row = delta.rows().iter().find(|w| w.id == row_id).unwrap().row;
    assert_eq!(regrown_row.affine[2], [0.0, 0.0]);
    assert_eq!(phases.recheck_paint(), []);
}

// =============================================================================
// 5. Incremental == fresh oracle across scroll, chassis, scrollbar, theme & content edits
// =============================================================================

kui_core::state! {
    struct OracleScrollModel {
        chassis: Local<Option<Elevation>>,
        scrollbar: Local<bool>,
        vp_h: Local<f32>,
        content_h: Local<f32>,
        show_tall: Local<bool>,
    }
}

#[derive(PartialEq)]
struct OracleScrollScreen {
    scroll: StateId<ScrollState>,
    model: StateId<OracleScrollModel>,
    style: StyleId,
}

impl Component for OracleScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let m = ui.state(self.model);
        let chassis = *ui.read(&m.chassis);
        let scrollbar = *ui.read(&m.scrollbar);
        let vp_h = *ui.read(&m.vp_h);
        let content_h = *ui.read(&m.content_h);
        let show_tall = *ui.read(&m.show_tall);
        ui.sized(SizedBox::fixed(Size::new(220.0, vp_h)))
            .show(|ui| {
                let mut sc = ui.scroll(scroll).scrollbar(scrollbar);
                if let Some(elev) = chassis {
                    sc = sc.chassis(elev);
                }
                sc.show(|ui| {
                    ui.keyed(0, |ui| {
                        ui.sized(SizedBox::fixed(Size::new(220.0, content_h)))
                            .show(|ui| {
                                ui.column().gap(6.0).show(|ui| {
                                    ui.add(Label::text("Row A", self.style));
                                    ui.add(Button::labeled("Run", self.style, ()));
                                    ui.add(Toggle::labeled(true, "Lock", self.style, ()));
                                });
                            });
                    });
                    if show_tall {
                        ui.keyed(1, |ui| {
                            ui.add(kui_widgets::Spacer::fixed(Size::new(220.0, 1_200.0)));
                        });
                    }
                });
            });
    }
}

#[derive(Debug, PartialEq)]
struct FullWorldSnap {
    scroll_row: RowLocal,
    bar_rows: Vec<RowLocal>,
    child_offset: [f32; 2],
    palette: Vec<PaletteEntry>,
    quads: Vec<QuadRec>,
    glyphs: Vec<([f32; 2], GlyphKey, Paint32)>,
}

#[derive(Default)]
struct RowMirror {
    rows: BTreeMap<u32, RowLocal>,
}

impl RowMirror {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.contains(DeltaFlags::FULL) {
            self.rows.clear();
        }
        for &id in delta.removed_rows() {
            self.rows.remove(&id.index());
        }
        for write in delta.rows() {
            self.rows.insert(write.id.index(), write.row);
        }
    }

    fn get(&self, id: kui_records::PropId) -> RowLocal {
        *self.rows.get(&id.index()).expect("mirrored row")
    }

    fn try_get(&self, id: kui_records::PropId) -> Option<RowLocal> {
        self.rows.get(&id.index()).copied()
    }
}

fn capture_incremental_world(phases: &Phases, rows: &RowMirror) -> FullWorldSnap {
    let full = replay_delta(phases);
    let mut tracker = SlotTracker::default();
    tracker.apply(&full);
    let scroll_node = nodes_of::<ScrollPortBody>(phases)[0];
    let scroll_row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let scroll_row = rows.get(scroll_row_id);
    let mut bar_rows = Vec::new();
    for bar_node in nodes_of::<ScrollBarBody>(phases) {
        let bar_ref = phases.nodes().node(bar_node).unwrap();
        for idx in 0..bar_ref.rows().len() {
            if let Some(id) = bar_ref.rows().get(idx)
                && let Some(row) = rows.try_get(id)
            {
                bar_rows.push(row);
            }
        }
    }
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
    for pw in full.palette_writes() {
        let start = pw.first as usize;
        let entries = full.palette_entries(pw);
        palette[start..start + entries.len()].copy_from_slice(entries);
    }
    type SegRecords = (Vec<QuadRec>, Vec<([f32; 2], GlyphKey, Paint32)>);
    let mut by_seg: BTreeMap<u32, SegRecords> = BTreeMap::new();
    for seg in full.segments() {
        let mut qs = Vec::new();
        let mut gs = Vec::new();
        for run in full.runs_of(seg) {
            if let Some(q) = full.run_records::<QuadRec>(run) {
                qs.extend_from_slice(q);
            }
            if let Some(g) = full.run_records::<GlyphRec>(run) {
                for rec in g {
                    gs.push((
                        rec.origin,
                        tracker.resolve(rec.slot).expect("slot"),
                        rec.color(),
                    ));
                }
            }
        }
        by_seg.insert(seg.id.index(), (qs, gs));
    }
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for (_, (q, g)) in by_seg {
        quads.extend(q);
        glyphs.extend(g);
    }
    FullWorldSnap {
        scroll_row,
        bar_rows,
        child_offset: phases.child_offset(scroll_node),
        palette,
        quads,
        glyphs,
    }
}

#[derive(Clone, Copy)]
struct WorldParams {
    offset_y: f32,
    chassis: Option<Elevation>,
    scrollbar: bool,
    vp_h: f32,
    content_h: f32,
    show_tall: bool,
    scheme: u8,
    palette: u8,
    feel: u8,
}

fn build_fresh_world(p: WorldParams) -> FullWorldSnap {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 440, 2.0);
    let (themes, slate, teal, alt, scroll, model) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, p.offset_y));
        let model = lease.insert_state(|cx| OracleScrollModel {
            chassis: cx.local(p.chassis),
            scrollbar: cx.local(p.scrollbar),
            vp_h: cx.local(p.vp_h),
            content_h: cx.local(p.content_h),
            show_tall: cx.local(p.show_tall),
        });
        (themes, slate, teal, alt, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(OracleScrollScreen {
        scroll,
        model,
        style,
    }));
    if p.scheme == 1 {
        themes.set_scheme(&mut phases.lease(), slate);
    }
    if p.palette == 1 {
        themes.set_palette(&mut phases.lease(), teal);
    }
    if p.feel == 1 {
        themes.set_feel(&mut phases.lease(), alt);
    }
    let mut full = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut full, true);
    let mut rows = RowMirror::default();
    rows.apply(&full);
    capture_incremental_world(&phases, &rows)
}

const ORACLE_STEPS: [WorldParams; 10] = [
    WorldParams {
        offset_y: 42.3,
        chassis: Some(Elevation::Sunken),
        scrollbar: false,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // Mount foreground scrollbar + tall direct sibling + scroll deep into it.
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: true,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY unmount the tall direct child (no offset/chassis/theme change): must reclamp & resize thumb!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY double content_h with scrollbar on (R2 missing oracle step): thumb shrinks cleanly!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 800.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY resize viewport with scrollbar on (R2-3 oracle step): bar track + thumb + clip match fresh!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 100.0,
        content_h: 800.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY shrink content_h (no offset/chassis/theme change): must reclamp & resize thumb!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 180.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    WorldParams {
        offset_y: 120.0,
        chassis: Some(Elevation::Raised),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: false,
        scheme: 1,
        palette: 0,
        feel: 0,
    },
    // Switch to ALT_FEEL (which also changes ScrollMetrics) with scrollbar on.
    WorldParams {
        offset_y: 180.75,
        chassis: Some(Elevation::Sunken),
        scrollbar: true,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: false,
        scheme: 1,
        palette: 1,
        feel: 1,
    },
    // Toggle scrollbar off cleanly.
    WorldParams {
        offset_y: 180.75,
        chassis: Some(Elevation::Sunken),
        scrollbar: false,
        vp_h: 140.0,
        content_h: 400.0,
        show_tall: false,
        scheme: 1,
        palette: 1,
        feel: 1,
    },
    WorldParams {
        offset_y: 0.0,
        chassis: Some(Elevation::Float),
        scrollbar: true,
        vp_h: 180.0,
        content_h: 500.0,
        show_tall: false,
        scheme: 1,
        palette: 1,
        feel: 0,
    },
];

#[test]
fn scroll_incremental_equals_fresh_oracle() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 440, 2.0);
    let (themes, slate, teal, alt, scroll_st, model_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scroll = lease.insert_state(ScrollState::new);
        let model = lease.insert_state(|cx| OracleScrollModel {
            chassis: cx.local(Some(Elevation::Sunken)),
            scrollbar: cx.local(false),
            vp_h: cx.local(140.0),
            content_h: cx.local(400.0),
            show_tall: cx.local(false),
        });
        (themes, slate, teal, alt, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(OracleScrollScreen {
        scroll: scroll_st,
        model: model_st,
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);

    for (i, p) in ORACLE_STEPS.into_iter().enumerate() {
        let prev_vp_h = ScrollState::extent(&phases.lease(), scroll_st)
            .viewport
            .height;
        ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, p.offset_y);
        phases.lease().update(model_st, |m, marks| {
            m.chassis.set(marks, p.chassis);
            m.scrollbar.set(marks, p.scrollbar);
            m.vp_h.set(marks, p.vp_h);
            m.content_h.set(marks, p.content_h);
            m.show_tall.set(marks, p.show_tall);
        });
        themes.set_scheme(
            &mut phases.lease(),
            if p.scheme == 1 {
                slate
            } else {
                SchemeId::INSTALLED
            },
        );
        themes.set_palette(
            &mut phases.lease(),
            if p.palette == 1 {
                teal
            } else {
                PaletteId::INSTALLED
            },
        );
        themes.set_feel(
            &mut phases.lease(),
            if p.feel == 1 { alt } else { FeelId::INSTALLED },
        );
        step_frame(&mut phases, &mut delta, false);
        rows.apply(&delta);
        if i == 4 {
            let next_vp_h = ScrollState::extent(&phases.lease(), scroll_st)
                .viewport
                .height;
            assert!(
                (next_vp_h - prev_vp_h).abs() > 1.0,
                "step {i} must genuinely resize the scroll port viewport (was {prev_vp_h}, now {next_vp_h})"
            );
        }
        assert_eq!(phases.recheck_paint(), [], "step {i} recheck_paint");
        let inc = capture_incremental_world(&phases, &rows);
        let fresh = build_fresh_world(p);
        assert_eq!(inc, fresh, "step {i}: incremental != fresh");
    }
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
}

// =============================================================================
// 6. R1 zero-size viewport, R2/R3 extent reactivity, zero deferred & controls
// =============================================================================

kui_core::state! {
    struct ZeroVpModel {
        vp_w: Local<f32>,
        vp_h: Local<f32>,
    }
}

#[derive(PartialEq)]
struct ZeroVpScreen {
    scroll: StateId<ScrollState>,
    model: StateId<ZeroVpModel>,
    style: StyleId,
}

impl Component for ZeroVpScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let m = ui.state(self.model);
        let w = *ui.read(&m.vp_w);
        let h = *ui.read(&m.vp_h);
        ui.sized(SizedBox::fixed(Size::new(w, h))).show(|ui| {
            ui.scroll(scroll).show(|ui| {
                ui.sized(SizedBox::fixed(Size::new(220.0, 400.0)))
                    .show(|ui| {
                        ui.column().gap(4.0).show(|ui| {
                            ui.add(Label::text("Hidden when collapsed", self.style));
                            ui.add(Button::labeled("Press", self.style, ()).primary());
                        });
                    });
            });
        });
    }
}

#[test]
fn zero_size_viewport_hides_content_and_recovers_on_resize() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 200, 1.0);
    let (themes, scroll_st, model_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 100.0));
        let model = lease.insert_state(|cx| ZeroVpModel {
            vp_w: cx.local(220.0),
            vp_h: cx.local(0.0),
        });
        (themes, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(ZeroVpScreen {
        scroll: scroll_st,
        model: model_st,
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();

    // (220, 0): collapsed height must set scroll row opacity == 0.0.
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    let scroll_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    assert_eq!(
        rows.get(row_id).opacity,
        0.0,
        "(220, 0) scroll must hide content via opacity == 0.0"
    );
    assert_eq!(phases.hit(Point::new(10.0, 10.0)), None);

    // (0, 140): collapsed width must also set scroll row opacity == 0.0.
    phases.lease().update(model_st, |m, marks| {
        m.vp_w.set(marks, 0.0);
        m.vp_h.set(marks, 140.0);
    });
    step_frame(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(
        rows.get(row_id).opacity,
        0.0,
        "(0, 140) scroll must hide content via opacity == 0.0"
    );
    assert_eq!(phases.hit(Point::new(10.0, 10.0)), None);

    // Resize back to (220, 140): restores opacity == 1.0, clip params, and offset.
    phases.lease().update(model_st, |m, marks| {
        m.vp_w.set(marks, 220.0);
        m.vp_h.set(marks, 140.0);
    });
    let (v, _) = step_frame(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(v.lane(PROPS), 1);
    let restored = rows.get(row_id);
    assert_eq!(restored.opacity, 1.0);
    assert_eq!(restored.params, [0.0, 0.0, 220.0, 140.0]);
    assert_eq!(restored.affine[2], [0.0, -100.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, -100.0]);
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 100.0]
    );
    // Positive hit-test control at the same point that returned None while collapsed.
    assert!(
        phases.hit(Point::new(10.0, 10.0)).is_some(),
        "recovered (220, 140) scroll must hit at (10, 10)"
    );
}

kui_core::state! {
    struct TwoChildModel {
        show_tall: Local<bool>,
        show_short: Local<bool>,
        tall_h: Local<f32>,
        short_h: Local<f32>,
    }
}

#[derive(PartialEq)]
struct TwoChildScrollScreen {
    scroll: StateId<ScrollState>,
    model: StateId<TwoChildModel>,
}

impl Component for TwoChildScrollScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let m = ui.state(self.model);
        let show_tall = *ui.read(&m.show_tall);
        let show_short = *ui.read(&m.show_short);
        let tall_h = *ui.read(&m.tall_h);
        let short_h = *ui.read(&m.short_h);
        ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)))
            .show(|ui| {
                ui.scroll(scroll).show(|ui| {
                    if show_tall {
                        ui.keyed(0, |ui| {
                            ui.add(kui_widgets::Spacer::fixed(Size::new(220.0, tall_h)));
                        });
                    }
                    if show_short {
                        ui.keyed(1, |ui| {
                            ui.add(kui_widgets::Spacer::fixed(Size::new(220.0, short_h)));
                        });
                    }
                });
            });
    }
}

fn mount_two_child(
    show_tall: bool,
    show_short: bool,
    tall_h: f32,
    short_h: f32,
    offset_y: f32,
) -> (
    Phases,
    StateId<ScrollState>,
    StateId<TwoChildModel>,
    RowMirror,
) {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 200, 1.0);
    let (themes, scroll, model) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, offset_y));
        let model = lease.insert_state(|cx| TwoChildModel {
            show_tall: cx.local(show_tall),
            show_short: cx.local(show_short),
            tall_h: cx.local(tall_h),
            short_h: cx.local(short_h),
        });
        (themes, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(TwoChildScrollScreen { scroll, model }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    (phases, scroll, model, rows)
}

#[test]
fn unmount_of_tallest_child_reclamps() {
    let (mut phases, scroll_st, model_st, mut rows) =
        mount_two_child(true, true, 2_000.0, 100.0, 1_500.0);
    let scroll_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();

    // Control before removal: scroll translation is -1500.
    assert_eq!(rows.get(row_id).affine[2], [0.0, -1_500.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, -1_500.0]);
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 1_500.0]
    );

    // Unmount tall direct child: extent drops to 100, Props runs (0 Paint, 0 deferred),
    // scroll translation and child_offset reclamp to 0 and match a fresh build.
    let mut delta = FrameDelta::with_capacity(CAP);
    phases
        .lease()
        .update(model_st, |m, marks| m.show_tall.set(marks, false));
    let (v, frame) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(frame.deferred, 0);
    assert_eq!(v.lane(PROPS), 1, "unmounting tallest child must run Props");
    assert_eq!(v.lane(PAINT), 0, "unmounting tallest child runs 0 Paint");
    assert_eq!(rows.get(row_id).affine[2], [0.0, 0.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, 0.0]);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 1_500.0],
        "raw stored offset stays 1500"
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 0.0],
        "shown_offset reclamps to 0"
    );
    let (fresh, _, _, fresh_rows) = mount_two_child(false, true, 2_000.0, 100.0, 1_500.0);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh, &fresh_rows),
        "unmount of tallest child must match fresh mount"
    );

    // Control: removing the SHORT child instead leaves extent == 2000 -> Props == 0!
    let (mut ctrl, ctrl_scroll, ctrl_model, mut ctrl_rows) =
        mount_two_child(true, true, 2_000.0, 100.0, 1_500.0);
    let ctrl_node = nodes_of::<ScrollPortBody>(&ctrl)[0];
    let ctrl_row_id = ctrl.nodes().node(ctrl_node).unwrap().rows().get(0).unwrap();
    ctrl.lease()
        .update(ctrl_model, |m, marks| m.show_short.set(marks, false));
    let (vc, fc) = step_frame_full(&mut ctrl, &mut delta, false);
    ctrl_rows.apply(&delta);
    assert_eq!(fc.deferred, 0);
    assert_eq!(
        vc.lane(PROPS),
        0,
        "removing short child leaves extent unchanged"
    );
    assert_eq!(vc.lane(PAINT), 0);
    assert_eq!(ctrl_rows.get(ctrl_row_id).affine[2], [0.0, -1_500.0]);
    assert_eq!(ctrl.child_offset(ctrl_node), [0.0, -1_500.0]);
    assert_eq!(
        ScrollState::shown_offset(&ctrl.lease(), ctrl_scroll, ScrollAxes::Vertical),
        [0.0, 1_500.0]
    );
}

#[test]
fn content_resize_alone_reclamps() {
    let (mut phases, scroll_st, model_st, mut rows) =
        mount_two_child(true, false, 2_000.0, 0.0, 1_500.0);
    let scroll_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    assert_eq!(rows.get(row_id).affine[2], [0.0, -1_500.0]);

    let mut delta = FrameDelta::with_capacity(CAP);
    phases
        .lease()
        .update(model_st, |m, marks| m.tall_h.set(marks, 100.0));
    let (v, frame) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(frame.deferred, 0);
    assert_eq!(v.lane(PROPS), 1);
    assert_eq!(v.lane(PAINT), 0);
    assert_eq!(rows.get(row_id).affine[2], [0.0, 0.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, 0.0]);
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 0.0]
    );
    let (fresh, _, _, fresh_rows) = mount_two_child(true, false, 100.0, 0.0, 1_500.0);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh, &fresh_rows)
    );
}

#[test]
fn child_resize_below_the_extent_runs_no_props() {
    let (mut phases, scroll_st, model_st, mut rows) =
        mount_two_child(true, true, 2_000.0, 100.0, 1_500.0);
    let mut delta = FrameDelta::with_capacity(CAP);

    // Growing short child 100 -> 300 leaves max content height 2000 -> Place runs, Props == 0!
    phases
        .lease()
        .update(model_st, |m, marks| m.short_h.set(marks, 300.0));
    let (v, frame) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(frame.deferred, 0);
    assert!(v.lane(PLACE) >= 1, "Place ran for child resize");
    assert_eq!(v.lane(PROPS), 0, "unchanged extent runs 0 Props");
    assert_eq!(v.lane(PAINT), 0);
    assert_eq!(
        ScrollState::extent(&phases.lease(), scroll_st)
            .content
            .height,
        2_000.0
    );

    // Control: growing short child 300 -> 2500 increases extent -> Props == 1!
    phases
        .lease()
        .update(model_st, |m, marks| m.short_h.set(marks, 2_500.0));
    let (v2, frame2) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(frame2.deferred, 0);
    assert_eq!(v2.lane(PROPS), 1, "growing past tallest child runs Props");
    assert_eq!(v2.lane(PAINT), 0);
    assert_eq!(
        ScrollState::extent(&phases.lease(), scroll_st)
            .content
            .height,
        2_500.0
    );
}

#[test]
fn extent_write_defers_nothing() {
    // Config::default() has strict_phase_writes == true; any write to a lane
    // already run would panic in debug builds AND increment Frame::deferred.
    let mut cfg = Config::default();
    assert!(cfg.strict_phase_writes);
    cfg.nodes = 256;
    cfg.rows = 64;
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(300, 200, 1.0);
    let (themes, scroll_st, model_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 400.0));
        let model = lease.insert_state(|cx| TwoChildModel {
            show_tall: cx.local(true),
            show_short: cx.local(true),
            tall_h: cx.local(1_000.0),
            short_h: cx.local(100.0),
        });
        (themes, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(TwoChildScrollScreen {
        scroll: scroll_st,
        model: model_st,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, f0) = step_frame_full(&mut phases, &mut delta, true);
    assert_eq!(f0.deferred, 0);

    phases
        .lease()
        .update(model_st, |m, marks| m.tall_h.set(marks, 500.0));
    let (_, f1) = step_frame_full(&mut phases, &mut delta, false);
    assert_eq!(f1.deferred, 0);

    phases
        .lease()
        .update(model_st, |m, marks| m.show_tall.set(marks, false));
    let (_, f2) = step_frame_full(&mut phases, &mut delta, false);
    assert_eq!(f2.deferred, 0);

    phases.set_viewport(240, 160, 1.0);
    let (_, f3) = step_frame_full(&mut phases, &mut delta, false);
    assert_eq!(f3.deferred, 0);

    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 20.0);
    let (_, f4) = step_frame_full(&mut phases, &mut delta, false);
    assert_eq!(f4.deferred, 0);
}

/// Planted broken-body control: stores `content` as an untracked body field
/// written in `Place` and read in `Props`, without writing `ScrollState::extent`.
struct FixedBoxBody(Size);

impl Body for FixedBoxBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(self.0)
    }
}

struct StaleBodyScrollBody {
    state: StateId<ScrollState>,
    model: StateId<TwoChildModel>,
    tall_child: Option<NodeId>,
    short_child: Option<NodeId>,
    content: Size,
    viewport: Size,
}

impl Body for StaleBodyScrollBody {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let show_tall = *rd.local(&rd.state(self.model).show_tall);
        let me = cx.node();
        if self.short_child.is_none() {
            self.short_child = Some(
                cx.mount(
                    Some(me),
                    At::End,
                    MountSpec::new(NodeKind::of(CatalogId::TEST, 22)),
                    FixedBoxBody(Size::new(220.0, 100.0)),
                )
                .expect("mount short"),
            );
        }
        match (show_tall, self.tall_child) {
            (true, None) => {
                self.tall_child = Some(
                    cx.mount(
                        Some(me),
                        At::Start,
                        MountSpec::new(NodeKind::of(CatalogId::TEST, 22)),
                        FixedBoxBody(Size::new(220.0, 2_000.0)),
                    )
                    .expect("mount tall"),
                );
            }
            (false, Some(id)) => {
                let _ = cx.unmount(id, |_| {});
                self.tall_child = None;
            }
            _ => {}
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        let inner = Constraints {
            min: Size::ZERO,
            max: Size::new(c.max.width, f32::INFINITY),
        };
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, inner);
            content = Size::new(
                content.width.max(measured.width),
                content.height.max(measured.height),
            );
        }
        c.constrain(content)
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, 0.0);
            let s = cx.child_size(child);
            content = Size::new(content.width.max(s.width), content.height.max(s.height));
        }
        // Bug: plain body fields with no dependency edge to Props!
        self.content = content;
        self.viewport = cx.size();
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let raw = *rd.local(rd.state(self.state).offset());
        let max_y = (self.content.height - self.viewport.height).max(0.0);
        let sy = raw[1].clamp(0.0, max_y);
        if let Some(scroll_id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(0.0, -sy);
            row.params = [0.0, 0.0, self.viewport.width, self.viewport.height];
            cx.delta().write_row(scroll_id, row);
        }
        cx.set_child_offset(0.0, -sy);
    }
}

#[test]
fn planted_body_field_control_caught_by_incremental_oracle() {
    let mount = |show_tall: bool| {
        let (cfg, _) = text_config();
        let mut phases = Phases::new(cfg, || {}, ());
        phases.set_viewport(220, 140, 1.0);
        let (node, model) = {
            let mut lease = phases.lease();
            let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 1_500.0));
            let model = lease.insert_state(|cx| TwoChildModel {
                show_tall: cx.local(show_tall),
                show_short: cx.local(true),
                tall_h: cx.local(2_000.0),
                short_h: cx.local(100.0),
            });
            let root = lease.root();
            let spec = MountSpec {
                rows: 1,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 21))
                    .segment(SegmentSpec {
                        overlay: false,
                        root: true,
                    })
                    .child_row(0)
            };
            let node = lease
                .mount(
                    Some(root),
                    At::End,
                    spec,
                    StaleBodyScrollBody {
                        state: scroll,
                        model,
                        tall_child: None,
                        short_child: None,
                        content: Size::ZERO,
                        viewport: Size::ZERO,
                    },
                )
                .expect("mount stale scroll");
            (node, model)
        };
        let mut delta = FrameDelta::with_capacity(CAP);
        let mut rows = RowMirror::default();
        step_frame(&mut phases, &mut delta, true);
        rows.apply(&delta);
        (phases, node, model, rows)
    };

    let (mut inc, inc_node, model, mut inc_rows) = mount(true);
    let mut delta = FrameDelta::with_capacity(CAP);
    inc.lease()
        .update(model, |m, marks| m.show_tall.set(marks, false));
    step_frame(&mut inc, &mut delta, false);
    inc_rows.apply(&delta);

    let (fresh, fresh_node, _, fresh_rows) = mount(false);
    let inc_row_id = inc.nodes().node(inc_node).unwrap().rows().get(0).unwrap();
    let fresh_row_id = fresh
        .nodes()
        .node(fresh_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();

    // The untracked body field missed Props: incremental stays at -1500 while
    // fresh clamps to 0 — proving our incremental-vs-fresh oracle catches R3!
    assert_ne!(
        inc_rows.get(inc_row_id),
        fresh_rows.get(fresh_row_id),
        "planted stale-body control must diverge from fresh on unmount"
    );
    assert_ne!(inc.child_offset(inc_node), fresh.child_offset(fresh_node));
}

// =============================================================================
// 7. W2a-sb foreground scrollbar: thumb_follows_content_alone, wheel & click
//    pass-through over strip (with POINTER control), and toggle mount/unmount
// =============================================================================

kui_core::state! {
    struct BarContentModel {
        content_h: Local<f32>,
        scrollbar: Local<bool>,
    }
}

#[derive(PartialEq)]
struct BarContentScreen {
    scroll: StateId<ScrollState>,
    model: StateId<BarContentModel>,
}

impl Component for BarContentScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let m = ui.state(self.model);
        let content_h = *ui.read(&m.content_h);
        let scrollbar = *ui.read(&m.scrollbar);
        // Outer 228x148 with SUNKEN chassis (4 pt R7 inset) gives an inner port
        // of exactly 220x140 (track_len = 136 pt under &kui_widgets::probe::FEEL).
        ui.sized(SizedBox::fixed(Size::new(228.0, 148.0)))
            .show(|ui| {
                ui.scroll(scroll)
                    .chassis(Elevation::Sunken)
                    .scrollbar(scrollbar)
                    .show(|ui| {
                        ui.add(kui_widgets::Spacer::fixed(Size::new(220.0, content_h)));
                    });
            });
    }
}

fn mount_bar_content(
    content_h: f32,
    scrollbar: bool,
    offset_y: f32,
    use_alt_feel: bool,
) -> (
    Phases,
    Themes,
    FeelId,
    StateId<ScrollState>,
    StateId<BarContentModel>,
    RowMirror,
) {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 220, 1.0);
    let (themes, alt, scroll, model) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, offset_y));
        let model = lease.insert_state(|cx| BarContentModel {
            content_h: cx.local(content_h),
            scrollbar: cx.local(scrollbar),
        });
        (themes, alt, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(BarContentScreen { scroll, model }));
    if use_alt_feel {
        themes.set_feel(&mut phases.lease(), alt);
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    (phases, themes, alt, scroll, model, rows)
}

#[test]
fn thumb_follows_content_alone() {
    let (mut phases, themes, alt, _scroll_st, model_st, mut rows) =
        mount_bar_content(280.0, true, 40.0, false);
    let frame_node = nodes_of::<ScrollFrameBody>(&phases)[0];
    let bar_node = nodes_of::<ScrollBarBody>(&phases)[0];

    let (init_quads, _) = segment_records(&replay_delta(&phases), bar_node);
    assert_eq!(init_quads.len(), 2, "vertical track + thumb quads");
    // track_len = 140 - 4 = 136; at content_h = 280, thumb = 136 * (140/280) = 68.0.
    let thumb_len_before = init_quads[1].rect[3] - init_quads[1].rect[1];
    assert!((thumb_len_before - 68.0).abs() < 1e-4, "{thumb_len_before}");

    // Control: writing the same content height (280 -> 280) runs nothing.
    let mut delta = FrameDelta::with_capacity(CAP);
    phases
        .lease()
        .update(model_st, |m, marks| m.content_h.set(marks, 280.0));
    let (v_noop, f_noop) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(f_noop.deferred, 0);
    assert_eq!(lane_counts(v_noop), [0, 0, 0, 0, 0]);
    assert!(delta.segments().is_empty());

    // Double content height (280 -> 560) with nothing else changed:
    // ScrollBar's Paint runs once, ScrollFrame's Paint does NOT run, thumb
    // height halves (68 -> 34), deferred == 0, and incremental == fresh!
    phases
        .lease()
        .update(model_st, |m, marks| m.content_h.set(marks, 560.0));
    let (v, frame) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(frame.deferred, 0);
    assert_eq!(
        v.lane(PAINT),
        1,
        "only ScrollBar paints on content resize: {v:?}"
    );
    assert_eq!(
        v.lane(PROPS),
        3,
        "ScrollPort + ScrollBar update Props, and the grip's slot re-reads the extent"
    );
    assert_eq!(delta.segments().len(), 1);
    assert_eq!(delta.segments()[0].id.index(), bar_node.index());
    assert!(
        !delta
            .segments()
            .iter()
            .any(|s| s.id.index() == frame_node.index()),
        "ScrollFrame chassis must NOT repaint on content resize"
    );
    let (after_quads, _) = segment_records(&replay_delta(&phases), bar_node);
    assert_eq!(after_quads.len(), 2);
    let thumb_len_after = after_quads[1].rect[3] - after_quads[1].rect[1];
    assert!(
        (thumb_len_after - 0.5 * thumb_len_before).abs() < 1e-4,
        "thumb must halve from {thumb_len_before} to {}, got {thumb_len_after}",
        0.5 * thumb_len_before
    );
    let (fresh, _, _, _, _, fresh_rows) = mount_bar_content(560.0, true, 40.0, false);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh, &fresh_rows),
        "content-only resize with scrollbar must match fresh mount"
    );

    // Growing further (560 -> 1000) clamps thumb length to kui_widgets::probe::FEEL.min_thumb (24.0).
    phases
        .lease()
        .update(model_st, |m, marks| m.content_h.set(marks, 1_000.0));
    let (v_min, f_min) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(f_min.deferred, 0);
    assert_eq!(v_min.lane(PAINT), 1);
    let (min_quads, _) = segment_records(&replay_delta(&phases), bar_node);
    let thumb_len_min = min_quads[1].rect[3] - min_quads[1].rect[1];
    assert!((thumb_len_min - 24.0).abs() < 1e-4, "{thumb_len_min}");

    // Theme feel switch changing ScrollMetrics (ALT_FEEL: thickness=8, inset=3, min_thumb=28)
    // updates ScrollBar geometry automatically and matches fresh!
    themes.set_feel(&mut phases.lease(), alt);
    step_frame(&mut phases, &mut delta, false);
    rows.apply(&delta);
    let (alt_quads, _) = segment_records(&replay_delta(&phases), bar_node);
    let alt_w = alt_quads[1].rect[2] - alt_quads[1].rect[0];
    let alt_h = alt_quads[1].rect[3] - alt_quads[1].rect[1];
    assert!((alt_w - 8.0).abs() < 1e-4, "ALT_FEEL thickness: {alt_w}");
    assert!((alt_h - 28.0).abs() < 1e-4, "ALT_FEEL min_thumb: {alt_h}");
    let (fresh_alt, _, _, _, _, fresh_alt_rows) = mount_bar_content(1_000.0, true, 40.0, true);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_alt, &fresh_alt_rows)
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct StripHitScreen {
    scroll: StateId<ScrollState>,
    clicks: StateId<ListClickState>,
    style: StyleId,
    rows: u32,
}

impl Component for StripHitScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let scroll = self.scroll;
        let clicks = self.clicks;
        ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)))
            .show(|ui| {
                ui.scroll(scroll).scrollbar(true).show(|ui| {
                    ui.column().show(|ui| {
                        for row in 0..self.rows {
                            ui.keyed(u64::from(row), |ui| {
                                ui.sized(SizedBox::fixed(Size::new(220.0, 35.0)))
                                    .show(|ui| {
                                        ui.add(Button::labeled(
                                            "Wide",
                                            self.style,
                                            Action::new(clicks, row, on_row_click),
                                        ));
                                    });
                            });
                        }
                    });
                });
            });
    }
}

/// Control for the hit rule the grips rely on: a foreground sibling WITH
/// `NodeFlags::POINTER` takes the clicks over its rect from the content under
/// it, and one without passes them through. So `ScrollBar` (the port's size)
/// carries none, and a grip's slot moves its `POINTER` grip out of reach
/// while its bar does not show.
struct ClickTargetBody(StateId<ListClickState>);

impl Body for ClickTargetBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }

    fn event(
        &mut self,
        cx: &mut kui_core::phase::EventCx<'_>,
        event: &kui_core::input::Event<'_>,
    ) -> kui_core::input::Handled {
        if matches!(event, kui_core::input::Event::Up { .. }) {
            cx.lease()
                .update(self.0, |m, marks| m.total_clicks.edit(marks, |n| *n += 1));
            kui_core::input::Handled::Yes
        } else {
            kui_core::input::Handled::No
        }
    }
}

struct PointerBarBody;

impl Body for PointerBarBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }
}

struct PointerBarControlRoot {
    clicks: StateId<ListClickState>,
    bar_pointer: bool,
    button: Option<NodeId>,
    bar: Option<NodeId>,
}

impl Body for PointerBarControlRoot {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let me = cx.node();
        if self.button.is_none() {
            let spec = MountSpec {
                flags: NodeFlags::POINTER,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 25))
            };
            self.button = Some(
                cx.mount(Some(me), At::End, spec, ClickTargetBody(self.clicks))
                    .expect("mount click target"),
            );
        }
        if self.bar.is_none() {
            let flags = if self.bar_pointer {
                NodeFlags::POINTER
            } else {
                NodeFlags::NONE
            };
            let spec = MountSpec {
                flags,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 23))
            };
            self.bar = Some(
                cx.mount(Some(me), At::End, spec, PointerBarBody)
                    .expect("mount pointer bar"),
            );
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let vp = Size::new(220.0, 140.0);
        if let Some(btn) = self.button {
            let _ = cx.measure(btn, Constraints::tight(Size::new(220.0, 35.0)));
        }
        if let Some(bar) = self.bar {
            let _ = cx.measure(bar, Constraints::tight(vp));
        }
        vp
    }

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        if let Some(btn) = self.button {
            cx.place(btn, 0.0, 0.0);
        }
        if let Some(bar) = self.bar {
            cx.place(bar, 0.0, 0.0);
        }
    }
}

/// The strip screen with `rows` rows of 35 points in a 220 by 140 port,
/// after its first (FULL) frame.
fn mount_strip(
    rows: u32,
) -> (
    Phases,
    StateId<ScrollState>,
    StateId<ListClickState>,
    RowMirror,
) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 180, 1.0);
    let (themes, scroll_st, click_st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(ScrollState::new);
        let clicks = lease.insert_state(|cx| ListClickState {
            last_clicked: cx.local(None),
            total_clicks: cx.local(0),
            toggled_row: cx.local(None),
        });
        (themes, scroll, clicks)
    };
    let mut phases = unrooted.root(themes.root(StripHitScreen {
        scroll: scroll_st,
        clicks: click_st,
        style,
        rows,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut mirror = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    mirror.apply(&delta);
    (phases, scroll_st, click_st, mirror)
}

fn clicks_of(phases: &mut Phases, st: StateId<ListClickState>) -> (Option<u32>, u32) {
    let lease = phases.lease();
    let m = lease.state(st).unwrap();
    (*m.last_clicked.get(&lease), *m.total_clicks.get(&lease))
}

#[test]
fn wheel_over_the_strip_scrolls_and_the_strip_takes_presses_only_while_its_bar_shows() {
    let (mut phases, scroll_st, click_st, mut rows) = mount_strip(12);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();

    let bar_node = nodes_of::<ScrollBarBody>(&phases)[0];
    let bar_row_y = phases
        .nodes()
        .node(bar_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let buttons = nodes_of::<ButtonBody<Action<ListClickState, u32, ()>>>(&phases);
    assert_eq!(buttons.len(), 12);
    let grips = nodes_of::<ScrollGripBody>(&phases);
    assert_eq!(grips.len(), 1, "one grip on a vertical scroll");
    assert_eq!(nodes_of::<ScrollGripSlotBody>(&phases).len(), 1);

    // Point squarely inside the vertical scrollbar thumb strip:
    // track x = [220 - 2 - 6, 220 - 2] = [212, 218], thumb y = [2, 2 + 45.33];
    // the grip's strip is the track and its insets, x = [210, 220).
    let strip_pt = Point::new(215.0, 18.0);
    // Beside the strip, over the same row.
    let beside_pt = Point::new(205.0, 18.0);

    // 1. While the bar shows, a press on the strip is the grip's: no row
    //    under it hears it. Beside the strip, the row does.
    assert_eq!(phases.hit(strip_pt), Some(grips[0]));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(strip_pt), down(strip_pt), up(strip_pt)],
    );
    rows.apply(&delta);
    assert_eq!(clicks_of(&mut phases, click_st), (None, 0));
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 0.0],
        "a press and release on the thumb with no move scrolls nothing"
    );
    assert_eq!(
        phases.hit(beside_pt),
        Some(buttons[0]),
        "beside the strip, the row takes the press"
    );
    send_inputs(&mut phases, &mut pending, &mut delta, &click(beside_pt));
    rows.apply(&delta);
    assert_eq!(clicks_of(&mut phases, click_st), (Some(0), 1));

    // 2. Wheel directly over the scrollbar strip scrolls ScrollFrame and moves
    //    both ScrollPort and ScrollBar thumb in Props only (2 RowWrites): the
    //    grip passes the wheel up, and its slot reads no position. (The move
    //    onto the strip is a frame of its own: the row beside it loses its
    //    hover there and repaints.)
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(strip_pt)]);
    rows.apply(&delta);
    let (v, shown) = send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -70.0, WheelPhase::None)],
    );
    rows.apply(&delta);
    assert!(shown);
    assert_eq!(lane_counts(v), [0, 0, 0, 0, 2]);
    assert_eq!(delta.rows().len(), 2);
    assert!(delta.segments().is_empty());
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 70.0]
    );
    assert!(
        rows.get(bar_row_y).affine[2][1] > 0.0,
        "thumb row must translate down after wheel over strip"
    );

    // Beside the strip now hits row 2 (content y = 70..105 -> vp y = 0..35).
    assert_eq!(phases.hit(beside_pt), Some(buttons[2]));
    send_inputs(&mut phases, &mut pending, &mut delta, &click(beside_pt));
    assert_eq!(clicks_of(&mut phases, click_st), (Some(2), 2));

    // 3. With nothing to scroll (3 rows, 105 < 140) no bar shows: the slot
    //    keeps its grip out of reach, and the row under the strip takes the
    //    press.
    let (mut short, _, short_clicks, _) = mount_strip(3);
    let short_buttons = nodes_of::<ButtonBody<Action<ListClickState, u32, ()>>>(&short);
    assert_eq!(nodes_of::<ScrollGripBody>(&short).len(), 1);
    assert_eq!(
        short.hit(strip_pt),
        Some(short_buttons[0]),
        "with no bar shown, the row under the strip takes the press"
    );
    let mut short_delta = FrameDelta::with_capacity(CAP);
    let mut short_pending = Pending::new();
    send_inputs(
        &mut short,
        &mut short_pending,
        &mut short_delta,
        &[move_to(strip_pt), down(strip_pt), up(strip_pt)],
    );
    assert_eq!(clicks_of(&mut short, short_clicks), (Some(0), 1));

    // 4. Control: a foreground sibling with `NodeFlags::POINTER` takes the
    //    hit over content; one without passes it through.
    assert_pointer_bar_blocks_strip_click(strip_pt);
}

fn assert_pointer_bar_blocks_strip_click(strip_pt: Point) {
    let run_control = |bar_pointer: bool| {
        let (cfg2, _) = text_config();
        let mut ctrl = Phases::new(cfg2, || {}, ());
        ctrl.set_viewport(240, 180, 1.0);
        let (ctrl_clicks, holder_id) = {
            let mut lease = ctrl.lease();
            let clicks = lease.insert_state(|cx| ListClickState {
                last_clicked: cx.local(None),
                total_clicks: cx.local(0),
                toggled_row: cx.local(None),
            });
            let root = lease.root();
            let holder = lease
                .mount(
                    Some(root),
                    At::End,
                    MountSpec::new(NodeKind::of(CatalogId::TEST, 24)),
                    PointerBarControlRoot {
                        clicks,
                        bar_pointer,
                        button: None,
                        bar: None,
                    },
                )
                .expect("mount holder");
            (clicks, holder)
        };
        let mut ctrl_delta = FrameDelta::with_capacity(CAP);
        let mut ctrl_pending = Pending::new();
        step_frame(&mut ctrl, &mut ctrl_delta, true);
        let holder_body = ctrl.body::<PointerBarControlRoot>(holder_id).unwrap();
        let ptr_bar_id = holder_body.bar.unwrap();
        let ptr_btn_id = holder_body.button.unwrap();
        let hit = ctrl.hit(strip_pt);
        send_inputs(
            &mut ctrl,
            &mut ctrl_pending,
            &mut ctrl_delta,
            &[move_to(strip_pt), down(strip_pt), up(strip_pt)],
        );
        let total = {
            let lease = ctrl.lease();
            *lease.state(ctrl_clicks).unwrap().total_clicks.get(&lease)
        };
        (hit, ptr_btn_id, ptr_bar_id, total)
    };
    let (hit_no_ptr, btn_no_ptr, _, clicks_no_ptr) = run_control(false);
    assert_eq!(hit_no_ptr, Some(btn_no_ptr));
    assert_eq!(clicks_no_ptr, 1);

    let (hit_ptr, btn_ptr, bar_ptr, clicks_ptr) = run_control(true);
    assert_eq!(
        hit_ptr,
        Some(bar_ptr),
        "positive control: POINTER bar must capture hit over the strip"
    );
    assert_ne!(hit_ptr, Some(btn_ptr));
    assert_eq!(
        clicks_ptr, 0,
        "positive control: POINTER bar prevents click from reaching target"
    );
}

#[test]
fn scrollbar_toggle_mounts_and_unmounts_the_bar() {
    let (mut phases, _, _, _scroll_st, model_st, mut rows) =
        mount_bar_content(400.0, false, 60.0, false);
    let frame_node = nodes_of::<ScrollFrameBody>(&phases)[0];
    assert!(
        nodes_of::<ScrollBarBody>(&phases).is_empty(),
        "scrollbar=false mounts no ScrollBarBody"
    );

    let mut delta = FrameDelta::with_capacity(CAP);

    // Toggle false -> true: ScrollBar mounts, ScrollFrame does NOT repaint,
    // incremental == fresh, deferred == 0.
    phases
        .lease()
        .update(model_st, |m, marks| m.scrollbar.set(marks, true));
    let (_, f_on) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(f_on.deferred, 0);
    let bars = nodes_of::<ScrollBarBody>(&phases);
    assert_eq!(bars.len(), 1);
    let bar_node = bars[0];
    assert!(
        !delta
            .segments()
            .iter()
            .any(|s| s.id.index() == frame_node.index()),
        "toggling scrollbar on must NOT repaint ScrollFrame chassis"
    );
    let bar_ref = phases.nodes().node(bar_node).unwrap();
    let bar_origin = bar_ref.origin_row().expect("bar origin_row");
    let bar_row0 = bar_ref.rows().get(0).expect("bar row 0");
    let bar_row1 = bar_ref.rows().get(1).expect("bar row 1");
    let (fresh_on, _, _, _, _, fresh_on_rows) = mount_bar_content(400.0, true, 60.0, false);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_on, &fresh_on_rows)
    );

    // Toggle true -> false: ScrollBar unmounts, its origin_row and both thumb
    // rows appear in delta.removed_rows(), ScrollFrame does NOT repaint, and
    // incremental == fresh!
    phases
        .lease()
        .update(model_st, |m, marks| m.scrollbar.set(marks, false));
    let (_, f_off) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(f_off.deferred, 0);
    assert!(nodes_of::<ScrollBarBody>(&phases).is_empty());
    let removed = delta.removed_rows();
    assert!(
        removed.contains(&bar_origin),
        "bar origin_row must be removed"
    );
    assert!(removed.contains(&bar_row0), "bar row(0) must be removed");
    assert!(removed.contains(&bar_row1), "bar row(1) must be removed");
    assert!(
        !delta
            .segments()
            .iter()
            .any(|s| s.id.index() == frame_node.index()),
        "toggling scrollbar off must NOT repaint ScrollFrame chassis"
    );
    let (fresh_off, _, _, _, _, fresh_off_rows) = mount_bar_content(400.0, false, 60.0, false);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_off, &fresh_off_rows)
    );

    // Toggle false -> true a second time: remounts cleanly and matches fresh.
    phases
        .lease()
        .update(model_st, |m, marks| m.scrollbar.set(marks, true));
    let (_, f_again) = step_frame_full(&mut phases, &mut delta, false);
    rows.apply(&delta);
    assert_eq!(f_again.deferred, 0);
    assert_eq!(nodes_of::<ScrollBarBody>(&phases).len(), 1);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_on, &fresh_on_rows)
    );
    assert_eq!(phases.recheck_paint(), []);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
}

#[derive(PartialEq)]
struct BothBarScreen {
    scroll: StateId<ScrollState>,
    port: Size,
    content: Size,
}

impl Component for BothBarScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let content = self.content;
        ui.sized(SizedBox::fixed(self.port)).show(|ui| {
            ui.scroll(self.scroll).both().scrollbar(true).show(|ui| {
                ui.add(kui_widgets::Spacer::fixed(content));
            });
        });
    }
}

fn mount_both_bar(offset_x: f32, offset_y: f32) -> (Phases, StateId<ScrollState>, RowMirror) {
    mount_both_bar_over(
        Size::new(200.0, 200.0),
        Size::new(600.0, 600.0),
        offset_x,
        offset_y,
    )
}

/// A both-axes scroll with a bar, `port` big over `content`, after its first
/// (FULL) frame.
fn mount_both_bar_over(
    port: Size,
    content: Size,
    offset_x: f32,
    offset_y: f32,
) -> (Phases, StateId<ScrollState>, RowMirror) {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 240, 1.0);
    let (themes, scroll) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, offset_x, offset_y));
        (themes, scroll)
    };
    let mut phases = unrooted.root(themes.root(BothBarScreen {
        scroll,
        port,
        content,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    (phases, scroll, rows)
}

#[test]
fn both_axis_scrollbar_horizontal_and_vertical_thumbs_and_corner() {
    let (mut phases, scroll_st, mut rows) = mount_both_bar(0.0, 0.0);
    let port_node = nodes_of::<ScrollPortBody>(&phases)[0];
    let bar_node = nodes_of::<ScrollBarBody>(&phases)[0];
    let port_row = phases
        .nodes()
        .node(port_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let bar_ref = phases.nodes().node(bar_node).unwrap();
    let bar_row_0 = bar_ref.rows().get(0).expect("vertical thumb row(0)");
    let bar_row_1 = bar_ref.rows().get(1).expect("horizontal thumb row(1)");

    // Four quads (vertical track, horizontal track, vertical thumb, horizontal
    // thumb) with tracks stopping short of the bottom-right corner.
    let (quads, _) = segment_records(&replay_delta(&phases), bar_node);
    assert_eq!(quads.len(), 4, "both-axis scrollbar paints 4 quads");
    let v_track = quads[0].rect;
    let h_track = quads[1].rect;
    assert!(
        v_track[3] <= h_track[1] && h_track[2] <= v_track[0],
        "tracks must reserve the bottom-right corner: v={v_track:?}, h={h_track:?}"
    );
    assert_eq!(rows.get(bar_row_0).affine[2], [0.0, 0.0]);
    assert_eq!(rows.get(bar_row_1).affine[2], [0.0, 0.0]);

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let inside = Point::new(100.0, 100.0);

    // Move inside first, then wheel horizontally: ONLY port_row + bar_row_1
    // are written (2 RowWrites, NOT 3), bar_row_1 translates on X, bar_row_0 is
    // untouched and unchanged, and incremental == fresh!
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(inside)]);
    rows.apply(&delta);
    let (v_x, shown_x) = send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(-120.0, 0.0, WheelPhase::None)],
    );
    rows.apply(&delta);
    assert!(shown_x);
    assert_eq!(lane_counts(v_x), [0, 0, 0, 0, 2]);
    assert!(delta.segments().is_empty());
    let written_x: Vec<_> = delta.rows().iter().map(|w| w.id).collect();
    assert_eq!(
        written_x.len(),
        2,
        "horizontal wheel under ScrollAxes::Both must emit only 2 RowWrites: {written_x:?}"
    );
    assert!(written_x.contains(&port_row));
    assert!(written_x.contains(&bar_row_1));
    assert!(!written_x.contains(&bar_row_0));
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [120.0, 0.0]
    );
    let r1_after_x = rows.get(bar_row_1);
    assert!(
        r1_after_x.affine[2][0] > 0.0 && r1_after_x.affine[2][1] == 0.0,
        "horizontal thumb row(1) must translate along +X: {r1_after_x:?}"
    );
    assert_eq!(
        rows.get(bar_row_0).affine[2],
        [0.0, 0.0],
        "vertical thumb row(0) must stay unchanged on horizontal wheel"
    );
    let (fresh_horiz, _, fresh_horiz_rows) = mount_both_bar(120.0, 0.0);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_horiz, &fresh_horiz_rows),
        "horizontal wheel under Both must match fresh mount"
    );

    // Wheel vertically: ONLY port_row + bar_row_0 are written (2 RowWrites),
    // bar_row_0 translates on Y, bar_row_1 stays untouched, and incremental == fresh!
    let (v_y, shown_y) = send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -90.0, WheelPhase::None)],
    );
    rows.apply(&delta);
    assert!(shown_y);
    assert_eq!(lane_counts(v_y), [0, 0, 0, 0, 2]);
    assert!(delta.segments().is_empty());
    let written_y: Vec<_> = delta.rows().iter().map(|w| w.id).collect();
    assert_eq!(
        written_y.len(),
        2,
        "vertical wheel under ScrollAxes::Both must emit only 2 RowWrites: {written_y:?}"
    );
    assert!(written_y.contains(&port_row));
    assert!(written_y.contains(&bar_row_0));
    assert!(!written_y.contains(&bar_row_1));
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [120.0, 90.0]
    );
    let r0_after_y = rows.get(bar_row_0);
    assert!(
        r0_after_y.affine[2][1] > 0.0 && r0_after_y.affine[2][0] == 0.0,
        "vertical thumb row(0) must translate along +Y: {r0_after_y:?}"
    );
    assert_eq!(rows.get(bar_row_1), r1_after_x);
    let (fresh_both, _, fresh_both_rows) = mount_both_bar(120.0, 90.0);
    assert_eq!(
        capture_incremental_world(&phases, &rows),
        capture_incremental_world(&fresh_both, &fresh_both_rows),
        "vertical wheel after horizontal wheel under Both must match fresh mount"
    );

    assert_eq!(phases.recheck_paint(), []);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
}

/// The scroll offset `kui-render` draws for a `RowKind::Scroll` row with
/// translation `ty` under a window of `scale` (no zoomed ancestor):
/// `Rows::resolve`'s `scroll_step`, which rounds `scale * ty` to whole
/// device pixels and maps that back, and keeps `ty` when it is whole already.
fn painted_scroll(scale: f32, ty: f32) -> f32 {
    let device = scale * ty;
    let whole = device.round();
    if whole == device { ty } else { whole / scale }
}

/// The window origin of `id`: its rect offsets and every ancestor's
/// `child_offset` (the hit-test's view of where it is).
fn window_origin(phases: &Phases, mut id: NodeId) -> [f32; 2] {
    let mut x = 0.0_f32;
    let mut y = 0.0_f32;
    loop {
        let r = phases.rect(id).expect("node rect");
        x += r[0];
        y += r[1];
        let Some(parent) = phases.nodes().node(id).and_then(|n| n.parent()) else {
            break;
        };
        let off = phases.child_offset(parent);
        x += off[0];
        y += off[1];
        id = parent;
    }
    [x, y]
}

/// A [`HitListScreen`] at `scale` (400 by 320 points) scrolled to `raw_y`,
/// after its first (FULL) frame.
struct SnapWindow {
    phases: Phases,
    delta: FrameDelta,
    rows: RowMirror,
    clicks: StateId<ListClickState>,
    port: NodeId,
}

impl SnapWindow {
    fn new(scale: f32, raw_y: f32) -> Self {
        let (cfg, style) = text_config();
        let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
        unrooted.set_viewport((400.0 * scale) as u32, (320.0 * scale) as u32, scale);
        let (themes, scroll_st, clicks) = {
            let mut lease = unrooted.lease();
            let themes = THEME.install(&mut lease);
            let scroll_st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, raw_y));
            let clicks = lease.insert_state(|cx| ListClickState {
                last_clicked: cx.local(None),
                total_clicks: cx.local(0),
                toggled_row: cx.local(None),
            });
            (themes, scroll_st, clicks)
        };
        let mut phases = unrooted.root(themes.root(HitListScreen {
            scroll: scroll_st,
            clicks,
            style,
        }));
        let mut delta = FrameDelta::with_capacity(CAP);
        let mut rows = RowMirror::default();
        step_frame(&mut phases, &mut delta, true);
        rows.apply(&delta);
        let port = nodes_of::<ScrollPortBody>(&phases)[0];
        Self {
            phases,
            delta,
            rows,
            clicks,
            port,
        }
    }

    /// Move the window to `scale` at the same logical size, and frame (not
    /// FULL, as a display change is not).
    fn rescale(&mut self, scale: f32) {
        self.phases
            .set_viewport((400.0 * scale) as u32, (320.0 * scale) as u32, scale);
        step_frame(&mut self.phases, &mut self.delta, false);
        self.rows.apply(&self.delta);
    }

    /// The scroll row's y translation as written.
    fn row_ty(&self) -> f32 {
        let id = self
            .phases
            .nodes()
            .node(self.port)
            .unwrap()
            .rows()
            .get(0)
            .expect("scroll port row");
        let row = self.rows.get(id);
        assert_eq!(row.affine[2][0], 0.0);
        row.affine[2][1]
    }

    /// Assert that at `scale` the row is on whole device pixels, that the
    /// renderer paints it where it is written, and that hit-testing uses
    /// that same offset: all equal to `expected_ty`.
    fn assert_agree(&self, scale: f32, expected_ty: f32, what: &str) {
        let ty = self.row_ty();
        assert_eq!(
            (scale * ty).fract(),
            0.0,
            "{what}: scale={scale} ty={ty}: the row must sit on whole device px"
        );
        assert_eq!(
            ty.to_bits(),
            expected_ty.to_bits(),
            "{what}: scale={scale}: row ty={ty}, expected {expected_ty}"
        );
        assert_eq!(
            painted_scroll(scale, ty).to_bits(),
            ty.to_bits(),
            "{what}: scale={scale}: the renderer must paint the row as written"
        );
        assert_eq!(
            self.phases.child_offset(self.port),
            [0.0, ty],
            "{what}: scale={scale}: child_offset must equal the painted offset"
        );
    }

    /// Click `delta_from_boundary` points from the painted top edge of row
    /// 1 (row 0's bottom) and return the row that took it.
    fn click_near_boundary(&mut self, delta_from_boundary: f32) -> Option<u32> {
        let painted = painted_scroll(self.phases.scale(), self.row_ty());
        // Row 1's button, placed on the device grid (at 1.25x its 30 pt
        // offset is 37.5 px, so it is not at 30): its window origin as
        // hit-testing has it, with the port's `child_offset` swapped for
        // the offset the renderer paints.
        let button = nodes_of::<ButtonBody<Action<ListClickState, u32, ()>>>(&self.phases)[1];
        let [x, y] = window_origin(&self.phases, button);
        let boundary = y - self.phases.child_offset(self.port)[1] + painted;
        let pt = Point::new(x + 40.0, boundary + delta_from_boundary);
        let mut pending = Pending::new();
        send_inputs(&mut self.phases, &mut pending, &mut self.delta, &click(pt));
        let lease = self.phases.lease();
        *lease.state(self.clicks).unwrap().last_clicked.get(&lease)
    }
}

/// Batch 23 #1 (`F-407`): `ScrollPortBody::props` snaps the scroll offset to
/// whole device pixels once and feeds that snapped offset to both the
/// `RowKind::Scroll` row and `PropsCx::set_child_offset`, so hit-testing
/// within `< 0.5` device px of a scrolled child boundary agrees with the
/// pixels the renderer paints, at 1x, 1.25x, 1.5x and 2x.
#[test]
fn scroll_hit_test_and_paint_agree_on_snapped_device_pixels_at_every_scale() {
    // (scale, raw offset, snapped device px, click from the painted row 0/1
    // boundary in points, row expected). Every click lies under half a
    // device px from the snapped boundary, on the side where the unsnapped
    // offset would hit the other row.
    let cases: &[(f32, f32, f32, f32, u32)] = &[
        // 1x: 10.4 -> 10 px; boundary +20.0 (raw +19.6); +19.8 is row 0.
        (1.0, 10.4, -10.0, -0.2, 0),
        // 1x: 10.6 -> 11 px; boundary +19.0 (raw +19.4); +19.2 is row 1.
        (1.0, 10.6, -11.0, 0.2, 1),
        // 1.25x: 10.3 (12.875 px) -> 13 px = 10.4 pt; boundary +19.6 (raw
        // +19.7); +19.65 (0.06 px in) is row 1.
        (1.25, 10.3, -13.0, 0.05, 1),
        // 1.25x: 9.9 (12.375 px) -> 12 px = 9.6 pt; boundary +20.4 (raw
        // +20.1); +20.3 (0.125 px in) is row 0.
        (1.25, 9.9, -12.0, -0.1, 0),
        // 1.5x: 10.4 (15.6 px) -> 16 px = 10.667 pt; boundary +19.333 (raw
        // +19.6); +19.45 (0.17 px in) is row 1.
        (1.5, 10.4, -16.0, 0.116_667, 1),
        // 1.5x: 10.2 (15.3 px) -> 15 px = 10.0 pt; boundary +20.0 (raw
        // +19.8); +19.9 (0.15 px in) is row 0.
        (1.5, 10.2, -15.0, -0.1, 0),
        // 2x: 10.2 (20.4 px) -> 20 px; boundary +20.0 (raw +19.8); +19.9 is
        // row 0.
        (2.0, 10.2, -20.0, -0.1, 0),
        // 2x: 10.4 (20.8 px) -> 21 px; boundary +19.5 (raw +19.6); +19.55
        // is row 1.
        (2.0, 10.4, -21.0, 0.05, 1),
    ];
    for &(scale, raw_y, device_px, delta_from_boundary, expected_row) in cases {
        let mut window = SnapWindow::new(scale, raw_y);
        let what = format!("raw_y={raw_y}");
        window.assert_agree(scale, device_px / scale, &what);
        assert_eq!(
            window.click_near_boundary(delta_from_boundary),
            Some(expected_row),
            "{what} scale={scale}: hit-test must agree with painted row {expected_row}"
        );
    }
}

/// S1 (review of `F-407`): a scale-only change (a window moved between a 2x
/// and a 1x display at the same logical size) re-snaps the scroll row and
/// `child_offset` together. At 2x, 10.5 pt is 21 device px and stays 10.5;
/// at 1x the row must move to -11 (what `round` gives, and what the
/// renderer would paint a stale -10.5 at) and hit-testing with it.
#[test]
fn a_scale_only_change_re_snaps_the_scroll_row_and_child_offset_together() {
    let mut window = SnapWindow::new(2.0, 10.5);
    window.assert_agree(2.0, -10.5, "2x start");

    window.rescale(1.0);
    window.assert_agree(1.0, -11.0, "2x -> 1x");
    // Painted boundary at +19 (stale hit-test: +19.5); +19.25 is row 1.
    assert_eq!(window.click_near_boundary(0.25), Some(1), "2x -> 1x click");

    window.rescale(2.0);
    window.assert_agree(2.0, -10.5, "1x -> 2x");
    // Painted boundary at +19.5 (stale hit-test: +19); +19.25 is row 0.
    assert_eq!(window.click_near_boundary(-0.25), Some(0), "1x -> 2x click");

    window.rescale(1.5);
    // 10.5 pt at 1.5x is 15.75 px -> 16 px = 10.667 pt.
    window.assert_agree(1.5, -16.0 / 1.5, "2x -> 1.5x");

    window.rescale(1.25);
    // 10.5 pt at 1.25x is 13.125 px -> 13 px = 10.4 pt.
    window.assert_agree(1.25, -13.0 / 1.25, "1.5x -> 1.25x");
}

/// `ScrollState::reveal_y` stores no offset past the content's end, and a
/// reveal that needs no scroll pulls back one stored past it.
#[test]
fn a_reveal_stores_no_offset_past_the_end() {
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
            MountSpec::new(NodeKind::new(226))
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
        (themes, st)
    };
    let mut phases = u.root(themes.root(Screen(ScrollApp::scroll(st))));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    let stored = |phases: &mut Phases| {
        let mut y = f32::NAN;
        phases.lease().update(st, |s, _| y = s.scroll.stored_y());
        y
    };

    // The last 20 points with a 40-point margin: 400 + 40 - 100 = 340 is
    // past the end at 300, so 300 is stored.
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [380.0, 400.0], 40.0);
    });
    assert_eq!(stored(&mut phases), 300.0);

    // A span below the content (not laid out yet) may scroll to show it.
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [500.0, 520.0], 0.0);
    });
    assert_eq!(stored(&mut phases), 420.0);

    // Stored past the end, a reveal of a span in view pulls it back.
    phases.lease().update(st, |s, marks| {
        s.scroll.set_offset_in(marks, 0.0, 999.0);
        s.scroll.reveal_y(marks, [300.0, 320.0], 0.0);
    });
    assert_eq!(stored(&mut phases), 300.0);

    // Against a content height the caller names (rows written this frame):
    // 200 points of content in 100 end at 100.
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y_within(marks, [180.0, 200.0], 10.0, 200.0);
    });
    assert_eq!(stored(&mut phases), 100.0);
}

kui_core::state! {
    struct RevealApp {
        scroll: ScrollState,
    }
}

/// A 200 x 400 box: a vertical port 100 points tall scrolls it to 300.
#[derive(Clone, Copy, PartialEq)]
struct TallBox;
struct TallBoxBody;
impl Body for TallBoxBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(200.0, 400.0))
    }
}
impl Widget for TallBox {
    type Body = TallBoxBody;
    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(227))
    }
    fn make() -> TallBoxBody {
        TallBoxBody
    }
}

#[derive(PartialEq)]
struct RevealScreen(kui_core::phase::Lens<RevealApp, ScrollState>);
impl Component for RevealScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.scroll(self.0).vertical().show(|ui| {
            ui.add(TallBox);
        });
    }
}

/// A [`TallBox`] in a 200 x 100 window at `scale`, after `pre` runs before
/// the first frame; the first frame has run.
fn reveal_app(
    scale: f32,
    pre: impl FnOnce(&mut kui_core::phase::Lease<'_>, StateId<RevealApp>),
) -> (Phases, StateId<RevealApp>) {
    let mut u = Phases::unrooted(Config::default(), || {}, |_| {});
    u.set_viewport(200, 100, scale);
    let (themes, st) = {
        let mut lease = u.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| RevealApp {
            scroll: ScrollState::new(cx),
        });
        pre(&mut lease, st);
        (themes, st)
    };
    let mut phases = u.root(themes.root(RevealScreen(RevealApp::scroll(st))));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    phases.frame(true, &mut delta);
    (phases, st)
}

/// The stored vertical offset.
fn stored_y_of(phases: &mut Phases, st: StateId<RevealApp>) -> f32 {
    let mut y = f32::NAN;
    phases.lease().update(st, |s, _| y = s.scroll.stored_y());
    y
}

/// Reveal the box's last 20 points with no margin: 300 once placed.
fn reveal_the_end(lease: &mut kui_core::phase::Lease<'_>, st: StateId<RevealApp>) {
    lease.update(st, |s, marks| s.scroll.reveal_y(marks, [380.0, 400.0], 0.0));
}

/// A span taller than the viewport takes no margin and shows the edge it
/// comes in by; a margin over half the room beside the span centres it; a
/// span's bottom is taken on the device grid for the end's clamp.
#[test]
fn a_reveal_of_a_tall_span_or_with_a_wide_margin_moves_the_least() {
    let (mut phases, st) = reveal_app(1.0, |_, _| {});
    // 250 points in 100, from the top: its bottom edge, 400 - 100.
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [150.0, 400.0], 20.0);
    });
    assert_eq!(stored_y_of(&mut phases, st), 300.0);
    // 300 points in 100, from below: its top edge.
    phases.lease().update(st, |s, marks| {
        s.scroll.reveal_y(marks, [50.0, 350.0], 20.0);
    });
    assert_eq!(stored_y_of(&mut phases, st), 50.0);
    // A 60-point margin around 20 points in 100: 40 fit on each side, so
    // the span is centred: 220 + 40 - 100.
    phases.lease().update(st, |s, marks| {
        s.scroll.set_offset_in(marks, 0.0, 0.0);
        s.scroll.reveal_y(marks, [200.0, 220.0], 60.0);
    });
    assert_eq!(stored_y_of(&mut phases, st), 160.0);
    // A span that ends inside the content's last device pixel ends with
    // it: the port's own end, 300, not 300.4.
    phases.lease().update(st, |s, marks| {
        s.scroll.set_offset_in(marks, 0.0, 0.0);
        s.scroll.reveal_y(marks, [380.0, 400.4], 0.0);
    });
    assert_eq!(stored_y_of(&mut phases, st), 300.0);
}

/// A reveal made before the first Place applies at it, unless an offset
/// written before then cancels it: an equal one too, through the lease
/// or in an update. `cancel_pending_reveal` drops it and says so once.
#[test]
fn a_pending_reveal_applies_at_the_first_place_unless_an_offset_write_cancels_it() {
    let (mut phases, st) = reveal_app(1.0, reveal_the_end);
    assert_eq!(stored_y_of(&mut phases, st), 300.0, "control: applied");

    let (mut phases, st) = reveal_app(1.0, |lease, st| {
        reveal_the_end(lease, st);
        ScrollState::set_offset(lease, RevealApp::scroll(st), 0.0, 0.0);
    });
    assert_eq!(
        stored_y_of(&mut phases, st),
        0.0,
        "an equal set_offset cancels it"
    );

    let (mut phases, st) = reveal_app(1.0, |lease, st| {
        reveal_the_end(lease, st);
        lease.update(st, |s, marks| s.scroll.set_offset_in(marks, 0.0, 0.0));
    });
    assert_eq!(
        stored_y_of(&mut phases, st),
        0.0,
        "an equal set_offset_in cancels it"
    );

    let (mut phases, st) = reveal_app(1.0, |lease, st| {
        reveal_the_end(lease, st);
        ScrollState::set_offset(lease, RevealApp::scroll(st), 0.0, 50.0);
    });
    assert_eq!(
        stored_y_of(&mut phases, st),
        50.0,
        "the written offset stands"
    );

    let (mut phases, st) = reveal_app(1.0, |lease, st| {
        reveal_the_end(lease, st);
        lease.update(st, |s, _| {
            assert!(s.scroll.cancel_pending_reveal(), "one was pending");
            assert!(!s.scroll.cancel_pending_reveal(), "and is gone");
        });
    });
    assert_eq!(stored_y_of(&mut phases, st), 0.0, "cancelled");
}

/// `placed_scale` reads the scale the port last placed at, and 0 before.
#[test]
fn placed_scale_reads_the_ports_scale() {
    for scale in [1.0_f32, 2.0] {
        let (mut phases, st) = reveal_app(scale, |lease, st| {
            lease.update(st, |s, _| assert_eq!(s.scroll.placed_scale(), 0.0));
        });
        let mut placed = f32::NAN;
        phases
            .lease()
            .update(st, |s, _| placed = s.scroll.placed_scale());
        assert_eq!(placed, scale);
    }
}

// =============================================================================
// W5-1: the scroll model seam and the thumb drag
// =============================================================================

fn cancel() -> Input {
    Input::Cancel {
        stamp: Stamp::at(Instant::now()),
    }
}

fn offset_of(phases: &mut Phases, st: StateId<ScrollState>) -> [f32; 2] {
    ScrollState::get_offset(&phases.lease(), st)
}

/// A secondary button's down (`down`) or up at `at`.
fn secondary(down: bool, at: Point) -> Input {
    let stamp = Stamp::at(Instant::now());
    let (button, modifiers) = (Pointer::Secondary, Modifiers::NONE);
    if down {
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
    }
}

/// What a gesture-taking ancestor saw bubble to it: primary clicks, drag
/// starts and long presses.
type Seen = Arc<[AtomicU32; 3]>;

/// A node over the view that takes gestures, as a container that starts its
/// own drag from a press (a tile's move, a sortable list) would: it takes
/// the primary clicks, drag starts and long presses that bubble to it, and
/// counts them. Its host mounts it `POINTER | GESTURES`.
struct GestureCatcher {
    view: Option<Root<BarContentScreen>>,
    seen: Seen,
}

impl Body for GestureCatcher {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(view) = self.view.take() {
            let me = cx.node();
            let spec = MountSpec::new(NodeKind::of(CatalogId::TEST, 27));
            cx.mount(Some(me), At::End, spec, view)
                .expect("mount the view");
        }
    }

    fn event(
        &mut self,
        _cx: &mut kui_core::phase::EventCx<'_>,
        event: &kui_core::input::Event<'_>,
    ) -> kui_core::input::Handled {
        use kui_core::input::Event;
        let at = match *event {
            Event::Click {
                button: Pointer::Primary,
                ..
            } => 0,
            Event::DragStart {
                button: Pointer::Primary,
                ..
            } => 1,
            Event::LongPress {
                button: Pointer::Primary,
                ..
            } => 2,
            _ => return kui_core::input::Handled::No,
        };
        self.seen[at].fetch_add(1, Ordering::Relaxed);
        kui_core::input::Handled::Yes
    }
}

/// The window's root: mounts its [`GestureCatcher`] `POINTER | GESTURES`.
struct CatcherHost(Option<GestureCatcher>);

impl Body for CatcherHost {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(catcher) = self.0.take() {
            let me = cx.node();
            let spec = MountSpec {
                flags: NodeFlags::POINTER | NodeFlags::GESTURES,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 26))
            };
            cx.mount(Some(me), At::End, spec, catcher)
                .expect("mount the catcher");
        }
    }
}

/// [`BarContentScreen`] (a 220 by 140 port over 560 points, its bar shown)
/// under a [`GestureCatcher`], after its first (FULL) frame.
fn mount_bar_under_a_catcher() -> (Phases, StateId<ScrollState>, Seen) {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 220, 1.0);
    let (themes, scroll, model) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let scroll = lease.insert_state(ScrollState::new);
        let model = lease.insert_state(|cx| BarContentModel {
            content_h: cx.local(560.0),
            scrollbar: cx.local(true),
        });
        (themes, scroll, model)
    };
    let seen: Seen = Arc::new([AtomicU32::new(0), AtomicU32::new(0), AtomicU32::new(0)]);
    let catcher = GestureCatcher {
        view: Some(themes.root(BarContentScreen { scroll, model })),
        seen: Arc::clone(&seen),
    };
    let mut phases = unrooted.root(CatcherHost(Some(catcher)));
    step_frame(&mut phases, &mut FrameDelta::with_capacity(CAP), true);
    (phases, scroll, seen)
}

/// A press held at `at` to its long press's deadline, then let go.
fn long_press(phases: &mut Phases, pending: &mut Pending, delta: &mut FrameDelta, at: Point) {
    send_inputs(phases, pending, delta, &[move_to(at), down(at)]);
    let deadline = phases
        .next_deadline()
        .expect("a long press is armed: the catcher has GESTURES");
    phases.dispatch(pending, deadline);
    step_frame(phases, delta, false);
    send_inputs(phases, pending, delta, &[up(at)]);
}

/// The strip's presses are the grip's (council round 1, Opus 3d): while its
/// bar shows, a click, a drag start or a long press that starts on the
/// strip, on the thumb or on the track beside it, reaches no ancestor that
/// takes gestures. Off the strip, each reaches it.
#[test]
fn a_press_on_the_strip_reaches_no_gesture_taking_ancestor() {
    let (mut phases, scroll_st, seen) = mount_bar_under_a_catcher();
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let grip = nodes_of::<ScrollGripBody>(&phases)[0];
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar);
    let seen_now = || -> [u32; 3] { std::array::from_fn(|i| seen[i].load(Ordering::Relaxed)) };
    // The probe's strip is x = [212, 220); the thumb y = [2, 36), the track
    // below it.
    let content = Point::new(bx + 100.0, by + 50.0);
    let thumb = Point::new(bx + 215.0, by + 12.0);
    let track = Point::new(bx + 215.0, by + 100.0);
    assert_ne!(phases.hit(content), Some(grip));
    assert_eq!(phases.hit(thumb), Some(grip));
    assert_eq!(phases.hit(track), Some(grip));
    let drag = |phases: &mut Phases, pending: &mut Pending, delta: &mut FrameDelta, at: Point| {
        let past = Point::new(at.x, at.y + 20.0);
        send_inputs(
            phases,
            pending,
            delta,
            &[move_to(at), down(at), move_to(past), up(past)],
        );
    };

    // The controls, off the strip: each gesture reaches the catcher.
    long_press(&mut phases, &mut pending, &mut delta, content);
    assert_eq!(
        seen_now(),
        [0, 0, 1],
        "a long press off the strip reaches the catcher"
    );
    send_inputs(&mut phases, &mut pending, &mut delta, &click(content));
    assert_eq!(
        seen_now(),
        [1, 0, 1],
        "a click off the strip reaches the catcher"
    );
    drag(&mut phases, &mut pending, &mut delta, content);
    assert_eq!(
        seen_now(),
        [1, 1, 1],
        "a drag start off the strip reaches the catcher"
    );

    // On the strip, the thumb's and the track's: none does.
    let mut moved = Vec::new();
    for at in [thumb, track] {
        long_press(&mut phases, &mut pending, &mut delta, at);
        assert_eq!(
            seen_now(),
            [1, 1, 1],
            "the strip's long press is the grip's"
        );
        send_inputs(&mut phases, &mut pending, &mut delta, &click(at));
        assert_eq!(seen_now(), [1, 1, 1], "the strip's click is the grip's");
        drag(&mut phases, &mut pending, &mut delta, at);
        assert_eq!(
            seen_now(),
            [1, 1, 1],
            "the strip's drag start is the grip's"
        );
        moved.push(offset_of(&mut phases, scroll_st)[1]);
    }
    // The thumb's drag moved it: 20 of the travel's 102 points. The track's
    // presses paged on from there.
    let [y, paged] = moved[..] else { panic!() };
    assert!(
        (y - 20.0 * 420.0 / 102.0).abs() < 0.01,
        "the thumb dragged: {y}"
    );
    assert!(paged > y, "the track paged: {paged}");
}

#[test]
fn the_thumb_drag_moves_the_offset_by_the_pointers_travel() {
    // A 220 x 140 port (inside a 4 pt chassis) over 560 points: the track
    // is 136 long from y = 2, the thumb 136 * 140 / 560 = 34, its travel
    // 102, and the offset's range 420.
    let (mut phases, _, _, scroll_st, _, mut rows) = mount_bar_content(560.0, true, 0.0, false);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let bar_node = nodes_of::<ScrollBarBody>(&phases)[0];
    let thumb_row = phases
        .nodes()
        .node(bar_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let grip = nodes_of::<ScrollGripBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar_node);
    let at = |y: f32| Point::new(bx + 215.0, by + y);

    // Down 10 points into the thumb: the grip takes the pointer.
    assert_eq!(phases.hit(at(12.0)), Some(grip));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(at(12.0)), down(at(12.0))],
    );
    rows.apply(&delta);
    assert_eq!(offset_of(&mut phases, scroll_st), [0.0, 0.0]);

    // Half the travel down: half the range, and the thumb under the
    // pointer; the frame is a scroll frame (Props only, no record).
    let (v, _) = send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(at(63.0))]);
    rows.apply(&delta);
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        [0.0, 210.0],
        "half the travel is half the range"
    );
    assert_eq!(
        lane_counts(v),
        [0, 0, 0, 0, 2],
        "a drag frame is a scroll frame"
    );
    assert!(delta.segments().is_empty());
    assert_eq!(rows.get(thumb_row).affine[2][1], 51.0);

    // Past either end it clamps; the capture keeps the pointer outside the
    // strip and the window.
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(at(400.0))]);
    assert_eq!(offset_of(&mut phases, scroll_st), [0.0, 420.0]);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(Point::new(bx - 100.0, by - 100.0))],
    );
    assert_eq!(offset_of(&mut phases, scroll_st), [0.0, 0.0]);

    // The up ends the drag: a later move over the strip moves nothing.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[up(Point::new(bx - 100.0, by - 100.0)), move_to(at(80.0))],
    );
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        [0.0, 0.0],
        "the up ends the drag"
    );

    // A secondary press on the thumb does not drag.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(at(12.0)),
            secondary(true, at(12.0)),
            move_to(at(63.0)),
            secondary(false, at(63.0)),
        ],
    );
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        [0.0, 0.0],
        "a secondary press does not drag"
    );

    // A press on the track below the thumb pages once (a page of 140 points
    // keeps an eighth, 17.5, in view), and no drag follows it.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[down(at(100.0)), move_to(at(130.0)), up(at(130.0))],
    );
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        [0.0, 122.5],
        "a press on the track beside the thumb pages"
    );
    ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, 0.0);
    step_frame(&mut phases, &mut delta, false);

    // The OS taking the pointer ends a drag.
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(at(12.0)), down(at(12.0)), move_to(at(22.2))],
    );
    let dragged = offset_of(&mut phases, scroll_st);
    assert!(dragged[1] > 0.0, "{dragged:?}");
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[cancel(), move_to(at(90.0))],
    );
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        dragged,
        "a cancel ends the drag"
    );
}

#[test]
fn the_horizontal_thumb_drags_on_its_own_axis() {
    // 200 x 200 over 600 x 600, both bars: each track is 200 - 2 * 2 - 8
    // (the corner) = 188 long, its thumb 188 / 3 = 62.67, its travel
    // 125.33; the range is 400 on each axis.
    let (mut phases, scroll_st, _) = mount_both_bar(0.0, 0.0);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let grips = nodes_of::<ScrollGripBody>(&phases);
    assert_eq!(grips.len(), 2, "one grip per axis");
    let bar_node = nodes_of::<ScrollBarBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar_node);
    let at = |x: f32| Point::new(bx + x, by + 195.0);
    assert_eq!(phases.hit(at(10.0)), Some(grips[1]));
    let travel = (200.0 - 4.0 - 8.0) * (2.0 / 3.0);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(at(10.0)),
            down(at(10.0)),
            move_to(at(10.0 + 0.25 * travel)),
        ],
    );
    let [x, y] = offset_of(&mut phases, scroll_st);
    assert!((x - 100.0).abs() < 1e-3, "a quarter of the travel: {x}");
    assert_eq!(y, 0.0, "the other axis stays");
    send_inputs(&mut phases, &mut pending, &mut delta, &[up(at(10.0))]);
}

kui_core::state! {
    /// A model that keeps its position in whole rows of 20 points over 100
    /// rows: what the port, the bar, the wheel and the drag show and do is
    /// the model's, not `ScrollState`'s arithmetic.
    struct RowModel {
        row: Local<u32>,
        placed: Local<Placed>,
        /// The `ScrollAt` writers' calls: scroll_by, set_fraction, place.
        calls: kui_core::phase::Untracked<[u32; 3]>,
    }
}

const MODEL_PITCH: f32 = 20.0;
const MODEL_ROWS: u32 = 100;

fn model_range(placed: &Placed) -> f32 {
    (MODEL_ROWS as f32 * MODEL_PITCH - placed.extent.viewport.height).max(0.0)
}

impl RowModel {
    fn last_row(&mut self) -> u32 {
        let range = model_range(self.placed.current());
        (range / MODEL_PITCH).floor() as u32
    }
}

impl ScrollModel for RowModel {
    fn bar_extent<R: ScrollReads>(&self, r: &R) -> ScrollExtent {
        let viewport = r.local(&self.placed).extent.viewport;
        ScrollExtent {
            content: Size::new(viewport.width, MODEL_ROWS as f32 * MODEL_PITCH),
            viewport,
        }
    }

    fn shown<R: ScrollReads>(&self, r: &R, _axes: ScrollAxes) -> Shown {
        let placed = *r.local(&self.placed);
        let range = model_range(&placed);
        let y = (*r.local(&self.row) as f32 * MODEL_PITCH).min(range);
        Shown {
            offset: [0.0, y],
            fraction: [0.0, if range > 0.0 { y / range } else { 0.0 }],
            scale: placed.scale,
            viewport: placed.extent.viewport,
        }
    }

    fn place(&mut self, marks: &mut Marks, placed: Placed) {
        self.placed.set(marks, placed);
    }

    fn scroll_by(&mut self, marks: &mut Marks, _axes: ScrollAxes, d: [f32; 2]) -> [f32; 2] {
        let step = (d[1] / MODEL_PITCH).trunc() as i64;
        let cur = i64::from(*self.row.current());
        let next = (cur + step).clamp(0, i64::from(self.last_row()));
        if next != cur {
            self.row.set(marks, u32::try_from(next).unwrap());
        }
        let moved = (next - cur) as f32 * MODEL_PITCH;
        [0.0, moved]
    }

    fn set_fraction(&mut self, marks: &mut Marks, axis: Axis, f: f64) {
        if axis == Axis::Column && f.is_finite() {
            let row = (f.clamp(0.0, 1.0) * f64::from(self.last_row())).round() as u32;
            self.row.set(marks, row);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowsAt(StateId<RowModel>);

impl ScrollAt for RowsAt {
    type S = RowModel;
    type Model = RowModel;

    fn state(self) -> StateId<RowModel> {
        self.0
    }

    fn get(self, state: &RowModel) -> &RowModel {
        state
    }

    fn get_mut(self, state: &mut RowModel) -> &mut RowModel {
        state
    }

    // The overrides a container that moves state beside its model makes
    // (W6a's table): the frame, the grip and the port must call these, not
    // the model.
    fn scroll_by(
        self,
        root: &mut RowModel,
        marks: &mut Marks,
        axes: ScrollAxes,
        d: [f32; 2],
    ) -> [f32; 2] {
        root.calls.get_mut()[0] += 1;
        root.scroll_by(marks, axes, d)
    }

    fn set_fraction(self, root: &mut RowModel, marks: &mut Marks, axis: Axis, f: f64) {
        root.calls.get_mut()[1] += 1;
        root.set_fraction(marks, axis, f);
    }

    fn place(self, root: &mut RowModel, marks: &mut Marks, placed: Placed) {
        root.calls.get_mut()[2] += 1;
        root.place(marks, placed);
    }

    // Its own steps, not the model's: a page of three rows.
    fn steps<R: ScrollReads>(self, _root: &RowModel, _r: &R, _axis: Axis) -> ScrollSteps {
        ScrollSteps {
            line: MODEL_PITCH,
            page: 3.0 * MODEL_PITCH,
        }
    }
}

fn calls_of(phases: &mut Phases, st: StateId<RowModel>) -> [u32; 3] {
    let lease = phases.lease();
    *lease.state(st).unwrap().calls.get(&lease)
}

#[derive(PartialEq)]
struct RowModelScreen(StateId<RowModel>);

impl Component for RowModelScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let at = RowsAt(self.0);
        ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)))
            .show(|ui| {
                ui.scroll(at).scrollbar(true).show(|ui| {
                    ui.add(kui_widgets::Spacer::fixed(Size::new(
                        220.0,
                        MODEL_ROWS as f32 * MODEL_PITCH,
                    )));
                });
            });
    }
}

fn row_of(phases: &mut Phases, st: StateId<RowModel>) -> u32 {
    let lease = phases.lease();
    *lease.state(st).unwrap().row.get(&lease)
}

#[test]
fn a_scroll_shows_and_moves_through_its_model() {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 180, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| RowModel {
            row: cx.local(3),
            placed: cx.local(Placed::default()),
            calls: kui_core::phase::Untracked::new([0; 3]),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(RowModelScreen(st)));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    let port = nodes_of::<ScrollPortBody<RowsAt>>(&phases)[0];
    let bar = nodes_of::<ScrollBarBody<RowsAt>>(&phases)[0];
    let thumb_row = phases.nodes().node(bar).unwrap().rows().get(0).unwrap();
    let grip = nodes_of::<ScrollGripBody<RowsAt>>(&phases)[0];

    // The port draws row 3 at the top; the thumb sits at 60 of the 1860
    // range on a travel of 136 - 24 (the minimum thumb, as 136 * 140 / 2000
    // is shorter).
    assert_eq!(phases.child_offset(port), [0.0, -60.0]);
    assert_eq!(
        calls_of(&mut phases, st),
        [0, 0, 1],
        "the port's place goes through ScrollAt::place"
    );
    let travel = 136.0 - 24.0;
    let thumb_at = |y: f32| y / 1_860.0 * travel;
    assert!((rows.get(thumb_row).affine[2][1] - thumb_at(60.0)).abs() < 1e-4);

    // The wheel moves through the model's scroll_by: whole rows.
    let [bx, by] = window_origin(&phases, bar);
    let over = Point::new(bx + 100.0, by + 70.0);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(over), wheel(0.0, -25.0, WheelPhase::None)],
    );
    rows.apply(&delta);
    assert_eq!(row_of(&mut phases, st), 4);
    assert_eq!(phases.child_offset(port), [0.0, -80.0]);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[wheel(0.0, -15.0, WheelPhase::None)],
    );
    assert_eq!(row_of(&mut phases, st), 4, "under a row moves nothing");
    assert_eq!(
        calls_of(&mut phases, st)[0],
        2,
        "the wheel goes through ScrollAt::scroll_by"
    );

    // The drag moves through its set_fraction: a quarter of the travel is
    // row round(0.25 * 93) = 23.
    let start = 2.0 + thumb_at(80.0);
    let at = |y: f32| Point::new(bx + 215.0, by + y);
    assert_eq!(phases.hit(at(start + 5.0)), Some(grip));
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(at(start + 5.0)),
            down(at(start + 5.0)),
            move_to(at(2.0 + 0.25 * travel + 5.0)),
            up(at(2.0 + 0.25 * travel + 5.0)),
        ],
    );
    rows.apply(&delta);
    assert_eq!(row_of(&mut phases, st), 23);
    assert_eq!(
        calls_of(&mut phases, st)[1],
        1,
        "the drag goes through ScrollAt::set_fraction"
    );
    assert_eq!(phases.child_offset(port), [0.0, -460.0]);
    assert!((rows.get(thumb_row).affine[2][1] - thumb_at(460.0)).abs() < 1e-4);

    // A press on the track and a key make the address's steps (a page of
    // three rows: RowsAt overrides `steps`; the model's would be six)
    // through its scroll_by too.
    let below = at(130.0);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(below), down(below), up(below)],
    );
    assert_eq!(row_of(&mut phases, st), 26);
    assert_eq!(calls_of(&mut phases, st)[0], 3, "the track's press");
    let page_up = scroll_key(Key::Named(NamedKey::PageUp), Modifiers::NONE);
    let axes = ScrollAxes::Vertical;
    let mut lease = phases.lease();
    let page_up = page_up.expect("it scrolls");
    assert!(scroll_step(&mut lease, RowsAt(st), axes, page_up));
    assert_eq!(row_of(&mut phases, st), 23);
    assert_eq!(calls_of(&mut phases, st)[0], 4, "a key's step");
}

#[test]
fn a_grip_follows_its_bar_as_the_content_grows_and_shrinks() {
    let (mut phases, _, _, _, model_st, _) = mount_bar_content(100.0, true, 0.0, false);
    let mut delta = FrameDelta::with_capacity(CAP);
    let frame = nodes_of::<ScrollFrameBody>(&phases)[0];
    let grip = nodes_of::<ScrollGripBody>(&phases)[0];
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar);
    let strip = Point::new(bx + 215.0, by + 50.0);
    assert_eq!(phases.hit(strip), Some(frame), "nothing to scroll: no grip");
    for (content_h, shows) in [(560.0, true), (100.0, false), (560.0, true)] {
        phases
            .lease()
            .update(model_st, |m, marks| m.content_h.set(marks, content_h));
        step_frame(&mut phases, &mut delta, false);
        let expected = if shows { grip } else { frame };
        assert_eq!(
            phases.hit(strip),
            Some(expected),
            "the grip shows with its bar at content {content_h}"
        );
    }
}

/// Only the scroll metrics differ from the probe's (its chassis keeps the
/// port where it was): thickness 8, inset 3, min thumb 28.
static WIDE_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("scroll wide")
    .with_scroll_metrics(ScrollMetrics {
        thickness: 8.0,
        inset: 3.0,
        min_thumb: 28.0,
    });

/// A grip 7 points thick (thickness 5, inset 2): 10.5 device pixels at 1.5x,
/// rounded to 11.
static ODD_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("scroll odd")
    .with_scroll_metrics(ScrollMetrics {
        thickness: 5.0,
        inset: 2.0,
        min_thumb: 24.0,
    });

/// [`BarContentScreen`] (a 220 by 140 port) over `content_h` points, its
/// bar on, in a 320 by 220 point window at `scale`, with `feel` added (and
/// set first when `set`), after its first (FULL) frame.
fn mount_bar_feel(
    content_h: f32,
    scale: f32,
    feel: &'static Feel,
    set: bool,
) -> (Phases, Themes, FeelId, StateId<ScrollState>) {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport((320.0 * scale) as u32, (220.0 * scale) as u32, scale);
    let (themes, id, scroll, model) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let id = themes.add_feel(&mut lease, feel);
        let scroll = lease.insert_state(ScrollState::new);
        let model = lease.insert_state(|cx| BarContentModel {
            content_h: cx.local(content_h),
            scrollbar: cx.local(true),
        });
        (themes, id, scroll, model)
    };
    let mut phases = unrooted.root(themes.root(BarContentScreen { scroll, model }));
    if set {
        themes.set_feel(&mut phases.lease(), id);
    }
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    (phases, themes, id, scroll)
}

#[test]
fn a_theme_change_moves_the_strip_and_the_thumb_drag() {
    // Under WIDE_FEEL, over 560 points, the track is 140 - 6 = 134 long
    // from y = 3, the thumb 33.5 and its travel 100.5; the strip is
    // x = [220 - 11, 220) (the probe's, [220 - 8, 220)).
    let (mut phases, themes, wide, scroll_st) = mount_bar_feel(560.0, 1.0, &WIDE_FEEL, false);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let frame = nodes_of::<ScrollFrameBody>(&phases)[0];
    let grip = nodes_of::<ScrollGripBody>(&phases)[0];
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar);
    let wide_pt = Point::new(bx + 210.0, by + 60.0);
    assert_eq!(
        phases.hit(wide_pt),
        Some(frame),
        "outside the probe's strip"
    );
    themes.set_feel(&mut phases.lease(), wide);
    step_frame(&mut phases, &mut delta, false);
    assert_eq!(window_origin(&phases, bar), [bx, by]);
    assert_eq!(phases.hit(wide_pt), Some(grip), "inside the wider strip");
    let at = |y: f32| Point::new(bx + 214.0, by + y);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[
            move_to(at(13.0)),
            down(at(13.0)),
            move_to(at(63.25)),
            up(at(63.25)),
        ],
    );
    assert_eq!(
        offset_of(&mut phases, scroll_st),
        [0.0, 210.0],
        "the drag reads the new metrics"
    );
}

#[test]
fn a_hidden_grip_leaves_no_sliver_at_a_fractional_scale() {
    // The 7-point grip lays out 11 pixels (7.33 points) wide at 1.5x: moved
    // away by its unrounded 7 points, a third of a point of it would stay
    // over the content.
    let (mut phases, _, _, _) = mount_bar_feel(100.0, 1.5, &ODD_FEEL, true);
    let frame = nodes_of::<ScrollFrameBody>(&phases)[0];
    let grip = nodes_of::<ScrollGripBody>(&phases)[0];
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let grip_w = phases.rect(grip).expect("grip rect")[2];
    assert!(grip_w > 7.0, "the grip is rounded up to the grid: {grip_w}");
    let [bx, by] = window_origin(&phases, bar);
    let width = phases.rect(bar).expect("bar rect")[2];
    let edge = Point::new(bx + width - 0.1, by + 50.0);
    assert_eq!(
        phases.hit(edge),
        Some(frame),
        "no sliver of the hidden grip at the port's edge"
    );
}

#[test]
fn with_one_bar_of_two_the_other_strip_is_the_contents_and_the_corner_is_the_grips() {
    // Only the width overflows: the right strip is the content's, the
    // bottom one the horizontal grip's.
    let (mut phases, _, _) =
        mount_both_bar_over(Size::new(200.0, 200.0), Size::new(600.0, 100.0), 0.0, 0.0);
    let frame = nodes_of::<ScrollFrameBody>(&phases)[0];
    let grips = nodes_of::<ScrollGripBody>(&phases);
    assert_eq!(grips.len(), 2);
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let [bx, by] = window_origin(&phases, bar);
    assert_eq!(
        phases.hit(Point::new(bx + 196.0, by + 50.0)),
        Some(frame),
        "the right strip is the content's while its bar does not show"
    );
    assert_eq!(
        phases.hit(Point::new(bx + 50.0, by + 196.0)),
        Some(grips[1])
    );

    // Both bars: the corner is the horizontal grip's (the later sibling),
    // beside its thumb, and a press there moves nothing.
    let (mut both, scroll_st, _) = mount_both_bar(0.0, 0.0);
    let grips = nodes_of::<ScrollGripBody>(&both);
    let bar = nodes_of::<ScrollBarBody>(&both)[0];
    let [bx, by] = window_origin(&both, bar);
    let corner = Point::new(bx + 196.0, by + 196.0);
    assert_eq!(both.hit(corner), Some(grips[1]));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    send_inputs(
        &mut both,
        &mut pending,
        &mut delta,
        &[move_to(corner), down(corner), move_to(corner), up(corner)],
    );
    assert_eq!(offset_of(&mut both, scroll_st), [0.0, 0.0]);

    // A port narrower than a grip shows no vertical bar: its grip, as wide
    // as the port, is out of reach.
    let (mut narrow, _, _) =
        mount_both_bar_over(Size::new(5.0, 200.0), Size::new(600.0, 600.0), 0.0, 0.0);
    let frame = nodes_of::<ScrollFrameBody>(&narrow)[0];
    let bar = nodes_of::<ScrollBarBody>(&narrow)[0];
    let [bx, by] = window_origin(&narrow, bar);
    assert_eq!(narrow.hit(Point::new(bx + 2.0, by + 100.0)), Some(frame));
}

#[test]
fn a_fraction_with_nothing_to_scroll_on_its_axis_moves_nothing() {
    // Before its first frame a scroll has placed nothing: a thumb move then
    // (1.8's Home and End keys will make them) keeps its start-up offset.
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    let mut lease = unrooted.lease();
    let st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 50.0));
    lease.update(st, |s, marks| s.set_fraction(marks, Axis::Column, 0.5));
    assert_eq!(
        ScrollState::get_offset(&lease, st),
        [0.0, 50.0],
        "the start-up offset survives"
    );
}

// =============================================================================
// The bar answers the pointer: over it, held, and at rest again
// =============================================================================

/// A bar of [`mount_bar_content`] (560 points in a 220 by 140 port): its
/// strip is x = [212, 220), the thumb y = [2, 36), the track below it.
struct Pointed {
    phases: Phases,
    themes: Themes,
    scroll: StateId<ScrollState>,
    model: StateId<BarContentModel>,
    delta: FrameDelta,
    pending: Pending,
    origin: [f32; 2],
}

/// Only the bar's Paint.
const BAR_ALONE: [u64; 5] = [0, 0, 0, 1, 0];

impl Pointed {
    fn new() -> Self {
        let (phases, themes, _, scroll, model, _) = mount_bar_content(560.0, true, 0.0, false);
        Self::over(phases, themes, scroll, model)
    }

    /// The window that `phases` runs, already drawn once.
    fn over(
        phases: Phases,
        themes: Themes,
        scroll: StateId<ScrollState>,
        model: StateId<BarContentModel>,
    ) -> Self {
        let origin = window_origin(&phases, nodes_of::<ScrollBarBody>(&phases)[0]);
        Self {
            phases,
            themes,
            scroll,
            model,
            delta: FrameDelta::with_capacity(CAP),
            pending: Pending::new(),
            origin,
        }
    }

    /// The window's point at (`x`, `y`) in the bar.
    fn at(&self, x: f32, y: f32) -> Point {
        Point::new(self.origin[0] + x, self.origin[1] + y)
    }

    /// `inputs`, then a frame: its visits.
    fn send(&mut self, inputs: &[Input]) -> [u64; 5] {
        let (visits, _) = send_inputs(&mut self.phases, &mut self.pending, &mut self.delta, inputs);
        lane_counts(visits)
    }

    fn write(&mut self, write: impl FnOnce(&mut BarContentModel, &mut Marks)) {
        let _ = self.phases.lease().update(self.model, write);
        step_frame(&mut self.phases, &mut self.delta, false);
    }

    /// The bar's track and thumb, as it draws them now.
    fn quads(&self) -> [QuadRec; 2] {
        let bar = nodes_of::<ScrollBarBody>(&self.phases)[0];
        let (quads, _) = segment_records(&replay_delta(&self.phases), bar);
        quads[..].try_into().expect("a track and a thumb")
    }

    /// Whether the thumb is drawn in `token`.
    fn thumb_is(&self, token: Token) -> bool {
        self.quads()[1].fill_paint() == Some(self.themes.look().paint(token))
    }

    /// Nothing but the bar at rest, as a window the pointer never touched
    /// draws it.
    fn at_rest(&self) -> bool {
        self.quads() == Self::new().quads()
    }
}

/// The pointer comes onto the thumb: the next frame paints it in the
/// theme's hover colour, and paints nothing else. It leaves: at rest, as a
/// fresh window draws it. Moves along the strip repaint nothing.
#[test]
fn the_bar_lights_under_the_pointer_and_repaints_alone() {
    let mut w = Pointed::new();
    assert!(w.thumb_is(Token::ScrollThumb), "at rest");
    let (thumb, track) = (w.at(215.0, 12.0), w.at(215.0, 100.0));
    assert_eq!(w.send(&[move_to(thumb)]), BAR_ALONE);
    assert!(w.thumb_is(Token::ScrollThumbHover));
    assert_eq!(w.phases.recheck_paint(), []);
    assert_eq!(w.send(&[move_to(track)]), [0; 5], "still over the bar");
    let away = w.at(100.0, 50.0);
    assert_eq!(w.send(&[move_to(away)]), BAR_ALONE);
    assert!(w.at_rest());
    assert_eq!(w.send(&[]), [0; 5], "a still window draws nothing");
}

/// Held, the thumb keeps its pressed look, also with the pointer off the
/// strip, and rests in the frame of the up; let go over the strip, it goes
/// back to the hover look.
#[test]
fn a_held_thumb_looks_held_until_the_up() {
    let mut w = Pointed::new();
    let (thumb, away) = (w.at(215.0, 12.0), w.at(100.0, 60.0));
    let _ = w.send(&[move_to(thumb), down(thumb)]);
    assert!(w.thumb_is(Token::Muted), "held");
    assert_eq!(w.phases.recheck_paint(), []);
    let _ = w.send(&[move_to(away)]);
    assert!(w.thumb_is(Token::Muted), "held off the strip");
    let _ = w.send(&[up(away)]);
    assert!(w.thumb_is(Token::ScrollThumb), "at rest at the up");
    let _ = w.send(&[move_to(thumb), down(thumb), up(thumb)]);
    assert!(w.thumb_is(Token::ScrollThumbHover), "let go over it");

    let _ = w.send(&[down(thumb)]);
    let cancel = Input::Cancel {
        stamp: Stamp::at(Instant::now()),
    };
    let _ = w.send(&[cancel]);
    assert!(w.thumb_is(Token::ScrollThumbHover), "a cancel ends it");
}

/// A press on the track shows too, for as long as it is held; one on the
/// strip past the track, which moves nothing, does not.
#[test]
fn a_press_on_the_track_shows_until_its_up() {
    let mut w = Pointed::new();
    let track = w.at(215.0, 100.0);
    let _ = w.send(&[move_to(track), down(track)]);
    assert!(w.thumb_is(Token::Muted), "the track is pressed");
    let _ = w.send(&[up(track)]);
    assert!(w.thumb_is(Token::ScrollThumbHover));
    let margin = w.at(215.0, 1.0);
    let _ = w.send(&[down(margin)]);
    assert!(!w.thumb_is(Token::Muted), "the margin is no track");
    let _ = w.send(&[up(margin)]);
}

/// A scroll under a still pointer moves the thumb and repaints nothing:
/// the whole strip is the bar's, wherever its thumb is.
#[test]
fn a_scroll_under_the_pointer_repaints_nothing() {
    let mut w = Pointed::new();
    let thumb = w.at(215.0, 12.0);
    let _ = w.send(&[move_to(thumb)]);
    let [.., paint, _] = w.send(&[wheel(0.0, -200.0, WheelPhase::None)]);
    assert!(offset_of(&mut w.phases, w.scroll)[1] > 0.0, "it scrolled");
    assert_eq!(paint, 0);
    assert!(w.thumb_is(Token::ScrollThumbHover), "the thumb went on");
}

/// Under the pointer the bar grows toward the port's edge, inside its
/// strip, and the strip that takes the pointer stays what it was.
#[test]
fn a_wider_bar_stays_inside_the_strip_that_takes_the_pointer() {
    let mut w = Pointed::new();
    let strip = |w: &mut Pointed| {
        let grip = nodes_of::<ScrollGripBody>(&w.phases)[0];
        let points = [211.5, 212.0, 219.5].map(|x| w.at(x, 50.0));
        points.map(|at| w.phases.hit(at) == Some(grip))
    };
    let edges = |w: &Pointed| w.quads().map(|quad| [quad.rect[0], quad.rect[2]]);
    assert_eq!(strip(&mut w), [false, true, true]);
    assert_eq!(edges(&w), [[212.0, 218.0]; 2]);
    let thumb = w.at(215.0, 12.0);
    let _ = w.send(&[move_to(thumb)]);
    assert_eq!(edges(&w), [[212.0, 219.0]; 2], "a point toward the edge");
    assert_eq!(strip(&mut w), [false, true, true], "over it");
    let _ = w.send(&[down(thumb)]);
    assert_eq!(strip(&mut w), [false, true, true], "and held");
}

/// A bar that goes while the pointer is over it, or holds it, is at rest
/// when it comes back, whether it unmounts or only hides; if the pointer
/// is over it then, it lights as any other.
#[test]
fn a_bar_that_comes_back_is_at_rest() {
    let toggled = |m: &mut BarContentModel, marks: &mut Marks, on: bool| {
        m.scrollbar.set(marks, on);
    };
    let hidden = |m: &mut BarContentModel, marks: &mut Marks, on: bool| {
        m.content_h.set(marks, if on { 560.0 } else { 100.0 });
    };
    type Turn<'a> = &'a dyn Fn(&mut BarContentModel, &mut Marks, bool);
    let turns: [(&str, Turn<'_>); 2] = [("unmounted", &toggled), ("hidden", &hidden)];
    for (name, turn) in turns {
        for held in [false, true] {
            let mut w = Pointed::new();
            let (thumb, away) = (w.at(215.0, 12.0), w.at(100.0, 60.0));
            let _ = w.send(&[move_to(thumb)]);
            if held {
                let _ = w.send(&[down(thumb)]);
            }
            w.write(|m, marks| turn(m, marks, false));
            let _ = w.send(&[move_to(away), up(away)]);
            w.write(|m, marks| turn(m, marks, true));
            assert!(w.at_rest(), "{name}, held {held}: the pointer is away");
            let _ = w.send(&[move_to(thumb)]);
            assert!(
                w.thumb_is(Token::ScrollThumbHover),
                "{name}, held {held}: control, it still answers"
            );
        }
    }
}

kui_core::state! {
    struct AxesModel {
        axes: Local<ScrollAxes>,
    }
}

#[derive(PartialEq)]
struct AxesScreen {
    scroll: StateId<ScrollState>,
    model: StateId<AxesModel>,
}

impl Component for AxesScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let axes = *ui.read(&ui.state(self.model).axes);
        ui.sized(SizedBox::fixed(Size::new(200.0, 200.0)))
            .show(|ui| {
                ui.scroll(self.scroll)
                    .axes(axes)
                    .scrollbar(true)
                    .show(|ui| {
                        ui.add(kui_widgets::Spacer::fixed(Size::new(600.0, 600.0)));
                    });
            });
    }
}

/// Dropping an axis unmounts its grip under the pointer while the bar lives
/// on: the grip's last `Leave` still tells the bar, so the axis is at rest
/// when it comes back.
#[test]
fn an_axis_dropped_under_the_pointer_comes_back_at_rest() {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(240, 240, 1.0);
    let mut lease = unrooted.lease();
    let themes = THEME.install(&mut lease);
    let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 0.0));
    let model = lease.insert_state(|cx| AxesModel {
        axes: cx.local(ScrollAxes::Both),
    });
    let mut phases = unrooted.root(themes.root(AxesScreen { scroll, model }));
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    let bar = nodes_of::<ScrollBarBody>(&phases)[0];
    let thumbs = |phases: &Phases| -> Vec<bool> {
        let hover = Some(themes.look().paint(Token::ScrollThumbHover));
        let (quads, _) = segment_records(&replay_delta(phases), bar);
        // The tracks first, then the thumbs.
        let thumbs = quads.iter().skip(quads.len() / 2);
        thumbs.map(|quad| quad.fill_paint() == hover).collect()
    };
    let [x, y] = window_origin(&phases, bar);
    let over = Point::new(x + 195.0, y + 50.0);
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(over)]);
    assert_eq!(thumbs(&phases), [true, false], "the vertical bar alone");
    // The bottom strip lights the horizontal bar, which grows downward.
    let edges = |phases: &Phases| {
        let (quads, _) = segment_records(&replay_delta(phases), bar);
        let [_, track, _, thumb] = quads[..] else {
            panic!("two tracks and two thumbs: {quads:?}");
        };
        [track, thumb].map(|quad| [quad.rect[1], quad.rect[3]])
    };
    let rest = edges(&phases);
    let below = Point::new(x + 50.0, y + 195.0);
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(below)]);
    assert_eq!(thumbs(&phases), [false, true], "the horizontal bar alone");
    let lit = rest.map(|[top, bottom]| [top, bottom + 1.0]);
    assert_eq!(edges(&phases), lit, "a point toward the edge");
    send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(over)]);
    assert_eq!((thumbs(&phases), edges(&phases)), (vec![true, false], rest));
    let mut set = |phases: &mut Phases, axes: ScrollAxes| {
        let _ = phases.lease().update(model, |m, marks| {
            m.axes.set(marks, axes);
        });
        step_frame(phases, &mut delta, false);
    };
    set(&mut phases, ScrollAxes::Horizontal);
    assert_eq!(nodes_of::<ScrollBarBody>(&phases), [bar], "the same bar");
    let mut away = FrameDelta::with_capacity(CAP);
    let off = Point::new(x + 60.0, y + 60.0);
    send_inputs(&mut phases, &mut pending, &mut away, &[move_to(off)]);
    set(&mut phases, ScrollAxes::Both);
    assert_eq!(thumbs(&phases), [false, false], "at rest");
}

/// Primary and secondary both held, and the primary comes up off the strip:
/// the bar rests while the other keeps the pointer, and lights as soon as
/// the pointer is back over it, though no hover says so.
#[test]
fn a_second_button_never_leaves_the_bar_dark_or_lit() {
    let mut w = Pointed::new();
    let (thumb, away) = (w.at(215.0, 12.0), w.at(100.0, 60.0));
    let _ = w.send(&[move_to(thumb), down(thumb), secondary(true, thumb)]);
    let _ = w.send(&[move_to(away), up(away)]);
    assert!(w.thumb_is(Token::ScrollThumb), "let go off the strip");
    let _ = w.send(&[move_to(w.at(215.0, 100.0))]);
    assert!(w.thumb_is(Token::ScrollThumbHover), "back over it");
    let _ = w.send(&[secondary(false, w.at(215.0, 100.0))]);
    assert!(w.thumb_is(Token::ScrollThumbHover), "and after the last up");

    let mut w = Pointed::new();
    let _ = w.send(&[move_to(thumb), down(thumb), secondary(true, thumb)]);
    let _ = w.send(&[up(thumb)]);
    assert!(w.thumb_is(Token::ScrollThumbHover), "let go on it");
    let _ = w.send(&[move_to(away)]);
    assert!(w.thumb_is(Token::ScrollThumb), "gone from it");
    let _ = w.send(&[secondary(false, away)]);
    assert!(w.at_rest());
}

/// A bar grows no further than its margin, whatever its feel asks for, so it
/// stays inside the strip that takes the pointer.
#[test]
fn a_bar_grows_no_further_than_its_margin() {
    let (phases, themes, _, scroll, model, _) = mount_bar_content(560.0, true, 0.0, true);
    let mut w = Pointed::over(phases, themes, scroll, model);
    let edges = |w: &Pointed| w.quads().map(|quad| [quad.rect[0], quad.rect[2]]);
    let rest = edges(&w);
    let [left, right] = rest[0];
    assert_eq!(right - left, 8.0);
    let middle = w.at(0.5 * (left + right), 12.0);
    let _ = w.send(&[move_to(middle)]);
    let wide = rest.map(|[left, right]| [left, right + 3.0]);
    assert_eq!(edges(&w), wide, "by its margin, 3 points");
}

kui_core::state! {
    struct Pane {
        shown: Local<bool>,
    }
}

/// A pane that can hide, as a page that sleeps does, beside a node that
/// takes presses and never captures one.
struct Hiding {
    view: Option<Root<BarContentScreen>>,
    pane: StateId<Pane>,
}

/// Where the node beside the pane begins.
const BESIDE: f32 = 240.0;

impl Body for Hiding {
    fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        if let Some(view) = self.view.take() {
            let me = cx.node();
            let spec = MountSpec::new(NodeKind::of(CatalogId::TEST, 27));
            cx.mount(Some(me), At::End, spec, view).expect("the view");
            let spec = MountSpec {
                flags: NodeFlags::POINTER,
                ..MountSpec::new(NodeKind::of(CatalogId::TEST, 28))
            };
            cx.mount(Some(me), At::End, spec, Beside).expect("beside");
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let all = cx.constraints();
        let view = cx.first_child().expect("the view");
        let beside = cx.next_sibling(view).expect("beside");
        if *rd.local(&rd.state(self.pane).shown) {
            let _ = cx.measure(view, all);
        }
        let _ = cx.measure(beside, Constraints::tight(Size::new(60.0, 60.0)));
        all.max
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let view = cx.first_child().expect("the view");
        let beside = cx.next_sibling(view).expect("beside");
        if *rd.local(&rd.state(self.pane).shown) {
            cx.place(view, 0.0, 0.0);
        }
        cx.place(beside, BESIDE, 0.0);
    }
}

/// Takes nothing: it is only what a press meets first.
struct Beside;

impl Body for Beside {}

/// The other button went down on something else first, so the press is that
/// node's: when the pane hides in mid-drag, the core ends the grip's capture
/// and sends no Cancel. Shown again, the bar is not held, and a move along
/// the strip scrolls nothing.
#[test]
fn a_bar_hidden_while_held_lets_go() {
    let (cfg, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 220, 1.0);
    let mut lease = unrooted.lease();
    let themes = THEME.install(&mut lease);
    let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 0.0));
    let model = lease.insert_state(|cx| BarContentModel {
        content_h: cx.local(560.0),
        scrollbar: cx.local(true),
    });
    let pane = lease.insert_state(|cx| Pane {
        shown: cx.local(true),
    });
    let view = themes.root(BarContentScreen { scroll, model });
    let mut phases = unrooted.root(Hiding {
        view: Some(view),
        pane,
    });
    step_frame(&mut phases, &mut FrameDelta::with_capacity(CAP), true);
    let mut w = Pointed::over(phases, themes, scroll, model);
    let show = |w: &mut Pointed, on: bool| {
        let _ = w.phases.lease().update(pane, |pane, marks| {
            pane.shown.set(marks, on);
        });
        let _ = w.send(&[]);
    };
    let (thumb, beside) = (w.at(215.0, 12.0), Point::new(BESIDE + 30.0, 30.0));
    let _ = w.send(&[move_to(beside), secondary(true, beside)]);
    let _ = w.send(&[move_to(thumb), down(thumb)]);
    assert!(w.thumb_is(Token::Muted), "control: held");
    show(&mut w, false);
    show(&mut w, true);
    assert!(!w.thumb_is(Token::Muted), "nothing is held any more");
    let _ = w.send(&[up(beside), secondary(false, beside)]);
    let _ = w.send(&[move_to(thumb), move_to(w.at(215.0, 90.0))]);
    assert_eq!(offset_of(&mut w.phases, w.scroll), [0.0, 0.0]);
    let _ = w.send(&[move_to(beside)]);
    assert!(w.thumb_is(Token::ScrollThumb), "and at rest away from it");
}
