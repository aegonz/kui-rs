//! Integration tests for `MT-20`: [`Segmented`] (`Variant::Strip`),
//! windowing around selection, [`Part::Strip`] / [`Part::StripSegment`] /
//! [`Part::StripKey`] (`‹` / `›`), zero wheel capture, and `MT-D6 §5`
//! minimal-Paint & incremental-equals-fresh invariants.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText, WheelPhase,
};
use kui_core::layout::{Flex, Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, TextConfig,
    lane,
};
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint, Paint32, QuadRec, QuadVariant,
    Record, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_widgets::feel::{Fill, Layer, Recipe, StateLook};
use kui_widgets::{
    Button, ButtonBody, CUSTOM_INDEX, Component, Feel, Finish, Hint, Part, Root, Scroll,
    ScrollState, Seg, Segmented, SegmentedState, StripPageKeyBody, Theme, Themes, Token, Ui,
    Variant,
};

static STRIP_CONTAINER_RECIPE: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::Strip, Finish::Neutral);
    let mut states = base.states;
    states[kui_widgets::State::Idle as usize] = StateLook {
        border: Token::Hairline,
        ink: Token::Text,
        layers: &[Layer::Face(Fill::Flat(Token::Bg))],
    };
    Recipe { states, ..base }
};

static STRIP_SEG_NEUTRAL: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::StripSegment, Finish::Neutral);
    let mut states = base.states;
    states[kui_widgets::State::Hover as usize] = StateLook {
        border: Token::Clear,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Flat(Token::RaiseHoverHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[kui_widgets::State::Pressed as usize] = StateLook {
        border: Token::Clear,
        ink: Token::TextStrong,
        layers: &[
            Layer::Face(Fill::Flat(Token::PressHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[kui_widgets::State::Selected as usize] = StateLook {
        border: Token::Clear,
        ink: Token::AccentInk,
        layers: &[
            Layer::Face(Fill::Flat(Token::AccentHi)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[kui_widgets::State::Blocked as usize] = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: &[
            Layer::Face(Fill::Flat(Token::PressLo)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    states[kui_widgets::State::Disabled as usize] = StateLook {
        border: Token::Clear,
        ink: Token::MutedDim,
        layers: &[
            Layer::Face(Fill::Flat(Token::Bay)),
            Layer::Seam {
                token: Token::KeySeam,
            },
        ],
    };
    Recipe { states, ..base }
};

static STRIP_KEY_RECIPE: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::StripKey, Finish::Neutral);
    let mut states = base.states;
    states[kui_widgets::State::Hover as usize] = StateLook {
        border: Token::RaiseRimHover,
        ink: Token::TextStrong,
        layers: &[Layer::Face(Fill::Flat(Token::RaiseHoverHi))],
    };
    states[kui_widgets::State::Pressed as usize] = StateLook {
        border: Token::PressRim,
        ink: Token::TextStrong,
        layers: &[Layer::Face(Fill::Flat(Token::PressHi))],
    };
    states[kui_widgets::State::Disabled as usize] = StateLook {
        border: Token::BezelRim,
        ink: Token::MutedDim,
        layers: &[Layer::Face(Fill::Flat(Token::PressLo))],
    };
    Recipe { states, ..base }
};

static STRIP_TEST_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("segmented-strip-test")
    .part(Part::Strip, &STRIP_CONTAINER_RECIPE)
    .with(Part::StripSegment, Finish::Neutral, &STRIP_SEG_NEUTRAL)
    .part(Part::StripKey, &STRIP_KEY_RECIPE);

const _: () = assert!(STRIP_TEST_FEEL.fits(), "strip test feel must fit part caps");

const THEME: Theme = Theme::new(
    kui_widgets::probe::SCHEME,
    kui_widgets::probe::PALETTE,
    &STRIP_TEST_FEEL,
);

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

fn text_config() -> (Config, StyleId, StyleId) {
    let mut declared = DeclaredStyles::new();
    let seg_style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let hint_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, seg_style, hint_style)
}

fn install_theme<C: Component>(phases: &mut Phases) -> Themes {
    let mut lease = phases.lease();
    let themes = THEME.install(&mut lease);
    assert!(Root::<C>::set_look(&mut lease, themes.look()));
    themes
}

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> (Visits, usize) {
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame(full, delta);
    phases.rehover(Instant::now());
    (phases.visits().since(before), frame.deferred)
}

fn send(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    inputs: &[Input],
) -> (Visits, usize) {
    for &inp in inputs {
        pending.push(inp);
    }
    phases.dispatch(pending, Instant::now());
    step_frame(phases, delta, false)
}

fn lanes(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
}

fn key_tap(named: NamedKey) -> [Input; 2] {
    let now = Instant::now();
    let mk = |pressed| Input::Key {
        key: Key::Named(named),
        scancode: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(now),
    };
    [mk(true), mk(false)]
}

fn click(at: Point) -> [Input; 2] {
    let now = Instant::now();
    [
        Input::Down {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        },
        Input::Up {
            button: Pointer::Primary,
            at,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(now),
        },
    ]
}

fn move_to(at: Point) -> Input {
    Input::Move {
        at,
        stamp: Stamp::at(Instant::now()),
    }
}

fn wheel_at(at: Point, dy: f32) -> [Input; 2] {
    let now = Instant::now();
    [
        Input::Move {
            at,
            stamp: Stamp::at(now),
        },
        Input::Wheel {
            delta: Point::new(0.0, dy),
            phase: WheelPhase::None,
            stamp: Stamp::at(now),
        },
    ]
}

fn click_node(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    node: NodeId,
) -> (Visits, usize) {
    let pt = center_of(phases, node);
    send(phases, pending, delta, &click(pt))
}

fn wheel_node(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    node: NodeId,
    dy: f32,
) -> (Visits, usize) {
    let pt = center_of(phases, node);
    send(phases, pending, delta, &wheel_at(pt, dy))
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, width, height] = phases.rect(node).expect("laid out");
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [origin_x, origin_y, origin_x + width, origin_y + height]
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let [x0, y0, x1, y1] = bounds_of(phases, node);
    Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1))
}

fn children_of(phases: &Phases, parent: NodeId) -> Vec<NodeId> {
    phases
        .nodes()
        .children(parent)
        .map(|it| it.iter().collect())
        .unwrap_or_default()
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

fn quads_for_node(delta: &FrameDelta, node: NodeId) -> Vec<QuadRec> {
    let mut out = Vec::new();
    for seg in delta.segments() {
        if seg.id.index() == node.index() {
            for run in delta.runs_of(seg) {
                if let Some(qs) = delta.run_records::<QuadRec>(run) {
                    out.extend_from_slice(qs);
                }
            }
        }
    }
    out
}

fn has_segment_ring(replay: &FrameDelta, node: NodeId) -> bool {
    quads_for_node(replay, node)
        .iter()
        .any(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR))
}

fn painted_nodes(delta: &FrameDelta) -> BTreeSet<u32> {
    delta.segments().iter().map(|s| s.id.index()).collect()
}

#[derive(Debug, PartialEq)]
struct SemanticGlyph {
    origin: [f32; 2],
    key: Option<GlyphKey>,
    color: Paint32,
    row: u32,
    flags: u32,
}

#[derive(Debug, PartialEq)]
struct SceneSnapshot {
    quads: Vec<QuadRec>,
    glyphs: Vec<SemanticGlyph>,
}

fn snapshot_scene(phases: &Phases) -> SceneSnapshot {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.replay(&mut delta);
    let mut slot_map: BTreeMap<u32, (u8, GlyphKeyBits)> = BTreeMap::new();
    for assign in delta.slot_assignments() {
        slot_map.insert(assign.slot.index(), (assign.slot.generation(), assign.key));
    }
    let resolve = |slot: SlotRef| -> Option<GlyphKey> {
        let &(gen_id, bits) = slot_map.get(&slot.index())?;
        (gen_id == slot.generation() && gen_id != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    };
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                for q in qs {
                    assert_eq!(
                        q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                        0,
                        "literal colour in QuadRec: {q:?}"
                    );
                }
                quads.extend_from_slice(qs);
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    assert_eq!(
                        g.flags() & flags::LIT0,
                        0,
                        "literal colour in GlyphRec: {g:?}"
                    );
                    glyphs.push(SemanticGlyph {
                        origin: g.origin,
                        key: resolve(g.slot),
                        color: g.color(),
                        row: g.row(),
                        flags: g.flags(),
                    });
                }
            }
        }
    }
    SceneSnapshot { quads, glyphs }
}

// ---------------------------------------------------------------------------
// Shared Strip Fixture Model
// ---------------------------------------------------------------------------

const EXPIRIES: [&str; 8] = [
    "JAN 17", "JAN 24", "JAN 31", "FEB 07", "FEB 14", "FEB 21", "FEB 28", "MAR 07",
];

kui_core::state! {
    struct StripModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        count: Local<u8>,
        start_idx: Local<usize>,
        max_w: Local<f32>,
        log: Local<Vec<u8>>,
        btn_clicks: Local<u32>,
    }
}

fn on_strip_select(cx: &mut ActionCx<'_>, st: StateId<StripModel>, (): (), index: u8) {
    cx.update(st, |m, marks| {
        m.log.edit(marks, |v| v.push(index));
        m.sel.set(marks, index);
    });
}

fn on_strip_btn(cx: &mut ActionCx<'_>, st: StateId<StripModel>, (): (), (): ()) {
    cx.update(st, |m, marks| m.btn_clicks.edit(marks, |n| *n += 1));
}

#[derive(PartialEq)]
struct StripScreen {
    st: StateId<StripModel>,
    style: StyleId,
    total_slice: usize,
    with_button: bool,
    momentary: bool,
    with_custom: bool,
}

impl Component for StripScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let max_w = *rd.local(&rd.state(self.st).max_w);
        let start_idx = *rd.local(&rd.state(self.st).start_idx);
        let end = (start_idx + self.total_slice).min(EXPIRIES.len());
        let segs: Vec<Seg> = EXPIRIES[start_idx..end]
            .iter()
            .map(|&s| Seg::new(s))
            .collect();
        ui.column(Flex::column().gap(8.0), |ui| {
            if self.with_button {
                ui.add(Button::labeled(
                    "Other",
                    self.style,
                    Action::new(self.st, (), on_strip_btn),
                ));
            }
            ui.sized(
                SizedBox::new(Size::ZERO, Size::new(max_w, f32::INFINITY)),
                |ui| {
                    if self.momentary {
                        ui.add(
                            Segmented::momentary_of(
                                StripModel::seg_state(self.st),
                                &segs,
                                self.style,
                            )
                            .variant(Variant::Strip)
                            .count_of(StripModel::count(self.st))
                            .on_change(Action::new(
                                self.st,
                                (),
                                on_strip_select,
                            )),
                        );
                    } else if self.with_custom {
                        ui.add(
                            Segmented::of(
                                StripModel::seg_state(self.st),
                                StripModel::sel(self.st),
                                &segs,
                                self.style,
                            )
                            .variant(Variant::Strip)
                            .count_of(StripModel::count(self.st))
                            .custom(Seg::new("CUSTOM"))
                            .on_change(Action::new(
                                self.st,
                                (),
                                on_strip_select,
                            )),
                        );
                    } else {
                        ui.add(
                            Segmented::of(
                                StripModel::seg_state(self.st),
                                StripModel::sel(self.st),
                                &segs,
                                self.style,
                            )
                            .variant(Variant::Strip)
                            .count_of(StripModel::count(self.st))
                            .on_change(Action::new(
                                self.st,
                                (),
                                on_strip_select,
                            )),
                        );
                    }
                },
            );
        });
    }
}

fn mount_strip(
    screen_fn: impl FnOnce(StateId<StripModel>, StyleId) -> StripScreen,
    sel: u8,
    count: u8,
    start_idx: usize,
    max_w: f32,
) -> (Phases, StateId<StripModel>, FrameDelta) {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(960, 200, 1.0);
    let st = unrooted.lease().insert_state(|cx| StripModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(sel),
        count: cx.local(count),
        start_idx: cx.local(start_idx),
        max_w: cx.local(max_w),
        log: cx.local(Vec::new()),
        btn_clicks: cx.local(0),
    });
    let mut phases = unrooted.root(Root::new(screen_fn(st, style)));
    let _themes = install_theme::<StripScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    assert_eq!(phases.recheck_paint(), []);
    (phases, st, delta)
}

fn cursor_over(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    node: NodeId,
) -> Option<CursorIcon> {
    let pt = center_of(phases, node);
    let _ = send(phases, pending, delta, &[move_to(pt)]);
    phases.take_cursor()
}

fn strip_node_from_screen(phases: &Phases, with_button: bool) -> NodeId {
    let col = children_of(phases, phases.root())[0];
    let sized = children_of(phases, col)[usize::from(with_button)];
    children_of(phases, sized)[0]
}

fn read_sel(phases: &mut Phases, st: StateId<StripModel>) -> u8 {
    let mut v = 0;
    let _ = phases.lease().update(st, |m, _| v = *m.sel.current());
    v
}

fn read_log(phases: &mut Phases, st: StateId<StripModel>) -> Vec<u8> {
    let mut v = Vec::new();
    let _ = phases
        .lease()
        .update(st, |m, _| v = m.log.current().clone());
    v
}

fn visible_preset_indices(phases: &Phases, seg_nodes: &[NodeId]) -> Vec<usize> {
    seg_nodes
        .iter()
        .enumerate()
        .filter_map(|(i, &id)| (phases.rect(id).unwrap()[2] > 0.0).then_some(i))
        .collect()
}

// ---------------------------------------------------------------------------
// Test 1: Fitting Strip hides ‹ › keys and flips selection with 0 B/M/P
// ---------------------------------------------------------------------------

#[test]
fn strip_hides_page_keys_when_all_fit_and_flips_with_zero_bmp() {
    let (mut phases, st, mut delta) = mount_strip(
        |st, style| StripScreen {
            st,
            style,
            total_slice: 4,
            with_button: false,
            momentary: false,
            with_custom: false,
        },
        0,
        4,
        0,
        600.0,
    );
    let strip = strip_node_from_screen(&phases, false);
    let kids = children_of(&phases, strip);
    // [focus_anchor, seg0, seg1, seg2, seg3, prev_key, next_key]
    assert_eq!(kids.len(), 7);
    let segs = &kids[1..5];
    let (prev_key, next_key) = (kids[5], kids[6]);

    // All 4 fit -> page keys have zero size and zero records!
    assert_eq!(visible_preset_indices(&phases, segs), vec![0, 1, 2, 3]);
    assert_eq!(phases.rect(prev_key).unwrap()[2], 0.0);
    assert_eq!(phases.rect(next_key).unwrap()[2], 0.0);
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(quads_for_node(&replay, prev_key).is_empty());
    assert!(quads_for_node(&replay, next_key).is_empty());

    // Selection flip on fitting strip: 0 Build, 0 Measure, 0 Place!
    let _ = phases.lease().update(st, |m, marks| {
        m.sel.set(marks, 2);
    });
    let (visits, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(
        lanes(visits)[..3],
        [0, 0, 0],
        "fitting strip selection flip must run 0 Build / 0 Measure / 0 Place"
    );
    assert!(visits.lane(PAINT) > 0);
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 2: Overflowing Strip windowing keeps selection visible across
// keyboard, pointer, and reactive cell updates
// ---------------------------------------------------------------------------

#[test]
fn strip_windowing_keeps_selection_visible_across_keyboard_pointer_and_cells() {
    let (mut phases, st, mut delta) = mount_strip(
        |st, style| StripScreen {
            st,
            style,
            total_slice: 8,
            with_button: false,
            momentary: false,
            with_custom: false,
        },
        0,
        8,
        0,
        300.0,
    );
    let mut pending = Pending::new();
    let kids = children_of(&phases, strip_node_from_screen(&phases, false));
    assert_eq!(kids.len(), 11);
    let (focus_anchor, segs, prev_key, next_key) = (kids[0], &kids[1..9], kids[9], kids[10]);

    assert!(phases.rect(prev_key).unwrap()[2] > 0.0);
    assert!(phases.rect(next_key).unwrap()[2] > 0.0);
    let init_vis = visible_preset_indices(&phases, segs);
    assert!(init_vis.len() >= 2 && init_vis.len() < 8);
    assert_eq!(init_vis[0], 0);
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, prev_key),
        Some(CursorIcon::NotAllowed)
    );
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, next_key),
        Some(CursorIcon::Pointer)
    );

    // Tab onto strip -> End jumps to index 7, shifting window so 7 is visible with flush ring!
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(focus_anchor));
    let (_, deferred) = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::End),
    );
    assert_eq!(deferred, 0);
    assert_eq!(read_sel(&mut phases, st), 7);
    assert!(visible_preset_indices(&phases, segs).contains(&7));
    let mut replay_end = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_end);
    assert!(has_segment_ring(&replay_end, segs[7]));
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, prev_key),
        Some(CursorIcon::Pointer)
    );
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, next_key),
        Some(CursorIcon::NotAllowed)
    );

    // Home returns to index 0; ArrowRight steps through all 8 keeping selection + ring visible!
    let (_, deferred) = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Home),
    );
    assert_eq!(deferred, 0);
    assert!(visible_preset_indices(&phases, segs).contains(&0));
    for expected in 1..8u8 {
        let (_, deferred) = send(
            &mut phases,
            &mut pending,
            &mut delta,
            &key_tap(NamedKey::ArrowRight),
        );
        assert_eq!(deferred, 0);
        assert_eq!(read_sel(&mut phases, st), expected);
        let vis = visible_preset_indices(&phases, segs);
        assert!(vis.contains(&usize::from(expected)));
        let mut r = FrameDelta::with_capacity(CAP);
        phases.replay(&mut r);
        assert!(has_segment_ring(&r, segs[usize::from(expected)]));
    }

    // Reactive cell update outside current window (7 -> 1): shifts window in the same frame!
    let _ = phases.lease().update(st, |m, marks| m.sel.set(marks, 1));
    let (v_jump, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_jump.lane(BUILD), 0);
    let after_jump = visible_preset_indices(&phases, segs);
    assert!(after_jump.contains(&1));

    // Reactive cell update INSIDE current window (1 -> 2): 0 Build, 0 Place, window unchanged!
    let _ = phases.lease().update(st, |m, marks| m.sel.set(marks, 2));
    let (v_in, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_in.lane(BUILD), 0);
    assert_eq!(v_in.lane(PLACE), 0);
    assert_eq!(visible_preset_indices(&phases, segs), after_jump);
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 3: ‹ / › Page Keys page smoothly, disable at ends, never steal focus
// ---------------------------------------------------------------------------

#[test]
fn strip_page_keys_page_window_disable_at_ends_and_never_steal_focus() {
    let (mut phases, st, mut delta) = mount_strip(
        |st, style| StripScreen {
            st,
            style,
            total_slice: 8,
            with_button: true,
            momentary: false,
            with_custom: false,
        },
        0,
        8,
        0,
        300.0,
    );
    let mut pending = Pending::new();
    let other_btn = nodes_of::<ButtonBody<Action<StripModel, (), ()>, ()>>(&phases)[0];
    let kids = children_of(&phases, strip_node_from_screen(&phases, true));
    let (segs, prev_key, next_key) = (&kids[1..9], kids[9], kids[10]);

    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(other_btn));

    let vis0 = visible_preset_indices(&phases, segs);
    let win_len = vis0.len();
    let _ = click_node(&mut phases, &mut pending, &mut delta, prev_key);
    assert_eq!(visible_preset_indices(&phases, segs), vis0);
    assert_eq!(phases.focused(), Some(other_btn));

    let mut prev_start = vis0[0];
    for _ in 0..10 {
        let _ = click_node(&mut phases, &mut pending, &mut delta, next_key);
        assert_eq!(phases.focused(), Some(other_btn));
        let cur = visible_preset_indices(&phases, segs);
        assert_eq!(cur.len(), win_len);
        assert!(cur[0] > prev_start);
        prev_start = cur[0];
        if *cur.last().unwrap() == 7 {
            break;
        }
    }

    let end_vis = visible_preset_indices(&phases, segs);
    assert_eq!(*end_vis.last().unwrap(), 7);
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, next_key),
        Some(CursorIcon::NotAllowed)
    );
    let _ = click_node(&mut phases, &mut pending, &mut delta, next_key);
    assert_eq!(visible_preset_indices(&phases, segs), end_vis);

    // Click visible seg 6 inside paged window: selects 6 without jumping window or stealing focus.
    let _ = click_node(&mut phases, &mut pending, &mut delta, segs[6]);
    assert_eq!(read_sel(&mut phases, st), 6);
    assert_eq!(visible_preset_indices(&phases, segs), end_vis);
    assert_eq!(phases.focused(), Some(other_btn));

    // Page back to start via ‹ (even while sel == 6), then reactive sel -> 7 snaps window back!
    for _ in 0..10 {
        let _ = click_node(&mut phases, &mut pending, &mut delta, prev_key);
        assert_eq!(phases.focused(), Some(other_btn));
        if visible_preset_indices(&phases, segs)[0] == 0 {
            break;
        }
    }
    assert_eq!(visible_preset_indices(&phases, segs), vis0);
    let _ = phases.lease().update(st, |m, marks| m.sel.set(marks, 7));
    let (_, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert!(visible_preset_indices(&phases, segs).contains(&7));
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 4: Zero wheel capture over strip segments AND ‹ / › page keys
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ScrollStripModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
    }
}

#[derive(PartialEq)]
struct ScrollStripScreen {
    scroll: StateId<ScrollState>,
    st: StateId<ScrollStripModel>,
    style: StyleId,
}

impl Component for ScrollStripScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let segs: Vec<Seg> = EXPIRIES.iter().map(|&s| Seg::new(s)).collect();
        ui.sized(
            SizedBox::new(Size::new(320.0, 160.0), Size::new(320.0, 160.0)),
            |ui| {
                ui.scroll(Scroll::new(self.scroll).vertical(), |ui| {
                    ui.column(Flex::column().gap(12.0), |ui| {
                        ui.sized(
                            SizedBox::new(Size::ZERO, Size::new(300.0, f32::INFINITY)),
                            |ui| {
                                ui.add(
                                    Segmented::of(
                                        ScrollStripModel::seg_state(self.st),
                                        ScrollStripModel::sel(self.st),
                                        &segs,
                                        self.style,
                                    )
                                    .variant(Variant::Strip),
                                );
                            },
                        );
                        // Tall filler below the strip so the outer Scroll has vertical scroll range.
                        ui.sized(
                            SizedBox::new(Size::new(300.0, 600.0), Size::new(300.0, 600.0)),
                            |_| {},
                        );
                    });
                });
            },
        );
    }
}

#[test]
fn strip_never_captures_wheel_over_segments_or_page_keys() {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(360, 200, 1.0);
    let scroll = unrooted.lease().insert_state(ScrollState::new);
    let st = unrooted.lease().insert_state(|cx| ScrollStripModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
    });
    let mut phases = unrooted.root(Root::new(ScrollStripScreen { scroll, st, style }));
    let _themes = install_theme::<ScrollStripScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    let mut pending = Pending::new();

    let key_nodes = nodes_of::<
        StripPageKeyBody<
            kui_core::phase::Lens<ScrollStripModel, SegmentedState>,
            kui_core::phase::Lens<ScrollStripModel, Local<u8>>,
        >,
    >(&phases);
    assert_eq!(key_nodes.len(), 2);
    let (prev_key, next_key) = (key_nodes[0], key_nodes[1]);
    let strip = phases.nodes().node(prev_key).unwrap().parent().unwrap();
    let segs = &children_of(&phases, strip)[1..9];
    let vis_before = visible_preset_indices(&phases, segs);
    assert!(vis_before.len() < 8, "strip must be overflowing");

    let offset_y = |phases: &mut Phases| ScrollState::get_offset(&phases.lease(), scroll)[1];
    assert_eq!(offset_y(&mut phases), 0.0);

    // Wheel directly over a visible StripSegment -> outer Scroll scrolls, strip window untouched!
    let _ = wheel_node(&mut phases, &mut pending, &mut delta, segs[0], -40.0);
    let after_seg_wheel = offset_y(&mut phases);
    assert!(
        after_seg_wheel > 0.0,
        "wheel over StripSegment must bubble to outer Scroll (got y={after_seg_wheel})"
    );
    assert_eq!(visible_preset_indices(&phases, segs), vis_before);

    // Wheel directly over › StripKey -> outer Scroll scrolls further, strip window untouched!
    let _ = wheel_node(&mut phases, &mut pending, &mut delta, next_key, -40.0);
    let after_key_wheel = offset_y(&mut phases);
    assert!(
        after_key_wheel > after_seg_wheel,
        "wheel over StripKey must bubble to outer Scroll (got y={after_key_wheel} <= {after_seg_wheel})"
    );
    assert_eq!(visible_preset_indices(&phases, segs), vis_before);
}

// ---------------------------------------------------------------------------
// Test 5a: Fitting Strip append & remove-last minimal Paint + incremental == fresh
// ---------------------------------------------------------------------------

#[test]
fn strip_append_and_remove_last_minimal_paint_and_incremental_eq_fresh() {
    let mk_fit = |st, style| StripScreen {
        st,
        style,
        total_slice: 8,
        with_button: false,
        momentary: false,
        with_custom: false,
    };
    let (mut phases, st, mut delta) = mount_strip(mk_fit, 0, 4, 0, 800.0);
    let kids = children_of(&phases, strip_node_from_screen(&phases, false));
    let segs = &kids[1..9];

    // Append 4 -> 5: seg0..=2 stay First/Middle/Middle -> 0 Paint visits! Only seg3 & seg4 paint!
    let _ = phases.lease().update(st, |m, marks| m.count.set(marks, 5));
    let (v_add, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_add.lane(BUILD), 0);
    let painted_add = painted_nodes(&delta);
    assert!(
        !painted_add.contains(&segs[0].index()),
        "seg0 must not repaint on append"
    );
    assert!(
        !painted_add.contains(&segs[1].index()),
        "seg1 must not repaint on append"
    );
    assert!(
        !painted_add.contains(&segs[2].index()),
        "seg2 must not repaint on append"
    );
    assert!(
        painted_add.contains(&segs[3].index()),
        "old Last seg3 must repaint"
    );
    assert!(
        painted_add.contains(&segs[4].index()),
        "appended seg4 must paint"
    );

    let (fresh5, _, _) = mount_strip(mk_fit, 0, 5, 0, 800.0);
    assert_eq!(snapshot_scene(&phases), snapshot_scene(&fresh5));

    // Remove-last 5 -> 4: seg0..=2 untouched; only seg3 & seg4 paint!
    let _ = phases.lease().update(st, |m, marks| m.count.set(marks, 4));
    let (v_rem, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_rem.lane(BUILD), 0);
    let painted_rem = painted_nodes(&delta);
    assert!(!painted_rem.contains(&segs[0].index()));
    assert!(!painted_rem.contains(&segs[1].index()));
    assert!(!painted_rem.contains(&segs[2].index()));
    assert!(
        painted_rem.contains(&segs[3].index()),
        "new Last seg3 must repaint"
    );

    let (fresh4, _, _) = mount_strip(mk_fit, 0, 4, 0, 800.0);
    assert_eq!(snapshot_scene(&phases), snapshot_scene(&fresh4));
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 5b: Overflowing append, shrink to all-fit, and remove-first == fresh
// ---------------------------------------------------------------------------

#[test]
fn strip_overflow_append_shrink_and_remove_first_match_fresh() {
    let mk_ov = |st, style| StripScreen {
        st,
        style,
        total_slice: 8,
        with_button: false,
        momentary: false,
        with_custom: false,
    };
    let (mut ov, ov_st, mut ov_delta) = mount_strip(mk_ov, 0, 6, 0, 300.0);
    let ov_kids = children_of(&ov, strip_node_from_screen(&ov, false));
    let (ov_segs, ov_prev, ov_next) = (&ov_kids[1..9], ov_kids[9], ov_kids[10]);

    // Append 6 -> 7 while overflowing: 0 visible segments repaint!
    let _ = ov.lease().update(ov_st, |m, marks| m.count.set(marks, 7));
    let (v_ov_add, deferred) = step_frame(&mut ov, &mut ov_delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_ov_add.lane(BUILD), 0);
    let ov_painted = painted_nodes(&ov_delta);
    for &s in &ov_segs[0..4] {
        assert!(!ov_painted.contains(&s.index()));
    }
    let (fresh_ov7, _, _) = mount_strip(mk_ov, 0, 7, 0, 300.0);
    assert_eq!(snapshot_scene(&ov), snapshot_scene(&fresh_ov7));

    // Shrink 7 -> 3 transitioning overflowing -> all-fit: page keys hide and match fresh!
    let _ = ov.lease().update(ov_st, |m, marks| m.count.set(marks, 3));
    let (_, deferred) = step_frame(&mut ov, &mut ov_delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(ov.rect(ov_prev).unwrap()[2], 0.0);
    assert_eq!(ov.rect(ov_next).unwrap()[2], 0.0);
    let (fresh_ov3, _, _) = mount_strip(mk_ov, 0, 3, 0, 300.0);
    assert_eq!(snapshot_scene(&ov), snapshot_scene(&fresh_ov3));

    // Remove-first (start_idx 0 -> 1, count 6 -> 5): incremental equals fresh!
    let mk_rf = |st, style| StripScreen {
        st,
        style,
        total_slice: 6,
        with_button: false,
        momentary: false,
        with_custom: false,
    };
    let (mut rf, rf_st, mut rf_delta) = mount_strip(mk_rf, 0, 6, 0, 300.0);
    let _ = rf.lease().update(rf_st, |m, marks| {
        m.start_idx.set(marks, 1);
        m.count.set(marks, 5);
    });
    let (_, deferred) = step_frame(&mut rf, &mut rf_delta, false);
    assert_eq!(deferred, 0);
    let (fresh_rf, _, _) = mount_strip(mk_rf, 0, 5, 1, 300.0);
    assert_eq!(snapshot_scene(&rf), snapshot_scene(&fresh_rf));
    assert_eq!(rf.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 6: Narrow-tier progression (Full -> NoHints -> Short -> Overflow) + Custom
// ---------------------------------------------------------------------------

kui_core::state! {
    struct NarrowStripModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        max_w: Local<f32>,
    }
}

#[derive(PartialEq)]
struct NarrowStripScreen {
    st: StateId<NarrowStripModel>,
    seg_style: StyleId,
    hint_style: StyleId,
}

impl Component for NarrowStripScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let max_w = *rd.local(&rd.state(self.st).max_w);
        let segs = [
            Seg::new("JAN 17").short("J17").finish(Finish::Positive),
            Seg::new("JAN 24").short("J24").finish(Finish::Neutral),
            Seg::new("JAN 31").short("J31").finish(Finish::Warning),
            Seg::new("FEB 07").short("F07").finish(Finish::Negative),
        ];
        let hints = [
            Hint::text("1", self.hint_style),
            Hint::text("2", self.hint_style),
            Hint::text("3", self.hint_style),
            Hint::text("4", self.hint_style),
        ];
        ui.sized(
            SizedBox::new(Size::ZERO, Size::new(max_w, f32::INFINITY)),
            |ui| {
                ui.add(
                    Segmented::of(
                        NarrowStripModel::seg_state(self.st),
                        NarrowStripModel::sel(self.st),
                        &segs,
                        self.seg_style,
                    )
                    .variant(Variant::Strip)
                    .hints(&hints),
                );
            },
        );
    }
}

fn mount_narrow_strip(max_w: f32) -> (Phases, StateId<NarrowStripModel>, FrameDelta) {
    let (cfg, seg_style, hint_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| NarrowStripModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        max_w: cx.local(max_w),
    });
    let mut phases = unrooted.root(Root::new(NarrowStripScreen {
        st,
        seg_style,
        hint_style,
    }));
    let _themes = install_theme::<NarrowStripScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    (phases, st, delta)
}

#[test]
fn strip_narrow_tier_progresses_cleanly_to_overflow_and_matches_fresh() {
    let (mut phases, st, mut delta) = mount_narrow_strip(600.0);
    let wide_snap = snapshot_scene(&phases);
    let strip = children_of(&phases, children_of(&phases, phases.root())[0])[0];
    let kids = children_of(&phases, strip);
    // [focus, seg0..4, hint0..4, prev_key, next_key]
    assert_eq!(kids.len(), 11);
    let (hint0, prev_key, next_key) = (kids[5], kids[9], kids[10]);
    assert!(
        phases.rect(hint0).unwrap()[2] > 0.0,
        "wide tier shows hints"
    );
    assert_eq!(phases.rect(prev_key).unwrap()[2], 0.0);

    // Narrow to short-fit (190 pt) -> hints hidden, short labels fit without overflow.
    let _ = phases
        .lease()
        .update(st, |m, marks| m.max_w.set(marks, 190.0));
    let (v_short, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_short.overflows(), 0);
    assert_eq!(phases.rect(hint0).unwrap()[2], 0.0);
    let (fresh_short, _, _) = mount_narrow_strip(190.0);
    assert_eq!(snapshot_scene(&phases), snapshot_scene(&fresh_short));

    // Narrow further to overflow (120 pt) -> page keys appear and match fresh!
    let _ = phases
        .lease()
        .update(st, |m, marks| m.max_w.set(marks, 120.0));
    let (v_ov, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_ov.overflows(), 0);
    assert!(phases.rect(prev_key).unwrap()[2] > 0.0);
    assert!(phases.rect(next_key).unwrap()[2] > 0.0);
    let (fresh_ov, _, _) = mount_narrow_strip(120.0);
    assert_eq!(snapshot_scene(&phases), snapshot_scene(&fresh_ov));

    // Widen back to 600 -> identical to initial wide snapshot!
    let _ = phases
        .lease()
        .update(st, |m, marks| m.max_w.set(marks, 600.0));
    let (_, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(snapshot_scene(&phases), wide_snap);
}

// ---------------------------------------------------------------------------
// Test 7: Overflowing strip with .custom(...) + momentary keyboard arrows
// ---------------------------------------------------------------------------

#[test]
fn strip_custom_and_momentary_keep_active_segment_in_window() {
    // Part A: Custom segment stays visible while CUSTOM_INDEX is selected, and paging left
    // keeps › enabled so user can page back right to custom!
    let (mut phases, _st, mut delta) = mount_strip(
        |st, style| StripScreen {
            st,
            style,
            total_slice: 6,
            with_button: false,
            momentary: false,
            with_custom: true,
        },
        CUSTOM_INDEX,
        6,
        0,
        300.0,
    );
    let mut pending = Pending::new();
    let strip = strip_node_from_screen(&phases, false);
    let kids = children_of(&phases, strip);
    // [focus, seg0..6, custom, prev_key, next_key]
    assert_eq!(kids.len(), 10);
    let (custom_node, prev_key, next_key) = (kids[7], kids[8], kids[9]);
    assert!(
        phases.rect(custom_node).unwrap()[2] > 0.0,
        "custom segment must start visible when CUSTOM_INDEX is selected"
    );

    // Click ‹ to page left -> custom scrolls off right edge, › becomes enabled!
    let _ = click_node(&mut phases, &mut pending, &mut delta, prev_key);
    assert_eq!(phases.rect(custom_node).unwrap()[2], 0.0);
    assert_eq!(
        cursor_over(&mut phases, &mut pending, &mut delta, next_key),
        Some(CursorIcon::Pointer)
    );
    // Click › -> brings custom back into view!
    let _ = click_node(&mut phases, &mut pending, &mut delta, next_key);
    assert!(phases.rect(custom_node).unwrap()[2] > 0.0);

    // Part B: Momentary overflowing strip keeps focused segment visible on ArrowRight!
    let (mut mom, mom_st, mut mom_delta) = mount_strip(
        |st, style| StripScreen {
            st,
            style,
            total_slice: 8,
            with_button: false,
            momentary: true,
            with_custom: false,
        },
        0,
        8,
        0,
        300.0,
    );
    let mut mom_pending = Pending::new();
    let mom_kids = children_of(&mom, strip_node_from_screen(&mom, false));
    let mom_segs = &mom_kids[1..9];
    let _ = send(
        &mut mom,
        &mut mom_pending,
        &mut mom_delta,
        &key_tap(NamedKey::Tab),
    );
    let _ = send(
        &mut mom,
        &mut mom_pending,
        &mut mom_delta,
        &key_tap(NamedKey::End),
    );
    assert!(
        visible_preset_indices(&mom, mom_segs).contains(&7),
        "momentary End must scroll segment 7 into view"
    );
    let _ = send(
        &mut mom,
        &mut mom_pending,
        &mut mom_delta,
        &key_tap(NamedKey::Enter),
    );
    assert_eq!(read_log(&mut mom, mom_st), vec![7]);
    assert_eq!(mom.recheck_paint(), []);
}
