//! Integration tests for `MT-19`: [`Segmented`] (`Variant::Group`), [`Seg`],
//! [`SegmentedState`], and [`Hint`] keycap widgets.
//!
//! Covers every `app-readiness.md` §1.4 / `RD:1019` and `MT-D6 §5`
//! contract:
//! - One Tab stop, arrows (`←`/`→`) and `Home`/`End`, flush `Part::SegmentRing`
//!   on the focused segment (no outer ring on `SegmentGroup`), 0 animations.
//! - Pointer click selects without stealing keyboard focus.
//! - Blocked segment takes press, fires `on_change` with blocked index, keeps
//!   prior selection, and never runs Measure on mask flips.
//! - Momentary mode fires on press without keeping selection.
//! - Standalone & embedded [`Hint`]: `Disabled` interlock look, cell update
//!   repaints only the hint.
//! - Live label cell updates with `.chars(n)` run `0` Measure and repaint only
//!   that segment (`Lens` and `LensAt`, `Local` / `Latest` / `Shared`).
//! - Dynamic `.count_of(...)` runs `0` Build, `1` Place, `0` deferred writes,
//!   and visits ONLY changed-position + appended segments in Paint (`MT-D6 §5`),
//!   with incremental == fresh on append, remove-last, and remove-first.
//! - `.custom(...)` segment shown & selected only while `selection == CUSTOM_INDEX`.
//! - Equal widths and narrow-tier progression (hints hide first, then short
//!   labels), with incremental == fresh and `0` overflows.
//! - `0` Build / `0` Measure / `0` Place on a selection flip, `0` colour
//!   literals across every emitted record.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{Latest, Local, Shared};
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{Flex, Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId,
    TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint, Paint32, QuadRec, QuadVariant,
    Record, SlotRef, flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_widgets::feel::{Fill, Layer, Recipe, StateLook};
use kui_widgets::{
    Button, ButtonBody, CUSTOM_INDEX, Component, Feel, Finish, Hint, HintBody, InlineText, Part,
    Root, Seg, Segmented, SegmentedBody, SegmentedState, Text, Theme, Themes, Token, Ui, Variant,
};

static TEST_HINT: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::Hint, Finish::Neutral);
    let mut states = base.states;
    states[kui_widgets::State::Disabled as usize] = StateLook {
        border: Token::BezelRim,
        ink: Token::MutedDim,
        layers: &[Layer::Face(Fill::Flat(Token::PressLo))],
    };
    Recipe { states, ..base }
};

const fn finish_segment_recipe(face: Token, ink: Token) -> Recipe {
    let base = *kui_widgets::probe::FEEL.recipe(Part::GroupSegment, Finish::Neutral);
    let mut states = base.states;
    states[kui_widgets::State::Idle as usize] = StateLook {
        border: Token::Clear,
        ink,
        layers: match face {
            Token::PositiveHi => &[
                Layer::Face(Fill::Flat(Token::PositiveHi)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
            Token::NegativeHi => &[
                Layer::Face(Fill::Flat(Token::NegativeHi)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
            _ => &[
                Layer::Face(Fill::Flat(Token::WarningHi)),
                Layer::Seam {
                    token: Token::KeySeam,
                },
            ],
        },
    };
    Recipe { states, ..base }
}

static TEST_SEG_NEUTRAL: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::GroupSegment, Finish::Neutral);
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

static TEST_SEG_POS: Recipe = finish_segment_recipe(Token::PositiveHi, Token::PositiveInk);
static TEST_SEG_NEG: Recipe = finish_segment_recipe(Token::NegativeHi, Token::NegativeInk);
static TEST_SEG_WARN: Recipe = finish_segment_recipe(Token::WarningHi, Token::WarningInk);

static TEST_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("segmented-test")
    .part(Part::Hint, &TEST_HINT)
    .with(Part::GroupSegment, Finish::Neutral, &TEST_SEG_NEUTRAL)
    .with(Part::GroupSegment, Finish::Positive, &TEST_SEG_POS)
    .with(Part::GroupSegment, Finish::Negative, &TEST_SEG_NEG)
    .with(Part::GroupSegment, Finish::Warning, &TEST_SEG_WARN);

const _: () = assert!(TEST_FEEL.fits(), "test feel must fit part caps");

const THEME: Theme = Theme::new(
    kui_widgets::probe::SCHEME,
    kui_widgets::probe::PALETTE,
    &TEST_FEEL,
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
        .map(|slots| slots.iter().collect())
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

/// Semantic glyph record (resolving `SlotRef` to `GlyphKey` so incremental vs
/// fresh comparisons do not depend on glyph cache insertion order).
#[derive(Debug, PartialEq)]
struct SemanticGlyph {
    origin: [f32; 2],
    key: Option<GlyphKey>,
    color: Paint32,
    row: u32,
    flags: u32,
}

/// Draw-order snapshot of all quads and resolved glyphs from `Phases::replay`
/// for deterministic incremental-equals-fresh comparisons.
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
                quads.extend_from_slice(qs);
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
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

fn painted_nodes(delta: &FrameDelta) -> BTreeSet<u32> {
    delta.segments().iter().map(|s| s.id.index()).collect()
}

fn assert_zero_color_literals(snap: &SceneSnapshot) {
    assert!(!snap.quads.is_empty(), "expected non-empty quad records");
    for q in &snap.quads {
        assert_eq!(
            q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
            0,
            "literal colour in QuadRec: {q:?}"
        );
    }
    for g in &snap.glyphs {
        assert_eq!(
            g.flags & flags::LIT0,
            0,
            "literal colour in GlyphRec: {g:?}"
        );
    }
}

fn inline8(s: &str) -> InlineText<8> {
    let mut t = InlineText::<8>::new();
    t.try_push_str(s).expect("fits InlineText<8>");
    t
}

fn read_desk_selected(phases: &mut Phases, st: StateId<DeskModel>) -> u8 {
    let lease = phases.lease();
    *lease.state(st).unwrap().selected.get(&lease)
}

fn read_desk_log(phases: &mut Phases, st: StateId<DeskModel>) -> Vec<u8> {
    let lease = phases.lease();
    lease.state(st).unwrap().log.get(&lease).clone()
}

// ---------------------------------------------------------------------------
// Test 1, 2 & 3: Tab, Arrows, Home/End, Flush Ring, Click No-Focus-Steal,
//                Blocked Press, Zero B/M/P on Flip & Mask Change
// ---------------------------------------------------------------------------

kui_core::state! {
    struct DeskModel {
        seg_state: SegmentedState,
        selected: Local<u8>,
        blocked: Local<u32>,
        disabled: Local<u32>,
        log: Local<Vec<u8>>,
        btn_clicks: Local<u32>,
    }
}

fn on_desk_select(cx: &mut ActionCx<'_>, st: StateId<DeskModel>, (): (), index: u8) {
    cx.update(st, |m, marks| {
        let blocked = *m.blocked.current();
        m.log.edit(marks, |v| v.push(index));
        if index < 32 && (blocked & (1u32 << index)) == 0 {
            m.selected.set(marks, index);
        }
    });
}

fn on_desk_btn(cx: &mut ActionCx<'_>, st: StateId<DeskModel>, (): (), (): ()) {
    cx.update(st, |m, marks| m.btn_clicks.edit(marks, |n| *n += 1));
}

#[derive(PartialEq)]
struct DeskScreen {
    st: StateId<DeskModel>,
    style: StyleId,
    count: usize,
}

impl Component for DeskScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let segs_3 = [Seg::new("BID"), Seg::new("MID"), Seg::new("ASK")];
        let segs = &segs_3[..self.count];
        ui.column(Flex::column().gap(12.0), |ui| {
            ui.add(Button::labeled(
                "Before",
                self.style,
                Action::new(self.st, (), on_desk_btn),
            ));
            ui.add(
                Segmented::of(
                    DeskModel::seg_state(self.st),
                    DeskModel::selected(self.st),
                    segs,
                    self.style,
                )
                .variant(Variant::Group)
                .blocked(DeskModel::blocked(self.st))
                .disabled(DeskModel::disabled(self.st))
                .on_change(Action::new(self.st, (), on_desk_select)),
            );
            ui.add(Button::labeled(
                "After",
                self.style,
                Action::new(self.st, (), on_desk_btn),
            ));
        });
    }
}

fn mount_desk(
    count: usize,
    blocked: u32,
    disabled: u32,
) -> (Phases, StateId<DeskModel>, FrameDelta) {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 200, 1.0);
    let st = unrooted.lease().insert_state(|cx| DeskModel {
        seg_state: SegmentedState::new(cx),
        selected: cx.local(0),
        blocked: cx.local(blocked),
        disabled: cx.local(disabled),
        log: cx.local(Vec::new()),
        btn_clicks: cx.local(0),
    });
    let mut phases = unrooted.root(Root::new(DeskScreen { st, style, count }));
    let _themes = install_theme::<DeskScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    assert_eq!(phases.recheck_paint(), []);
    (phases, st, delta)
}

#[test]
fn tab_arrows_home_end_and_flush_segment_ring() {
    let (mut phases, st, mut delta) = mount_desk(3, 0, 0);
    let mut pending = Pending::new();

    let buttons = nodes_of::<ButtonBody<Action<DeskModel, (), ()>, ()>>(&phases);
    assert_eq!(buttons.len(), 2);
    let before_btn = buttons[0];
    let after_btn = buttons[1];

    let root_col = children_of(&phases, phases.root())[0];
    let col_kids = children_of(&phases, root_col);
    assert_eq!(col_kids.len(), 3);
    let seg_parent = col_kids[1];
    let seg_kids = children_of(&phases, seg_parent);
    assert_eq!(seg_kids.len(), 4);
    let focus_anchor = seg_kids[0];
    let seg0 = seg_kids[1];
    let seg1 = seg_kids[2];
    let seg2 = seg_kids[3];

    // Equal widths across all 3 segments.
    let w0 = bounds_of(&phases, seg0)[2] - bounds_of(&phases, seg0)[0];
    let w1 = bounds_of(&phases, seg1)[2] - bounds_of(&phases, seg1)[0];
    let w2 = bounds_of(&phases, seg2)[2] - bounds_of(&phases, seg2)[0];
    assert_eq!(w0, w1);
    assert_eq!(w1, w2);

    // Tab 1 -> before_btn, Tab 2 -> Segmented (sole tab stop), Tab 3 -> after_btn.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(before_btn));

    let t0 = Instant::now();
    for inp in key_tap(NamedKey::Tab) {
        pending.push(inp);
    }
    phases.dispatch(&mut pending, t0);
    delta.reset();
    let before_v = phases.visits();
    let frame = phases.frame_sampled(false, t0, &mut delta);
    let focus_v = phases.visits().since(before_v);
    assert_eq!(phases.focused(), Some(focus_anchor));
    assert_eq!(frame.deferred, 0);
    // MT-D6 test 9a: SegmentRing has instant motion -> 0 tracks, 0 Props.
    assert_eq!(phases.active_animations(), 0);
    assert_eq!(focus_v.lane(PROPS), 0);

    // Flush SegmentRing is drawn strictly inside seg0's box (not on seg_parent!).
    let parent_quads = quads_for_node(&delta, seg_parent);
    assert!(
        parent_quads.is_empty(),
        "SegmentGroup cushion must NOT repaint or draw an outer ring on focus"
    );
    let seg0_quads = quads_for_node(&delta, seg0);
    let seg0_bounds = bounds_of(&phases, seg0);
    let seg0_w = seg0_bounds[2] - seg0_bounds[0];
    let seg0_h = seg0_bounds[3] - seg0_bounds[1];
    let ring0 = seg0_quads
        .iter()
        .find(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR))
        .expect("focused segment draws flush SegmentRing");
    assert_eq!(
        ring0.rect,
        [0.0, 0.0, seg0_w, seg0_h],
        "SegmentRing sits flush inside segment 0 (grow == 0)"
    );
    assert!(ring0.radii[0] != 0 && ring0.radii[1] != 0);

    // ArrowRight -> selects 1 (Middle), ring moves flush onto seg1 with square corners!
    let (v, deferred) = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v)[..3], [0, 0, 0], "arrow flip is 0 B/M/P");
    assert_eq!(read_desk_selected(&mut phases, st), 1);
    let seg1_quads = quads_for_node(&delta, seg1);
    let ring1 = seg1_quads
        .iter()
        .find(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR))
        .expect("seg1 draws flush SegmentRing");
    assert_eq!(ring1.rect, [0.0, 0.0, w1, seg0_h]);
    assert_eq!(ring1.radii, [0, 0], "Middle SegmentRing has square corners");

    // End -> selects 2; Home -> selects 0; ArrowLeft at 0 stays at 0.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::End),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 2);
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Home),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 0);
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowLeft),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 0);

    // One more Tab leaves Segmented straight to after_btn (proving 1 tab stop total).
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(after_btn));

    assert_zero_color_literals(&snapshot_scene(&phases));
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn click_selects_without_stealing_focus() {
    let (mut phases, st, mut delta) = mount_desk(3, 0, 0);
    let mut pending = Pending::new();

    let buttons = nodes_of::<ButtonBody<Action<DeskModel, (), ()>, ()>>(&phases);
    let before_btn = buttons[0];
    let root_col = children_of(&phases, phases.root())[0];
    let seg_kids = children_of(&phases, children_of(&phases, root_col)[1]);
    let seg1 = seg_kids[2];
    let seg2 = seg_kids[3];

    // Focus `before_btn` via Tab.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(before_btn));

    // Click seg1: selection moves to 1, AND focus stays on `before_btn`!
    let p1 = center_of(&phases, seg1);
    let (v, deferred) = send(&mut phases, &mut pending, &mut delta, &click(p1));
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v)[..3], [0, 0, 0], "click flip is 0 B/M/P");
    assert_eq!(read_desk_selected(&mut phases, st), 1);
    assert_eq!(
        phases.focused(),
        Some(before_btn),
        "clicking a segment must NOT steal keyboard focus"
    );

    // A later ArrowRight does NOT move Segmented because focus stayed on before_btn.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 1);

    // Click seg2: selection moves to 2, focus STILL on before_btn.
    let p2 = center_of(&phases, seg2);
    let _ = send(&mut phases, &mut pending, &mut delta, &click(p2));
    assert_eq!(read_desk_selected(&mut phases, st), 2);
    assert_eq!(phases.focused(), Some(before_btn));
}

#[test]
fn blocked_and_disabled_segments_and_zero_measure_on_mask_flip() {
    // Segment 1 (MID) is blocked (bit 1); segment 2 (ASK) is disabled (bit 2).
    let (mut phases, st, mut delta) = mount_desk(3, 0b010, 0b100);
    let mut pending = Pending::new();

    let root_col = children_of(&phases, phases.root())[0];
    let seg_kids = children_of(&phases, children_of(&phases, root_col)[1]);
    let focus_anchor = seg_kids[0];
    let seg0 = seg_kids[1];
    let seg1 = seg_kids[2];
    let seg2 = seg_kids[3];

    let p1 = center_of(&phases, seg1);
    let p2 = center_of(&phases, seg2);

    // Cursor: pointer on blocked seg1, NotAllowed on disabled seg2.
    let _ = send(&mut phases, &mut pending, &mut delta, &[move_to(p1)]);
    assert_eq!(phases.take_cursor(), Some(CursorIcon::Pointer));
    let _ = send(&mut phases, &mut pending, &mut delta, &[move_to(p2)]);
    assert_eq!(phases.take_cursor(), Some(CursorIcon::NotAllowed));

    // Click disabled seg2 -> does NOT fire on_change, selection stays 0.
    let _ = send(&mut phases, &mut pending, &mut delta, &click(p2));
    assert_eq!(read_desk_log(&mut phases, st), Vec::<u8>::new());
    assert_eq!(read_desk_selected(&mut phases, st), 0);

    // Click blocked seg1 -> fires on_change(1), keeps selection at 0!
    let _ = send(&mut phases, &mut pending, &mut delta, &click(p1));
    assert_eq!(read_desk_log(&mut phases, st), vec![1]);
    assert_eq!(read_desk_selected(&mut phases, st), 0);

    // Tab onto Segmented, press ArrowRight -> reports blocked index 1, keeps selection 0
    // and keeps flush SegmentRing on seg0!
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(focus_anchor));
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(read_desk_log(&mut phases, st), vec![1, 1]);
    assert_eq!(read_desk_selected(&mut phases, st), 0);

    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(
        quads_for_node(&replay, seg0)
            .iter()
            .any(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR)),
        "ring must stay on seg0 after blocked arrow"
    );
    assert!(
        !quads_for_node(&replay, seg1)
            .iter()
            .any(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR)),
        "blocked seg1 must not take ring"
    );

    // Even if blocked bit 0 becomes set while selection == 0, segment 0 draws State::Blocked
    // (different records from State::Selected).
    let selected_seg0_quads = quads_for_node(&replay, seg0);
    assert!(!selected_seg0_quads.is_empty());
    let _ = phases.lease().update(st, |m, marks| {
        m.blocked.set(marks, 0b011);
    });
    let (v_blk0, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v_blk0)[..3], [0, 0, 0]);
    let mut replay_blk = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_blk);
    let blocked_seg0_quads = quads_for_node(&replay_blk, seg0);
    assert!(!blocked_seg0_quads.is_empty());
    assert_ne!(
        selected_seg0_quads, blocked_seg0_quads,
        "Blocked must outrank Selected visually"
    );

    // Clear blocked mask -> 0 Build / 0 Measure / 0 Place (Paint only)!
    let _ = phases.lease().update(st, |m, marks| {
        m.blocked.set(marks, 0);
    });
    let (v_unblock, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(
        lanes(v_unblock)[..3],
        [0, 0, 0],
        "blocked mask is Paint-only (0 Build, 0 Measure, 0 Place)"
    );
    assert!(v_unblock.lane(PAINT) > 0);

    // Now that seg1 is unblocked, ArrowRight moves selection to 1!
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 1);

    // ArrowRight again skips disabled seg2 and stays on 1.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(read_desk_selected(&mut phases, st), 1);
}

// ---------------------------------------------------------------------------
// Test 4: Momentary Mode
// ---------------------------------------------------------------------------

kui_core::state! {
    struct MomentaryModel {
        seg_state: SegmentedState,
        fires: Local<Vec<u8>>,
    }
}

fn on_nudge(cx: &mut ActionCx<'_>, st: StateId<MomentaryModel>, (): (), idx: u8) {
    cx.update(st, |m, marks| m.fires.edit(marks, |v| v.push(idx)));
}

fn read_fires(phases: &mut Phases, st: StateId<MomentaryModel>) -> Vec<u8> {
    let lease = phases.lease();
    lease.state(st).unwrap().fires.get(&lease).clone()
}

#[derive(PartialEq)]
struct MomentaryScreen {
    st: StateId<MomentaryModel>,
    style: StyleId,
}

impl Component for MomentaryScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(
            Segmented::momentary_of(
                MomentaryModel::seg_state(self.st),
                &[Seg::new("-1"), Seg::new("+1")],
                self.style,
            )
            .on_change(Action::new(self.st, (), on_nudge)),
        );
    }
}

#[test]
fn momentary_mode_fires_without_keeping_selection() {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| MomentaryModel {
        seg_state: SegmentedState::new(cx),
        fires: cx.local(Vec::new()),
    });
    let mut phases = unrooted.root(Root::new(MomentaryScreen { st, style }));
    let _themes = install_theme::<MomentaryScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    let _ = step_frame(&mut phases, &mut delta, true);

    let seg_parent = children_of(&phases, phases.root())[0];
    let kids = children_of(&phases, seg_parent);
    let (seg0, _seg1) = (kids[1], kids[2]);
    let p0 = center_of(&phases, seg0);

    let before_snap = snapshot_scene(&phases);

    // Click seg0 twice: fires twice, keeps no selection (records match idle after pointer leaves).
    let _ = send(&mut phases, &mut pending, &mut delta, &click(p0));
    let _ = send(&mut phases, &mut pending, &mut delta, &click(p0));
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(Point::new(300.0, 100.0))],
    );
    assert_eq!(read_fires(&mut phases, st), vec![0, 0]);
    assert_eq!(
        snapshot_scene(&phases),
        before_snap,
        "momentary press keeps no selected visual state"
    );

    // Tab -> ArrowRight moves ring to seg1 without firing; Enter fires 1; Space fires 1.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::ArrowRight),
    );
    assert_eq!(read_fires(&mut phases, st), vec![0, 0]);
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Enter),
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Space),
    );
    assert_eq!(read_fires(&mut phases, st), vec![0, 0, 1, 1]);
}

// ---------------------------------------------------------------------------
// Test 5: Standalone & Embedded Hint Keycap
// ---------------------------------------------------------------------------

kui_core::state! {
    struct HintModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        standalone_label: Local<InlineText<8>>,
        standalone_disabled: Local<bool>,
        #[cells(hint_at)]
        hints: [Local<InlineText<8>>; 2],
        hint0_disabled: Local<bool>,
    }
}

#[derive(PartialEq)]
struct HintScreen {
    st: StateId<HintModel>,
    seg_style: StyleId,
    hint_style: StyleId,
}

impl Component for HintScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let h0 = Hint::of(HintModel::hint_at(self.st, 0), self.hint_style)
            .disabled(HintModel::hint0_disabled(self.st))
            .fixed_chars(1);
        let h1 = Hint::of(HintModel::hint_at(self.st, 1), self.hint_style)
            .disabled(HintModel::hint0_disabled(self.st));
        ui.column(Flex::column().gap(8.0), |ui| {
            ui.add(
                Hint::of(HintModel::standalone_label(self.st), self.hint_style)
                    .disabled(HintModel::standalone_disabled(self.st)),
            );
            ui.add(
                Segmented::of(
                    HintModel::seg_state(self.st),
                    HintModel::sel(self.st),
                    &[Seg::new("BUY"), Seg::new("SELL")],
                    self.seg_style,
                )
                .hints(&[h0, h1]),
            );
        });
    }
}

#[test]
fn hint_standalone_disabled_look_and_cell_update_repaints_only_hint() {
    let (cfg, seg_style, hint_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 160, 1.0);
    let st = unrooted.lease().insert_state(|cx| HintModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        standalone_label: cx.local(inline8("B")),
        standalone_disabled: cx.local(false),
        hints: [cx.local(inline8("W")), cx.local(inline8("1"))],
        hint0_disabled: cx.local(false),
    });
    let mut phases = unrooted.root(Root::new(HintScreen {
        st,
        seg_style,
        hint_style,
    }));
    let _themes = install_theme::<HintScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);

    let col = children_of(&phases, phases.root())[0];
    let col_kids = children_of(&phases, col);
    let standalone_hint = col_kids[0];
    let seg_parent = col_kids[1];
    let seg_kids = children_of(&phases, seg_parent);
    assert_eq!(seg_kids.len(), 5);
    let embedded_hint0 = seg_kids[3];
    let embedded_hint1 = seg_kids[4];

    // Standalone hint disabled flip -> 0 B/M/P, 1 Paint (standalone hint only), records change!
    let idle_quads = quads_for_node(&delta, standalone_hint);
    let _ = phases.lease().update(st, |m, marks| {
        m.standalone_disabled.set(marks, true);
    });
    let (v_dis, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v_dis), [0, 0, 0, 1]);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([standalone_hint.index()])
    );
    let dis_quads = quads_for_node(&delta, standalone_hint);
    assert!(!dis_quads.is_empty());
    assert_ne!(
        idle_quads, dis_quads,
        "Hint Disabled state must draw Part::Hint's Disabled look"
    );

    // Embedded hint 0 (fixed_chars(1)) cell update ("W" -> "K"): 0 B/M/P, 1 Paint (ONLY hint0)!
    let _ = phases.lease().update(st, |m, marks| {
        m.hints[0].set(marks, inline8("K"));
    });
    let (v_hint, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(
        lanes(v_hint),
        [0, 0, 0, 1],
        "fixed-width Hint cell update is 0 B/M/P, 1 Paint"
    );
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([embedded_hint0.index()])
    );

    // Embedded hint 1 (unfixed) cell update ("1" -> "2"): 0 Build, 0 Place, 1 Paint (ONLY hint1)!
    let _ = phases.lease().update(st, |m, marks| {
        m.hints[1].set(marks, inline8("2"));
    });
    let (v_hint1, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_hint1.lane(BUILD), 0);
    assert_eq!(v_hint1.lane(PLACE), 0);
    assert_eq!(v_hint1.lane(PAINT), 1, "only the updated Hint paints");
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([embedded_hint1.index()])
    );

    assert_zero_color_literals(&snapshot_scene(&phases));
    assert_eq!(phases.recheck_paint(), []);
    let _ = HintBody::<Text, bool>::paint;
}

// ---------------------------------------------------------------------------
// Test 6, 7 & 8: Live Label Cells (.chars(n)), Dynamic Count (MT-D6 §5),
//                Custom Segment, Latest/Shared Sources
// ---------------------------------------------------------------------------

kui_core::state! {
    struct PresetModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        count: Local<u8>,
        #[cells(preset_at)]
        presets: [Local<InlineText<8>>; 6],
        custom_label: Local<InlineText<8>>,
    }
}

#[derive(PartialEq)]
struct PresetScreen {
    st: StateId<PresetModel>,
    style: StyleId,
    with_custom: bool,
}

impl Component for PresetScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let segs = [
            Seg::of(PresetModel::preset_at(self.st, 0)),
            Seg::of(PresetModel::preset_at(self.st, 1)),
            Seg::of(PresetModel::preset_at(self.st, 2)),
            Seg::of(PresetModel::preset_at(self.st, 3)),
            Seg::of(PresetModel::preset_at(self.st, 4)),
            Seg::of(PresetModel::preset_at(self.st, 5)),
        ];
        if self.with_custom {
            ui.add(
                Segmented::of(
                    PresetModel::seg_state(self.st),
                    PresetModel::sel(self.st),
                    &segs,
                    self.style,
                )
                .count_of(PresetModel::count(self.st))
                .custom(Seg::of(PresetModel::custom_label(self.st)))
                .chars(4),
            );
        } else {
            ui.add(
                Segmented::of(
                    PresetModel::seg_state(self.st),
                    PresetModel::sel(self.st),
                    &segs,
                    self.style,
                )
                .count_of(PresetModel::count(self.st))
                .chars(4),
            );
        }
    }
}

fn mount_presets(
    count: u8,
    sel: u8,
    labels: [&str; 6],
    custom_str: &str,
    with_custom: bool,
) -> (Phases, StateId<PresetModel>, FrameDelta) {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(640, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| PresetModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(sel),
        count: cx.local(count),
        presets: labels.map(|s| cx.local(inline8(s))),
        custom_label: cx.local(inline8(custom_str)),
    });
    let mut phases = unrooted.root(Root::new(PresetScreen {
        st,
        style,
        with_custom,
    }));
    let _themes = install_theme::<PresetScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    assert_eq!(phases.recheck_paint(), []);
    (phases, st, delta)
}

#[test]
fn label_cell_change_with_chars_repaints_one_segment_with_zero_measure() {
    let (mut phases, st, mut delta) =
        mount_presets(4, 0, ["1", "2", "5", "10", "20", "50"], "37", false);

    let seg_parent = children_of(&phases, phases.root())[0];
    let kids = children_of(&phases, seg_parent);
    let seg2 = kids[3];

    let _ = phases.lease().update(st, |m, marks| {
        m.presets[2].set(marks, inline8("15"));
    });
    let (v, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(
        lanes(v),
        [0, 0, 0, 1],
        "label cell change with .chars(4) must run 0 Build, 0 Measure, 0 Place, 1 Paint"
    );
    assert_eq!(painted_nodes(&delta), BTreeSet::from([seg2.index()]));
    assert_eq!(v.overflows(), 0);
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn count_change_runs_one_place_zero_build_and_minimal_paint_visits() {
    let init_labels = ["1", "2", "5", "10", "20", "50"];
    let (mut phases, st, mut delta) = mount_presets(4, 0, init_labels, "37", false);

    let seg_parent = children_of(&phases, phases.root())[0];
    let kids = children_of(&phases, seg_parent);
    let (seg0, seg1, seg2, seg3, seg4) = (kids[1], kids[2], kids[3], kids[4], kids[5]);

    // Append (count 4 -> 5): 0 Build, 1 Segmented Place, ONLY seg3 (Last->Middle)
    // and seg4 (appended Last) paint among segments — NEVER seg0, seg1, seg2!
    let _ = phases.lease().update(st, |m, marks| {
        m.count.set(marks, 5);
    });
    let (v_append, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_append.lane(BUILD), 0, "count change must run 0 Build");
    assert_eq!(
        v_append.lane(PLACE),
        4,
        "count change runs 1 Place of Segmented + Root + FocusAnchor + newly shown seg4 (0 on seg0..=3)"
    );
    let painted = painted_nodes(&delta);
    assert!(
        painted.contains(&seg3.index()),
        "old Last (seg3) must repaint as Middle"
    );
    assert!(
        painted.contains(&seg4.index()),
        "appended seg4 must paint as Last"
    );
    assert!(
        !painted.contains(&seg0.index())
            && !painted.contains(&seg1.index())
            && !painted.contains(&seg2.index()),
        "unchanged segments 0..=2 must NOT be visited by Paint on append; got {painted:?}"
    );
    let (fresh5, _, _) = mount_presets(5, 0, init_labels, "37", false);
    assert_eq!(
        snapshot_scene(&phases),
        snapshot_scene(&fresh5),
        "append incremental must equal fresh"
    );

    // Remove last (count 5 -> 4): 0 Build, ONLY seg3 (Middle->Last) repaints among
    // surviving segments (seg4 clears to empty on unmeasure; seg0..=2 untouched!).
    let _ = phases.lease().update(st, |m, marks| {
        m.count.set(marks, 4);
    });
    let (v_pop, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_pop.lane(BUILD), 0);
    let painted_pop = painted_nodes(&delta);
    assert!(
        painted_pop.contains(&seg3.index()),
        "new Last (seg3) must repaint"
    );
    assert!(
        !painted_pop.contains(&seg0.index())
            && !painted_pop.contains(&seg1.index())
            && !painted_pop.contains(&seg2.index()),
        "unchanged segments 0..=2 must NOT paint on tail removal; got {painted_pop:?}"
    );
    assert!(
        quads_for_node(&delta, seg4).is_empty(),
        "removed seg4 must emit 0 quads"
    );
    let (fresh4, _, _) = mount_presets(4, 0, init_labels, "37", false);
    assert_eq!(
        snapshot_scene(&phases),
        snapshot_scene(&fresh4),
        "remove-last incremental must equal fresh"
    );

    // Remove first (shift labels left and count 4 -> 3): incremental equals fresh!
    let shifted = ["2", "5", "10", "10", "20", "50"];
    let _ = phases.lease().update(st, |m, marks| {
        m.presets[0].set(marks, inline8("2"));
        m.presets[1].set(marks, inline8("5"));
        m.presets[2].set(marks, inline8("10"));
        m.count.set(marks, 3);
    });
    let (_, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    let (fresh3, _, _) = mount_presets(3, 0, shifted, "37", false);
    assert_eq!(
        snapshot_scene(&phases),
        snapshot_scene(&fresh3),
        "remove-first incremental must equal fresh"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn custom_segment_shown_and_selected_only_while_custom() {
    let labels = ["1", "2", "5", "10", "20", "50"];
    let (mut phases, st, mut delta) = mount_presets(3, 1, labels, "37", true);

    let seg_parent = children_of(&phases, phases.root())[0];
    let kids = children_of(&phases, seg_parent);
    assert_eq!(kids.len(), 8);
    let seg2 = kids[3];
    let custom_node = kids[7];

    // While selection == 1 (preset), custom segment is hidden (0 size, 0 quads).
    assert_eq!(
        phases.rect(custom_node).map(|r| (r[2], r[3])),
        Some((0.0, 0.0))
    );
    assert!(quads_for_node(&delta, custom_node).is_empty());

    // Switch selection to CUSTOM_INDEX -> custom segment appears as Last & Selected,
    // seg2 becomes Middle, 0 Build, incremental == fresh!
    let _ = phases.lease().update(st, |m, marks| {
        m.sel.set(marks, CUSTOM_INDEX);
    });
    let (v_show, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_show.lane(BUILD), 0);
    let custom_rect = phases.rect(custom_node).expect("custom laid out");
    assert!(custom_rect[2] > 0.0 && custom_rect[3] > 0.0);
    assert!(painted_nodes(&delta).contains(&seg2.index()));
    assert!(painted_nodes(&delta).contains(&custom_node.index()));

    let (fresh_custom, _, _) = mount_presets(3, CUSTOM_INDEX, labels, "37", true);
    assert_eq!(
        snapshot_scene(&phases),
        snapshot_scene(&fresh_custom),
        "showing custom segment: incremental must equal fresh"
    );

    // Editing typed custom label with .chars(4) repaints ONLY custom_node with 0 Measure!
    let _ = phases.lease().update(st, |m, marks| {
        m.custom_label.set(marks, inline8("42"));
    });
    let (v_edit, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v_edit), [0, 0, 0, 1]);
    assert_eq!(painted_nodes(&delta), BTreeSet::from([custom_node.index()]));

    // Switch selection back to preset 2 -> custom hides, seg2 returns to Last!
    let _ = phases.lease().update(st, |m, marks| {
        m.sel.set(marks, 2);
    });
    let (v_hide, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_hide.lane(BUILD), 0);
    assert_eq!(
        phases.rect(custom_node).map(|r| (r[2], r[3])),
        Some((0.0, 0.0))
    );
    let (fresh_preset, _, _) = mount_presets(3, 2, labels, "42", true);
    assert_eq!(
        snapshot_scene(&phases),
        snapshot_scene(&fresh_preset),
        "hiding custom segment: incremental must equal fresh"
    );
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 9: Narrow Tier (Hints Hide First, Then Short Labels) + Per-Segment Finish
// ---------------------------------------------------------------------------

kui_core::state! {
    struct NarrowModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        max_w: Local<f32>,
    }
}

#[derive(PartialEq)]
struct NarrowScreen {
    st: StateId<NarrowModel>,
    seg_style: StyleId,
    hint_style: StyleId,
}

impl Component for NarrowScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let max_w = *rd.local(&rd.state(self.st).max_w);
        let segs = [
            Seg::new("CALLS").short("C").finish(Finish::Positive),
            Seg::new("PUTS").short("P").finish(Finish::Negative),
            Seg::new("WARN").short("W").finish(Finish::Warning),
        ];
        let hints = [
            Hint::text("Q", self.hint_style),
            Hint::text("W", self.hint_style),
            Hint::text("E", self.hint_style),
        ];
        ui.sized(
            SizedBox::new(Size::ZERO, Size::new(max_w, f32::INFINITY)),
            |ui| {
                ui.add(
                    Segmented::of(
                        NarrowModel::seg_state(self.st),
                        NarrowModel::sel(self.st),
                        &segs,
                        self.seg_style,
                    )
                    .hints(&hints),
                );
            },
        );
    }
}

fn mount_narrow(max_w: f32) -> (Phases, StateId<NarrowModel>, FrameDelta) {
    let (cfg, seg_style, hint_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(600, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| NarrowModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        max_w: cx.local(max_w),
    });
    let mut phases = unrooted.root(Root::new(NarrowScreen {
        st,
        seg_style,
        hint_style,
    }));
    let _themes = install_theme::<NarrowScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, deferred) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(deferred, 0);
    assert_eq!(phases.recheck_paint(), []);
    (phases, st, delta)
}

#[test]
fn narrow_tier_hides_hints_first_then_shortens_labels_and_matches_fresh() {
    let (mut phases, st, mut delta) = mount_narrow(500.0);
    let sized = children_of(&phases, phases.root())[0];
    let seg_parent = children_of(&phases, sized)[0];
    let kids = children_of(&phases, seg_parent);
    assert_eq!(kids.len(), 7);
    let (seg0, seg1, seg2) = (kids[1], kids[2], kids[3]);
    let (hint0, hint1, hint2) = (kids[4], kids[5], kids[6]);

    // Wide tier: hints visible, full labels shown, per-segment finishes distinct.
    let full_w = phases.rect(seg_parent).unwrap()[2];
    assert!(phases.rect(hint0).unwrap()[2] > 0.0);
    assert!(phases.rect(hint1).unwrap()[2] > 0.0);
    assert!(phases.rect(hint2).unwrap()[2] > 0.0);
    let q0 = quads_for_node(&delta, seg0);
    let q1 = quads_for_node(&delta, seg1);
    let q2 = quads_for_node(&delta, seg2);
    assert_ne!(
        q1[0].fill_paint(),
        q2[0].fill_paint(),
        "Negative and Warning segments draw distinct finish face tokens"
    );
    let _ = q0;
    let wide_snap = snapshot_scene(&phases);

    // Medium-narrow: smaller than full_w (hints hide first), wide enough for full labels.
    let no_hints_w = (full_w - 20.0).max(170.0);
    let _ = phases.lease().update(st, |m, marks| {
        m.max_w.set(marks, no_hints_w);
    });
    let (v_nh, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_nh.overflows(), 0);
    assert_eq!(phases.rect(hint0).unwrap()[2], 0.0, "hints hide first");
    assert_eq!(phases.rect(hint1).unwrap()[2], 0.0);
    assert_eq!(phases.rect(hint2).unwrap()[2], 0.0);
    let no_hints_snap = snapshot_scene(&phases);
    let (fresh_nh, _, _) = mount_narrow(no_hints_w);
    assert_eq!(
        no_hints_snap,
        snapshot_scene(&fresh_nh),
        "NoHints tier incremental must equal fresh"
    );

    // Tight-narrow: narrower than full labels without hints -> switches to short "C"/"P"/"W"!
    let short_w = 100.0;
    let _ = phases.lease().update(st, |m, marks| {
        m.max_w.set(marks, short_w);
    });
    let (v_short, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_short.overflows(), 0);
    assert_eq!(phases.rect(hint0).unwrap()[2], 0.0);
    let short_snap = snapshot_scene(&phases);
    assert!(
        short_snap.glyphs.len() < no_hints_snap.glyphs.len(),
        "short tier draws abbreviated 1-char labels (fewer glyphs than CALLS/PUTS/WARN)"
    );
    let (fresh_short, _, _) = mount_narrow(short_w);
    assert_eq!(
        short_snap,
        snapshot_scene(&fresh_short),
        "Short tier incremental must equal fresh"
    );

    // Expand back to 500 -> returns identically to wide tier!
    let _ = phases.lease().update(st, |m, marks| {
        m.max_w.set(marks, 500.0);
    });
    let (_, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(snapshot_scene(&phases), wide_snap);
    assert_eq!(phases.recheck_paint(), []);
}

// ---------------------------------------------------------------------------
// Test 10: Latest & Shared Cell Sources + Standalone StateId<SegmentedState>
// ---------------------------------------------------------------------------

kui_core::state! {
    struct MirrorModel {
        sel: Latest<u8>,
        blocked: Shared<u32>,
        count: Latest<u8>,
    }
}

#[derive(PartialEq)]
struct MirrorScreen {
    seg_st: StateId<SegmentedState>,
    model: StateId<MirrorModel>,
    style: StyleId,
}

impl Component for MirrorScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(
            Segmented::of(
                self.seg_st,
                MirrorModel::sel(self.model),
                &[Seg::new("A"), Seg::new("B"), Seg::new("C")],
                self.style,
            )
            .blocked(MirrorModel::blocked(self.model))
            .count_of(MirrorModel::count(self.model)),
        );
    }
}

#[test]
fn latest_and_shared_mirror_cells_drive_segmented_with_zero_build() {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 120, 1.0);
    let (sel_cell, mut sel_tx) = Latest::new(unrooted.lease().changes(), 0u8);
    let (blk_cell, mut blk_tx) = Shared::new(unrooted.lease().changes(), 0u32);
    let (cnt_cell, mut cnt_tx) = Latest::new(unrooted.lease().changes(), 2u8);
    let seg_st = unrooted.lease().insert_state(SegmentedState::new);
    let model = unrooted.lease().insert_state(|_| MirrorModel {
        sel: sel_cell,
        blocked: blk_cell,
        count: cnt_cell,
    });
    let mut phases = unrooted.root(Root::new(MirrorScreen {
        seg_st,
        model,
        style,
    }));
    let _themes = install_theme::<MirrorScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);

    sel_tx.store(1);
    let (v_sel, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v_sel)[..3], [0, 0, 0]);
    assert!(v_sel.lane(PAINT) > 0);

    blk_tx.store(0b10);
    let (v_blk, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(lanes(v_blk)[..3], [0, 0, 0]);

    cnt_tx.store(3);
    let (v_cnt, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    assert_eq!(v_cnt.lane(BUILD), 0);
    assert_eq!(phases.recheck_paint(), []);

    let _ = SegmentedBody::<StateId<SegmentedState>, (), Text, (), (), (), (), (), ()>::paint;
}

// ---------------------------------------------------------------------------
// Test 11: Enter/Space never activates hidden/out-of-range segments & ring
// clamps on shrink / out-of-range selection
// ---------------------------------------------------------------------------

fn has_segment_ring(replay: &FrameDelta, node: NodeId) -> bool {
    quads_for_node(replay, node)
        .iter()
        .any(|q| q.variant() == Some(QuadVariant::Rect) && q.fill_paint() == Some(Paint::CLEAR))
}

kui_core::state! {
    struct ShrinkModel {
        seg_state: SegmentedState,
        count: Local<u8>,
        sel: Local<u8>,
        log: Local<Vec<u8>>,
    }
}

fn on_shrink_log(cx: &mut ActionCx<'_>, st: StateId<ShrinkModel>, (): (), index: u8) {
    cx.update(st, |m, marks| m.log.edit(marks, |v| v.push(index)));
}

#[derive(PartialEq)]
struct ShrinkScreen {
    st: StateId<ShrinkModel>,
    style: StyleId,
    momentary: bool,
}

impl Component for ShrinkScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        if self.momentary {
            ui.add(
                Segmented::momentary_of(
                    ShrinkModel::seg_state(self.st),
                    &[Seg::new("A"), Seg::new("B"), Seg::new("C"), Seg::new("D")],
                    self.style,
                )
                .count_of(ShrinkModel::count(self.st))
                .on_change(Action::new(self.st, (), on_shrink_log)),
            );
        } else {
            ui.add(
                Segmented::of(
                    ShrinkModel::seg_state(self.st),
                    ShrinkModel::sel(self.st),
                    &[Seg::new("A"), Seg::new("B"), Seg::new("C")],
                    self.style,
                )
                .count_of(ShrinkModel::count(self.st))
                .on_change(Action::new(self.st, (), on_shrink_log)),
            );
        }
    }
}

fn read_shrink_log(phases: &mut Phases, st: StateId<ShrinkModel>) -> Vec<u8> {
    let mut out = Vec::new();
    let _ = phases.lease().update(st, |m, _marks| {
        out = m.log.current().clone();
    });
    out
}

#[test]
fn enter_and_space_never_activate_hidden_segment_and_ring_clamps_on_shrink() {
    // Momentary control whose count shrinks 4 -> 2 -> 0 while focused on slot 3.
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(420, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| ShrinkModel {
        seg_state: SegmentedState::new(cx),
        count: cx.local(4),
        sel: cx.local(0),
        log: cx.local(Vec::new()),
    });
    let mut phases = unrooted.root(Root::new(ShrinkScreen {
        st,
        style,
        momentary: true,
    }));
    let _themes = install_theme::<ShrinkScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);
    let mut pending = Pending::new();

    let seg_kids = children_of(&phases, children_of(&phases, phases.root())[0]);
    let (focus_anchor, seg1, seg3) = (seg_kids[0], seg_kids[2], seg_kids[4]);

    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(focus_anchor));
    for _ in 0..3 {
        let _ = send(
            &mut phases,
            &mut pending,
            &mut delta,
            &key_tap(NamedKey::ArrowRight),
        );
    }
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(has_segment_ring(&replay, seg3), "ring must start on seg3");

    // Shrink count 4 -> 2 BEFORE running Place: Enter & Space MUST NOT fire hidden slot 3!
    let _ = phases.lease().update(st, |m, marks| {
        m.count.set(marks, 2);
    });
    for &inp in &key_tap(NamedKey::Enter) {
        pending.push(inp);
    }
    for &inp in &key_tap(NamedKey::Space) {
        pending.push(inp);
    }
    phases.dispatch(&mut pending, Instant::now());
    assert_eq!(
        read_shrink_log(&mut phases, st),
        Vec::<u8>::new(),
        "Enter/Space must never fire hidden slot 3 after count shrinks"
    );

    // Now run frame: Place clamps focus.slot 3 -> 1 so ring moves to seg1 (no vanished ring).
    let (_, deferred) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(deferred, 0);
    let mut replay_clamped = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_clamped);
    assert!(
        has_segment_ring(&replay_clamped, seg1),
        "ring must clamp to last visible seg1 when count shrinks below focus.slot"
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Enter),
    );
    assert_eq!(
        read_shrink_log(&mut phases, st),
        vec![1],
        "Enter after clamp activates visible slot 1"
    );

    // Shrink count 2 -> 0: Enter & Space must fire nothing.
    let _ = phases.lease().update(st, |m, marks| {
        m.count.set(marks, 0);
    });
    let _ = step_frame(&mut phases, &mut delta, false);
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Enter),
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Space),
    );
    assert_eq!(
        read_shrink_log(&mut phases, st),
        vec![1],
        "Enter/Space must fire nothing when count == 0"
    );
}

#[test]
fn out_of_range_selection_falls_back_ring_and_enter_to_visible_segment() {
    // Choice control with out-of-range selection (CUSTOM_INDEX with no .custom, and 9 >= 3).
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(420, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| ShrinkModel {
        seg_state: SegmentedState::new(cx),
        count: cx.local(3),
        sel: cx.local(CUSTOM_INDEX),
        log: cx.local(Vec::new()),
    });
    let mut phases = unrooted.root(Root::new(ShrinkScreen {
        st,
        style,
        momentary: false,
    }));
    let _themes = install_theme::<ShrinkScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);
    let mut pending = Pending::new();

    let seg_kids = children_of(&phases, children_of(&phases, phases.root())[0]);
    let seg0 = seg_kids[1];
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(
        has_segment_ring(&replay, seg0),
        "out-of-range CUSTOM_INDEX without .custom must fall back ring to seg0"
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Enter),
    );
    assert_eq!(
        read_shrink_log(&mut phases, st),
        vec![0],
        "Enter with out-of-range CUSTOM_INDEX must activate visible fallback 0, never CUSTOM_INDEX"
    );

    // Set selection = 9 (>= preset_cap 3): ring stays on seg0 and Space fires 0.
    let _ = phases.lease().update(st, |m, marks| {
        m.sel.set(marks, 9);
    });
    let _ = step_frame(&mut phases, &mut delta, false);
    let mut replay2 = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay2);
    assert!(
        has_segment_ring(&replay2, seg0),
        "out-of-range selection >= preset_cap must fall back ring to seg0"
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Space),
    );
    assert_eq!(read_shrink_log(&mut phases, st), vec![0, 0]);
}

// ---------------------------------------------------------------------------
// Test 12: Disable while focused -> lose focus -> re-enable leaves 0 ghost ring
// ---------------------------------------------------------------------------

kui_core::state! {
    struct ToggleEnabledModel {
        seg_state: SegmentedState,
        sel: Local<u8>,
        enabled: Local<bool>,
    }
}

#[derive(PartialEq)]
struct ToggleEnabledScreen {
    st: StateId<ToggleEnabledModel>,
    style: StyleId,
}

impl Component for ToggleEnabledScreen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let enabled = *rd.local(&rd.state(self.st).enabled);
        ui.column(Flex::column().gap(8.0), |ui| {
            ui.add(Button::labeled("OTHER", self.style, ()));
            ui.add(
                Segmented::of(
                    ToggleEnabledModel::seg_state(self.st),
                    ToggleEnabledModel::sel(self.st),
                    &[Seg::new("BID"), Seg::new("ASK")],
                    self.style,
                )
                .enabled(enabled),
            );
        });
    }
}

#[test]
fn disable_while_focused_clears_focus_ring_on_blur_with_no_ghost() {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 140, 1.0);
    let st = unrooted.lease().insert_state(|cx| ToggleEnabledModel {
        seg_state: SegmentedState::new(cx),
        sel: cx.local(0),
        enabled: cx.local(true),
    });
    let mut phases = unrooted.root(Root::new(ToggleEnabledScreen { st, style }));
    let _themes = install_theme::<ToggleEnabledScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);
    let mut pending = Pending::new();

    let col = children_of(&phases, phases.root())[0];
    let seg_kids = children_of(&phases, children_of(&phases, col)[1]);
    let (focus_anchor, seg0, seg1) = (seg_kids[0], seg_kids[1], seg_kids[2]);

    // Tab onto button, then onto Segmented.
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(focus_anchor));

    // Positive control: seg0 shows focus ring while focused and enabled.
    let mut replay_on = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_on);
    assert!(
        has_segment_ring(&replay_on, seg0),
        "positive control: seg0 must draw focus ring while focused"
    );

    // Disable Segmented while focused, then clear focus (FocusLost delivered while !enabled).
    let _ = phases.lease().update(st, |m, marks| {
        m.enabled.set(marks, false);
    });
    let _ = step_frame(&mut phases, &mut delta, false);
    phases.lease().focus(None);
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_ne!(phases.focused(), Some(focus_anchor));

    // Re-enable Segmented WITHOUT focusing it: must draw 0 ghost SegmentRing!
    let _ = phases.lease().update(st, |m, marks| {
        m.enabled.set(marks, true);
    });
    let _ = step_frame(&mut phases, &mut delta, false);
    assert_ne!(phases.focused(), Some(focus_anchor));
    let mut replay_after = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay_after);
    assert!(
        !has_segment_ring(&replay_after, seg0) && !has_segment_ring(&replay_after, seg1),
        "re-enabling after blur-while-disabled must leave 0 ghost SegmentRing"
    );
}

// ---------------------------------------------------------------------------
// Test 13: Custom-only Segmented remains focusable when custom is shown
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct CustomOnlyScreen {
    st: StateId<ShrinkModel>,
    style: StyleId,
}

impl Component for CustomOnlyScreen {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.add(
            Segmented::of(
                ShrinkModel::seg_state(self.st),
                ShrinkModel::sel(self.st),
                &[] as &[Seg],
                self.style,
            )
            .custom(Seg::new("TYPED"))
            .on_change(Action::new(self.st, (), on_shrink_log)),
        );
    }
}

#[test]
fn custom_only_segmented_is_focusable_and_activates_custom() {
    let (cfg, style, _) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 120, 1.0);
    let st = unrooted.lease().insert_state(|cx| ShrinkModel {
        seg_state: SegmentedState::new(cx),
        count: cx.local(0),
        sel: cx.local(CUSTOM_INDEX),
        log: cx.local(Vec::new()),
    });
    let mut phases = unrooted.root(Root::new(CustomOnlyScreen { st, style }));
    let _themes = install_theme::<CustomOnlyScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut phases, &mut delta, true);
    let mut pending = Pending::new();

    let seg_kids = children_of(&phases, children_of(&phases, phases.root())[0]);
    let (focus_anchor, custom_node) = (seg_kids[0], seg_kids[1]);

    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Tab),
    );
    assert_eq!(phases.focused(), Some(focus_anchor));
    let mut replay = FrameDelta::with_capacity(CAP);
    phases.replay(&mut replay);
    assert!(
        has_segment_ring(&replay, custom_node),
        "custom-only segmented must draw flush SegmentRing on custom segment"
    );
    let _ = send(
        &mut phases,
        &mut pending,
        &mut delta,
        &key_tap(NamedKey::Enter),
    );
    assert_eq!(read_shrink_log(&mut phases, st), vec![CUSTOM_INDEX]);
}
