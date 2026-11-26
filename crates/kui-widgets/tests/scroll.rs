//! Behavioral, hit-test clipping, descendant translation, rehover, wheel
//! clamping, trackpad momentum latching, zero-literal-colour record gate,
//! F-398 scale invariance, resize clamping, and incremental==fresh oracle
//! tests for `W2a` (`Scroll`, `ScrollState`, `ScrollAxes`, `Ui::scroll`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Modifiers, Pending, Point, Stamp, WheelPhase,
};
use kui_core::layout::{Constraints, EdgeInsets, Flex, Size, SizedBox};
use kui_core::node::{MountSpec, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, Frame, MEASURE, MeasureCx, PAINT, PLACE, PROPS,
    PaintCx, Phases, PlaceCx, PropsCx, Rd, StateId, TextConfig, lane,
};
use kui_core::slots::At;
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, DeltaFlags, FrameDelta, GlyphRec, LineRec, Paint, Paint32, PaletteEntry,
    QuadRec, RowIndex, RowKind, RowLocal, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_types::Color;
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, ButtonBody, Component, Elevation, Feel, FeelId, Finish, Label, Palette, PaletteId,
    Part, Root, Scheme, SchemeId, Scroll, ScrollAxes, ScrollBody, ScrollExtent, ScrollState, Theme,
    Themes, Toggle, ToggleBody, Token, Ui, Widget,
};

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

const SLATE: Scheme = Scheme::DARK_TITANIUM
    .derive("scroll slate")
    .with(Token::Bay, Srgb::hex(0x13_17_1e));

const TEAL: Palette = Palette::PERSIMMON
    .derive("scroll teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_BAY: Recipe = Recipe {
    radius: kui_core::paint::CornerRadii::all(10.0),
    ..*Feel::RUBBER.recipe(Part::Bay, Finish::Neutral)
};
static ALT_FEEL: Feel = Feel::RUBBER.derive("scroll alt").part(Part::Bay, &ALT_BAY);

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

fn install_theme<C: Component>(phases: &mut Phases) -> Themes {
    let mut lease = phases.lease();
    let themes = THEME.install(&mut lease);
    assert!(Root::<C>::set_look(&mut lease, themes.look()));
    themes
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
    scroll: Option<StateId<ScrollState>>,
    clicks: Option<StateId<ListClickState>>,
    style: StyleId,
}

impl Component for HitListScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll_st = self.scroll.expect("scroll state");
        let click_st = self.clicks.expect("click state");
        ui.padding(
            EdgeInsets {
                top: VP_ORIGIN[1],
                left: VP_ORIGIN[0],
                right: 0.0,
                bottom: 0.0,
            },
            |ui| {
                ui.sized(SizedBox::fixed(Size::new(VP_SIZE[0], VP_SIZE[1])), |ui| {
                    ui.scroll(Scroll::new(scroll_st).chassis(Elevation::Bay), |ui| {
                        ui.column(Flex::column(), |ui| {
                            for row in 0..HIT_ROWS {
                                ui.keyed(u64::from(row), |ui| {
                                    ui.sized(SizedBox::fixed(Size::new(VP_SIZE[0], ROW_H)), |ui| {
                                        ui.row(Flex::row().gap(8.0), |ui| {
                                            ui.sized(
                                                SizedBox::fixed(Size::new(120.0, ROW_H)),
                                                |ui| {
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
                                                },
                                            );
                                            ui.sized(
                                                SizedBox::fixed(Size::new(120.0, ROW_H)),
                                                |ui| {
                                                    ui.add(Toggle::labeled(
                                                        false,
                                                        "Pin",
                                                        self.style,
                                                        Action::new(click_st, row, on_row_toggle),
                                                    ));
                                                },
                                            );
                                        });
                                    });
                                });
                            }
                        });
                    });
                });
            },
        );
    }
}

#[test]
fn scroll_hit_testing_clips_to_viewport_and_translates_children_plus_rehover() {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(HitListScreen {
            scroll: None,
            clicks: None,
            style,
        }),
    );
    phases.set_viewport(400, 320, 1.0);
    install_theme::<HitListScreen>(&mut phases);
    let (scroll_st, click_st) = {
        let mut lease = phases.lease();
        let scroll_st = lease.insert_state(ScrollState::new);
        let click_st = lease.insert_state(|cx| ListClickState {
            last_clicked: cx.local(None),
            total_clicks: cx.local(0),
            toggled_row: cx.local(None),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<HitListScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll_st);
        comp.clicks = Some(click_st);
        (scroll_st, click_st)
    };

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let scroll_node = nodes_of::<ScrollBody>(&phases)[0];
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
    outer: Option<StateId<ScrollState>>,
    inner_v: Option<StateId<ScrollState>>,
    inner_h: Option<StateId<ScrollState>>,
}

impl Component for NestedScrollScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let outer = self.outer.expect("outer");
        let inner_v = self.inner_v.expect("inner_v");
        let inner_h = self.inner_h.expect("inner_h");
        ui.sized(SizedBox::fixed(Size::new(300.0, 200.0)), |ui| {
            ui.scroll(Scroll::new(outer).vertical(), |ui| {
                ui.column(Flex::column().gap(10.0), |ui| {
                    ui.sized(SizedBox::fixed(Size::new(260.0, 100.0)), |ui| {
                        ui.scroll(Scroll::new(inner_v).vertical(), |ui| {
                            ui.add(kui_widgets::Spacer::fixed(Size::new(260.0, 220.0)));
                        });
                    });
                    ui.sized(SizedBox::fixed(Size::new(260.0, 80.0)), |ui| {
                        ui.scroll(Scroll::new(inner_h).horizontal(), |ui| {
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(NestedScrollScreen {
            outer: None,
            inner_v: None,
            inner_h: None,
        }),
    );
    phases.set_viewport(320, 240, 1.0);
    install_theme::<NestedScrollScreen>(&mut phases);
    let (outer_st, vert_inner, horiz_inner) = {
        let mut lease = phases.lease();
        let outer = lease.insert_state(ScrollState::new);
        let inner_v = lease.insert_state(ScrollState::new);
        let inner_h = lease.insert_state(ScrollState::new);
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<NestedScrollScreen>>(root)
            .unwrap()
            .component;
        comp.outer = Some(outer);
        comp.inner_v = Some(inner_v);
        comp.inner_h = Some(inner_h);
        (outer, inner_v, inner_h)
    };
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
}

// =============================================================================
// 3. Zero literal colours across chassis elevations + planted control
// =============================================================================

#[derive(PartialEq)]
struct ChromeScrollScreen {
    states: Option<[StateId<ScrollState>; 5]>,
    style: StyleId,
}

impl Component for ChromeScrollScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let states = self.states.expect("attached");
        ui.column(Flex::column().gap(6.0), |ui| {
            for (i, &elev) in Elevation::ALL.iter().enumerate() {
                ui.keyed(i as u64, |ui| {
                    ui.sized(SizedBox::fixed(Size::new(160.0, 80.0)), |ui| {
                        ui.scroll(Scroll::new(states[i]).both().chassis(elev), |ui| {
                            ui.add(kui_widgets::Spacer::fixed(Size::new(320.0, 240.0)));
                        });
                    });
                });
            }
            ui.sized(SizedBox::fixed(Size::new(160.0, 60.0)), |ui| {
                ui.scroll(Scroll::new(states[4]).chassis(Elevation::Bay), |ui| {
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
        MountSpec::new(NodeKind::new(9)).segment(SegmentSpec {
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
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(PlantedLiteralScroll);
    }
}

#[test]
fn scroll_chassis_has_zero_literal_colours_plus_planted_control() {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(ChromeScrollScreen {
            states: None,
            style,
        }),
    );
    phases.set_viewport(240, 460, 1.0);
    install_theme::<ChromeScrollScreen>(&mut phases);
    {
        let mut lease = phases.lease();
        let states = [
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 20.0, 40.0)),
            lease.insert_state(|cx| ScrollState::at(cx, 0.0, 0.0)),
        ];
        let root = lease.root();
        lease
            .body_mut::<Root<ChromeScrollScreen>>(root)
            .unwrap()
            .component
            .states = Some(states);
    }

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    let scrolls = nodes_of::<ScrollBody>(&phases);
    assert_eq!(scrolls.len(), 5);

    // Every record across all 5 scroll widgets (all 4 elevations + label) must
    // have 0 literal colours.
    let full = replay_delta(&phases);
    let (quads, glyphs) = assert_no_literal_records(&full);
    assert!(
        quads >= 5 && glyphs >= 5,
        "checked {quads} quads, {glyphs} glyphs"
    );

    // Positive control: planted literal record fails the exact same gate.
    let (cfg2, _) = text_config();
    let mut bad = Phases::new(cfg2, || {}, Root::new(PlantedScrollScreen));
    bad.set_viewport(120, 80, 1.0);
    install_theme::<PlantedScrollScreen>(&mut bad);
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
    scroll: Option<StateId<ScrollState>>,
    resize: Option<StateId<ResizeState>>,
    style: StyleId,
}

impl Component for ScaleScrollScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let resize = self.resize.expect("resize");
        let m = rd.state(resize);
        let vp_h = *rd.local(&m.viewport_h);
        let content_h = *rd.local(&m.content_h);
        ui.sized(SizedBox::fixed(Size::new(220.0, vp_h)), |ui| {
            ui.scroll(Scroll::new(scroll).chassis(Elevation::Bay), |ui| {
                ui.sized(SizedBox::fixed(Size::new(220.0, content_h)), |ui| {
                    ui.column(Flex::column().gap(4.0), |ui| {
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(ScaleScrollScreen {
            scroll: None,
            resize: None,
            style,
        }),
    );
    phases.set_viewport(600, 500, 2.0);
    install_theme::<ScaleScrollScreen>(&mut phases);
    let (scroll_st, resize_st) = {
        let mut lease = phases.lease();
        let scroll_st = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 120.5));
        let resize_st = lease.insert_state(|cx| ResizeState {
            viewport_h: cx.local(150.0),
            content_h: cx.local(500.0),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<ScaleScrollScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll_st);
        comp.resize = Some(resize_st);
        (scroll_st, resize_st)
    };

    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);
    let scroll_node = nodes_of::<ScrollBody>(&phases)[0];
    let mut paint_nodes = vec![scroll_node];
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
    assert_eq!(snap_2x_a.scroll_row.row_kind(), Some(RowKind::Scroll));
    assert_eq!(snap_2x_a.scroll_row.params, [0.0, 0.0, 220.0, 150.0]);
    assert_eq!(snap_2x_a.child_offset, [0.0, -120.5]);

    // Scale 2x -> 1x at the same logical size: Place runs, logical extent is
    // unchanged, so Props does NOT needlessly re-run; Paint + slots reset!
    phases.set_viewport(300, 250, 1.0);
    let (v_1x, _) = step_frame(&mut phases, &mut delta, false);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(
        v_1x.lane(PROPS),
        0,
        "unchanged logical extent runs 0 Props on scale switch"
    );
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
    assert_eq!(resized_row.params, [0.0, 0.0, 220.0, 180.0]);

    // Content shrink below current offset (content_h 500 -> 200, viewport_h 180 => max_y 20)
    // automatically triggers Props via ScrollState::extent (0 Paint) and clamps offset to -20!
    phases
        .lease()
        .update(resize_st, |m, marks| m.content_h.set(marks, 200.0));
    let (v_shrink, _) = step_frame(phases, delta, false);
    assert_eq!(v_shrink.lane(PROPS), 1, "content shrink triggers Props");
    assert_eq!(v_shrink.lane(PAINT), 0, "content shrink runs 0 Paint");
    let shrunk_row = delta.rows().iter().find(|w| w.id == row_id).unwrap().row;
    assert_eq!(shrunk_row.affine[2], [0.0, -20.0]);
    assert_eq!(phases.child_offset(scroll_node), [0.0, -20.0]);
    assert_eq!(
        ScrollState::get_offset(&phases.lease(), scroll_st),
        [0.0, 120.5],
        "stored raw offset is preserved until wheel/set_offset"
    );
    assert_eq!(
        ScrollState::shown_offset(&phases.lease(), scroll_st, ScrollAxes::Vertical),
        [0.0, 20.0],
        "shown_offset returns the clamped drawn offset"
    );
    assert_eq!(
        ScrollState::extent(&phases.lease(), scroll_st),
        ScrollExtent {
            content: Size::new(220.0, 200.0),
            viewport: Size::new(220.0, 180.0),
        }
    );
    assert_eq!(phases.recheck_paint(), []);
}

// =============================================================================
// 5. Incremental == fresh oracle across scroll, chassis, theme & content edits
// =============================================================================

kui_core::state! {
    struct OracleScrollModel {
        chassis: Local<Option<Elevation>>,
        content_h: Local<f32>,
        show_tall: Local<bool>,
    }
}

#[derive(PartialEq)]
struct OracleScrollScreen {
    scroll: Option<StateId<ScrollState>>,
    model: Option<StateId<OracleScrollModel>>,
    style: StyleId,
}

impl Component for OracleScrollScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let m = rd.state(self.model.expect("model"));
        let chassis = *rd.local(&m.chassis);
        let content_h = *rd.local(&m.content_h);
        let show_tall = *rd.local(&m.show_tall);
        let mut sc = Scroll::new(scroll);
        if let Some(elev) = chassis {
            sc = sc.chassis(elev);
        }
        ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)), |ui| {
            ui.scroll(sc, |ui| {
                ui.keyed(0, |ui| {
                    ui.sized(SizedBox::fixed(Size::new(220.0, content_h)), |ui| {
                        ui.column(Flex::column().gap(6.0), |ui| {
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
}

fn capture_incremental_world(phases: &Phases, rows: &RowMirror) -> FullWorldSnap {
    let full = replay_delta(phases);
    let mut tracker = SlotTracker::default();
    tracker.apply(&full);
    let scroll_node = nodes_of::<ScrollBody>(phases)[0];
    let scroll_row_id = phases
        .nodes()
        .node(scroll_node)
        .unwrap()
        .rows()
        .get(0)
        .unwrap();
    let scroll_row = rows.get(scroll_row_id);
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
    content_h: f32,
    show_tall: bool,
    scheme: u8,
    palette: u8,
    feel: u8,
}

fn build_fresh_world(p: WorldParams) -> FullWorldSnap {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(OracleScrollScreen {
            scroll: None,
            model: None,
            style,
        }),
    );
    phases.set_viewport(320, 220, 2.0);
    let (themes, slate, teal, alt) = {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<OracleScrollScreen>::set_look(
            &mut lease,
            themes.look()
        ));
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, p.offset_y));
        let model = lease.insert_state(|cx| OracleScrollModel {
            chassis: cx.local(p.chassis),
            content_h: cx.local(p.content_h),
            show_tall: cx.local(p.show_tall),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<OracleScrollScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll);
        comp.model = Some(model);
        (themes, slate, teal, alt)
    };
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

const ORACLE_STEPS: [WorldParams; 7] = [
    WorldParams {
        offset_y: 42.3,
        chassis: Some(Elevation::Bay),
        content_h: 400.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // Mount tall direct sibling + scroll deep into it.
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Bay),
        content_h: 400.0,
        show_tall: true,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY unmount the tall direct child (no offset/chassis/theme change): must reclamp!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Bay),
        content_h: 400.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    // ONLY shrink content_h (no offset/chassis/theme change): must reclamp!
    WorldParams {
        offset_y: 900.0,
        chassis: Some(Elevation::Bay),
        content_h: 180.0,
        show_tall: false,
        scheme: 0,
        palette: 0,
        feel: 0,
    },
    WorldParams {
        offset_y: 120.0,
        chassis: Some(Elevation::Raised),
        content_h: 400.0,
        show_tall: false,
        scheme: 1,
        palette: 0,
        feel: 0,
    },
    WorldParams {
        offset_y: 180.75,
        chassis: Some(Elevation::Bay),
        content_h: 400.0,
        show_tall: false,
        scheme: 1,
        palette: 1,
        feel: 1,
    },
    WorldParams {
        offset_y: 0.0,
        chassis: Some(Elevation::Float),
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(OracleScrollScreen {
            scroll: None,
            model: None,
            style,
        }),
    );
    phases.set_viewport(320, 220, 2.0);
    let (themes, slate, teal, alt, scroll_st, model_st) = {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<OracleScrollScreen>::set_look(
            &mut lease,
            themes.look()
        ));
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scroll = lease.insert_state(ScrollState::new);
        let model = lease.insert_state(|cx| OracleScrollModel {
            chassis: cx.local(Some(Elevation::Bay)),
            content_h: cx.local(400.0),
            show_tall: cx.local(false),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<OracleScrollScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll);
        comp.model = Some(model);
        (themes, slate, teal, alt, scroll, model)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);

    for (i, p) in ORACLE_STEPS.into_iter().enumerate() {
        ScrollState::set_offset(&mut phases.lease(), scroll_st, 0.0, p.offset_y);
        phases.lease().update(model_st, |m, marks| {
            m.chassis.set(marks, p.chassis);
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
    scroll: Option<StateId<ScrollState>>,
    model: Option<StateId<ZeroVpModel>>,
    style: StyleId,
}

impl Component for ZeroVpScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let m = rd.state(self.model.expect("model"));
        let w = *rd.local(&m.vp_w);
        let h = *rd.local(&m.vp_h);
        ui.sized(SizedBox::fixed(Size::new(w, h)), |ui| {
            ui.scroll(Scroll::new(scroll), |ui| {
                ui.sized(SizedBox::fixed(Size::new(220.0, 400.0)), |ui| {
                    ui.column(Flex::column().gap(4.0), |ui| {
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(ZeroVpScreen {
            scroll: None,
            model: None,
            style,
        }),
    );
    phases.set_viewport(300, 200, 1.0);
    install_theme::<ZeroVpScreen>(&mut phases);
    let (scroll_st, model_st) = {
        let mut lease = phases.lease();
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 100.0));
        let model = lease.insert_state(|cx| ZeroVpModel {
            vp_w: cx.local(220.0),
            vp_h: cx.local(0.0),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<ZeroVpScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll);
        comp.model = Some(model);
        (scroll, model)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut rows = RowMirror::default();

    // (220, 0): collapsed height must set scroll row opacity == 0.0.
    step_frame(&mut phases, &mut delta, true);
    rows.apply(&delta);
    let scroll_node = nodes_of::<ScrollBody>(&phases)[0];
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
    scroll: Option<StateId<ScrollState>>,
    model: Option<StateId<TwoChildModel>>,
}

impl Component for TwoChildScrollScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let scroll = self.scroll.expect("scroll");
        let m = rd.state(self.model.expect("model"));
        let show_tall = *rd.local(&m.show_tall);
        let show_short = *rd.local(&m.show_short);
        let tall_h = *rd.local(&m.tall_h);
        let short_h = *rd.local(&m.short_h);
        ui.sized(SizedBox::fixed(Size::new(220.0, 140.0)), |ui| {
            ui.scroll(Scroll::new(scroll), |ui| {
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(TwoChildScrollScreen {
            scroll: None,
            model: None,
        }),
    );
    phases.set_viewport(300, 200, 1.0);
    install_theme::<TwoChildScrollScreen>(&mut phases);
    let (scroll, model) = {
        let mut lease = phases.lease();
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, offset_y));
        let model = lease.insert_state(|cx| TwoChildModel {
            show_tall: cx.local(show_tall),
            show_short: cx.local(show_short),
            tall_h: cx.local(tall_h),
            short_h: cx.local(short_h),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<TwoChildScrollScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll);
        comp.model = Some(model);
        (scroll, model)
    };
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
    let scroll_node = nodes_of::<ScrollBody>(&phases)[0];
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
    let ctrl_node = nodes_of::<ScrollBody>(&ctrl)[0];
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
    let scroll_node = nodes_of::<ScrollBody>(&phases)[0];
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
    let mut phases = Phases::new(
        cfg,
        || {},
        Root::new(TwoChildScrollScreen {
            scroll: None,
            model: None,
        }),
    );
    phases.set_viewport(300, 200, 1.0);
    install_theme::<TwoChildScrollScreen>(&mut phases);
    let (scroll_st, model_st) = {
        let mut lease = phases.lease();
        let scroll = lease.insert_state(|cx| ScrollState::at(cx, 0.0, 400.0));
        let model = lease.insert_state(|cx| TwoChildModel {
            show_tall: cx.local(true),
            show_short: cx.local(true),
            tall_h: cx.local(1_000.0),
            short_h: cx.local(100.0),
        });
        let root = lease.root();
        let comp = &mut lease
            .body_mut::<Root<TwoChildScrollScreen>>(root)
            .unwrap()
            .component;
        comp.scroll = Some(scroll);
        comp.model = Some(model);
        (scroll, model)
    };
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
                    MountSpec::new(NodeKind::new(11)),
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
                        MountSpec::new(NodeKind::new(11)),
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
                ..MountSpec::new(NodeKind::new(10))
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
