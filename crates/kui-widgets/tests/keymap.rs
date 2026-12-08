//! Integration tests for `MT-31`: [`Keymap`], [`Legend`], [`KeymapRow`],
//! [`KeymapState`], [`ModText`], and sealed cell/modifier sources.
//!
//! Covers every `app-readiness.md §1.2.6`, `RD:1036`, `MT-D2 §3.9b`,
//! and `MT-D2 §6.11` contract:
//! - Per-row repaint on action state change (`1` Paint, `0` B/M/P, `0` deferred).
//! - Per-segment repaint on live label cell update with `label_chars` (`1` Paint,
//!   `0` B/M/P).
//! - Holding/releasing `Shift` (and other modifiers) switches legend and keymap
//!   text in `Paint` with `0` Build, `0` Measure, `0` Place, repainting only
//!   modifier-sensitive rows (`Local`, `Latest`, `Shared`, `Lens` and `LensAt`).
//! - Unmounted / closed `Clip` overlay reads `0` row memos (`Memo<ModText>` and
//!   `Memo<KeymapState>`).
//! - `Part::Hint` keycaps with distinct `Idle` vs `Disabled` looks, zero colour
//!   literals, `over_reserve == 0`, `chunk_moves == 0`, and `incremental == fresh`
//!   across state, modifier, scale, and feel switches.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{ByPtr, Latest, Local, Shared, Word};
use kui_core::input::Modifiers;
use kui_core::layout::{Size, SizedBox};
use kui_core::node::NodeId;
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, Memo, PAINT, PLACE, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_records::{
    DeltaCapacity, FrameDelta, GlyphKeyBits, GlyphRec, Paint32, QuadRec, Record, RowKind, SlotRef,
    flags,
};
use kui_text::{DeclaredStyles, FontLibrary, GlyphKey, StyleId, TextStyle};
use kui_widgets::feel::{Fill, Layer, Recipe, StateLook};
use kui_widgets::{
    Component, Elevation, Feel, Finish, InlineText, KEYCAP_CAP, Keymap, KeymapBody, KeymapRow,
    KeymapState, KeymapStatus, Legend, LegendBody, MAX_KEYMAP_ROWS, ModText, Part, Root, State,
    Text, Theme, Themes, Token, Tone, Ui,
};

static TEST_HINT: Recipe = {
    let base = *kui_widgets::probe::FEEL.recipe(Part::Hint, Finish::Neutral);
    let mut states = base.states;
    states[State::Disabled as usize] = StateLook {
        border: Token::BezelRim,
        ink: Token::MutedDim,
        layers: &[Layer::Face(Fill::Flat(Token::PressLo))],
    };
    Recipe { states, ..base }
};

static TEST_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("keymap-test")
    .part(Part::Hint, &TEST_HINT);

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
    let key_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let label_style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    (cfg, key_style, label_style)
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

fn lanes(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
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
        if let Some(kids) = nodes.children(node) {
            let list: Vec<NodeId> = kids.iter().collect();
            stack.extend(list.into_iter().rev());
        }
    }
    out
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

fn assert_zero_color_literals(snap: &SceneSnapshot) {
    assert!(!snap.quads.is_empty(), "expected non-empty quad records");
    assert!(!snap.glyphs.is_empty(), "expected non-empty glyph records");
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

fn node_quads_and_glyphs(delta: &FrameDelta, node: NodeId) -> (Vec<QuadRec>, Vec<GlyphRec>) {
    let mut quads = Vec::new();
    let mut glyphs = Vec::new();
    for seg in delta.segments() {
        if seg.id.index() == node.index() {
            for run in delta.runs_of(seg) {
                if let Some(qs) = delta.run_records::<QuadRec>(run) {
                    quads.extend_from_slice(qs);
                }
                if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                    glyphs.extend_from_slice(gs);
                }
            }
        }
    }
    (quads, glyphs)
}

fn inline32(s: &str) -> InlineText<32> {
    InlineText::<32>::from_str_truncating(s)
}

// ---------------------------------------------------------------------------
// 1. Per-row repaint on state change (Keymap)
// ---------------------------------------------------------------------------

kui_core::state! {
    struct SheetModel {
        #[cells(label_at)]
        labels: [Local<InlineText<32>>; 6],
        #[cells(state_at)]
        states: [Local<KeymapState>; 6],
    }
}

#[derive(PartialEq)]
struct SheetScreen {
    st: StateId<SheetModel>,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for SheetScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let keys = ["B", "S", "X", "F", "1", "?"];
        let rows: [KeymapRow<_, _>; 6] = std::array::from_fn(|i| {
            KeymapRow::of(
                keys[i],
                SheetModel::label_at(self.st, i as u32),
                SheetModel::state_at(self.st, i as u32),
            )
        });
        ui.add(
            Keymap::new(&rows, self.key_style, self.label_style)
                .key_chars(3)
                .label_chars(20)
                .gap(6.0),
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end multi-state per-row repaint integration scenario"
)]
fn keymap_state_change_repaints_only_that_row() {
    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 320, 1.0);
    let st = unrooted.lease().insert_state(|cx| SheetModel {
        labels: [
            cx.local(inline32("Buy @ Bid")),
            cx.local(inline32("Sell @ Ask")),
            cx.local(inline32("Cancel All")),
            cx.local(inline32("Flatten")),
            cx.local(inline32("Size 1")),
            cx.local(inline32("Toggle Keymap")),
        ],
        states: [
            cx.local(KeymapState::READY.with_tone(Tone::Positive)),
            cx.local(KeymapState::READY.with_tone(Tone::Negative)),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
        ],
    });
    let mut phases = unrooted.root(Root::new(SheetScreen {
        st,
        key_style,
        label_style,
    }));
    let _themes = install_theme::<SheetScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);

    let (_cold_v, cold_def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(cold_def, 0);
    assert_eq!(
        phases.paint_stats().over_reserve,
        0,
        "no over-reserve on cold frame"
    );
    assert_eq!(
        phases.paint_stats().chunk_moves,
        0,
        "no chunk moves on cold frame"
    );
    assert_zero_color_literals(&snapshot_scene(&phases));

    let km_node = *nodes_of::<
        KeymapBody<
            kui_core::phase::LensAt<SheetModel, Local<InlineText<32>>>,
            kui_core::phase::LensAt<SheetModel, Local<KeymapState>>,
            (),
        >,
    >(&phases)
    .first()
    .expect("Keymap mounted");
    let row_nodes = children_of(&phases, km_node);
    assert_eq!(row_nodes.len(), 6);

    // Every row has vertical monotonic placement and aligned label starts (key_chars = 3).
    let mut prev_y = -1.0_f32;
    let mut expected_label_x: Option<f32> = None;
    for &row in &row_nodes {
        let [x, y, w, h] = phases.rect(row).expect("row placed");
        assert_eq!(x, 0.0);
        assert!(y > prev_y, "rows stack vertically: {y} <= {prev_y}");
        assert!(w > 0.0 && h > 0.0);
        prev_y = y;

        let (qs, gs) = node_quads_and_glyphs(&delta, row);
        assert!(!qs.is_empty(), "row draws Part::Hint keycap quad");
        assert!(gs.len() >= 2, "row draws keycap + label glyphs");
        let max_q_x1 = qs.iter().map(|q| q.rect[2]).fold(0.0_f32, f32::max);
        let first_label_x = gs
            .iter()
            .filter(|g| g.origin[0] > max_q_x1)
            .map(|g| g.origin[0])
            .fold(f32::INFINITY, f32::min);
        assert!(first_label_x.is_finite());
        if let Some(ex) = expected_label_x {
            assert!(
                (first_label_x - ex).abs() < 1.0,
                "key_chars aligns label column across rows: {first_label_x} vs {ex}"
            );
        } else {
            expected_label_x = Some(first_label_x);
        }
    }

    // Capture Ready visuals for row 2.
    let (ready_quads, ready_glyphs) = node_quads_and_glyphs(&delta, row_nodes[2]);
    let ready_label_color = ready_glyphs.last().expect("label glyph").color();

    // Flip ONLY row 2 -> Disabled.
    phases.lease().update(st, |m, marks| {
        m.states[2].set(marks, KeymapState::DISABLED);
    });
    let (v_dis, def_dis) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_dis, 0);
    assert_eq!(
        lanes(v_dis),
        [0, 0, 0, 1],
        "state change must run 0 B/M/P and exactly 1 Paint"
    );
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([row_nodes[2].index()]),
        "ONLY row 2 may repaint"
    );
    let (dis_quads, dis_glyphs) = node_quads_and_glyphs(&delta, row_nodes[2]);
    assert_ne!(
        dis_quads, ready_quads,
        "Disabled state must draw Part::Hint State::Disabled recipe"
    );
    assert_ne!(
        dis_glyphs.last().unwrap().color(),
        ready_label_color,
        "Disabled state must switch label ink to MutedDim"
    );

    // Flip row 2 -> Blocked (disabled keycap look, muted ink distinct from Disabled MutedDim).
    phases.lease().update(st, |m, marks| {
        m.states[2].set(marks, KeymapState::BLOCKED);
    });
    let (v_blk, def_blk) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_blk, 0);
    assert_eq!(lanes(v_blk), [0, 0, 0, 1]);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([row_nodes[2].index()])
    );
    let (blk_quads, blk_glyphs) = node_quads_and_glyphs(&delta, row_nodes[2]);
    assert_eq!(
        blk_quads, dis_quads,
        "Blocked keycap uses Part::Hint State::Disabled look"
    );
    assert_ne!(
        blk_glyphs.last().unwrap().color(),
        dis_glyphs.last().unwrap().color(),
        "Blocked label ink (Muted) differs from Disabled (MutedDim)"
    );

    // Flip row 2 -> Active (Idle keycap look, Accent ink).
    phases.lease().update(st, |m, marks| {
        m.states[2].set(marks, KeymapState::ACTIVE);
    });
    let (v_act, def_act) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_act, 0);
    assert_eq!(lanes(v_act), [0, 0, 0, 1]);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([row_nodes[2].index()])
    );
    let (act_quads, act_glyphs) = node_quads_and_glyphs(&delta, row_nodes[2]);
    assert_eq!(act_quads, ready_quads, "Active keycap uses State::Idle");
    assert_ne!(
        act_glyphs.last().unwrap().color(),
        ready_label_color,
        "Active label ink (Accent) differs from Ready Plain"
    );

    // Update ONLY row 4's label cell (with label_chars = 20 -> 0 Measure, 1 Paint!).
    phases.lease().update(st, |m, marks| {
        m.labels[4].set(marks, inline32("Size 10"));
    });
    let (v_lbl, def_lbl) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_lbl, 0);
    assert_eq!(
        lanes(v_lbl),
        [0, 0, 0, 1],
        "fixed-slot label cell tick must run 0 B/M/P and 1 Paint"
    );
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([row_nodes[4].index()])
    );
}

// ---------------------------------------------------------------------------
// 2. Legend inline strip: per-segment repaint & Shift modifier switching
// ---------------------------------------------------------------------------

kui_core::state! {
    struct LegendModel {
        mods: Local<Modifiers>,
        #[cells(label_at)]
        labels: [Local<InlineText<32>>; 4],
        #[cells(alt_label_at)]
        alt_labels: [Local<InlineText<32>>; 4],
        #[cells(state_at)]
        states: [Local<KeymapState>; 4],
    }
}

#[derive(PartialEq)]
struct LegendScreen {
    st: StateId<LegendModel>,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for LegendScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        // Items 0 and 1 react to Shift; items 2 and 3 are modifier-invariant.
        let items = [
            KeymapRow::of(
                "B",
                LegendModel::label_at(self.st, 0),
                LegendModel::state_at(self.st, 0),
            )
            .on_shift_with_key("⇧B", LegendModel::alt_label_at(self.st, 0)),
            KeymapRow::of(
                "S",
                LegendModel::label_at(self.st, 1),
                LegendModel::state_at(self.st, 1),
            )
            .on_shift(LegendModel::alt_label_at(self.st, 1)),
            KeymapRow::of(
                "X",
                LegendModel::label_at(self.st, 2),
                LegendModel::state_at(self.st, 2),
            ),
            KeymapRow::of(
                "?",
                LegendModel::label_at(self.st, 3),
                LegendModel::state_at(self.st, 3),
            ),
        ];
        ui.add(
            Legend::new(&items, self.key_style, self.label_style)
                .modifiers(LegendModel::mods(self.st))
                .label_chars(14)
                .gap(12.0),
        );
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end Shift hold/release and incremental-equals-fresh legend scenario"
)]
fn legend_shift_switches_text_in_paint_with_zero_build_and_selective_repaint() {
    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 80, 1.0);
    let st = unrooted.lease().insert_state(|cx| LegendModel {
        mods: cx.local(Modifiers::NONE),
        labels: [
            cx.local(inline32("Buy @ Bid")),
            cx.local(inline32("Sell @ Ask")),
            cx.local(inline32("Cancel")),
            cx.local(inline32("Help")),
        ],
        alt_labels: [
            cx.local(inline32("Buy @ Ask")),
            cx.local(inline32("Sell @ Bid")),
            cx.local(inline32("")),
            cx.local(inline32("")),
        ],
        states: [
            cx.local(KeymapState::READY.with_tone(Tone::Positive)),
            cx.local(KeymapState::READY.with_tone(Tone::Negative)),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
        ],
    });
    let mut phases = unrooted.root(Root::new(LegendScreen {
        st,
        key_style,
        label_style,
    }));
    let _themes = install_theme::<LegendScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);

    let (_cold_v, cold_def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(cold_def, 0);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    let snap_base = snapshot_scene(&phases);
    assert_zero_color_literals(&snap_base);

    let leg_node = *nodes_of::<
        LegendBody<
            kui_core::phase::LensAt<LegendModel, Local<InlineText<32>>>,
            kui_core::phase::LensAt<LegendModel, Local<KeymapState>>,
            kui_core::phase::Lens<LegendModel, Local<Modifiers>>,
        >,
    >(&phases)
    .first()
    .expect("Legend mounted");
    let seg_nodes = children_of(&phases, leg_node);
    assert_eq!(seg_nodes.len(), 4);

    // Segments lay out left-to-right on a single horizontal strip.
    let mut prev_x = -1.0_f32;
    for &seg in &seg_nodes {
        let [x, _y, w, h] = phases.rect(seg).expect("segment placed");
        assert!(
            x > prev_x,
            "legend items advance left-to-right: {x} <= {prev_x}"
        );
        assert!(w > 0.0 && h > 0.0);
        prev_x = x;
    }

    // Hold Shift: 0 Build, 0 Measure, 0 Place; ONLY the 2 shift-sensitive segments repaint!
    phases.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::SHIFT);
    });
    let (v_shift, def_shift) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_shift, 0);
    assert_eq!(
        lanes(v_shift),
        [0, 0, 0, 2],
        "Shift press must run 0 Build/Measure/Place and repaint only the 2 shift-sensitive segments"
    );
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([seg_nodes[0].index(), seg_nodes[1].index()]),
        "modifier-invariant segments 2 and 3 must NOT repaint on Shift"
    );
    let snap_shift = snapshot_scene(&phases);
    assert_ne!(
        snap_shift.glyphs, snap_base.glyphs,
        "Shift must visibly switch legend keycap/label glyphs"
    );
    assert_zero_color_literals(&snap_shift);

    // Incremental under Shift == fresh tree built directly with Shift held.
    let (cfg_f, ks_f, ls_f) = text_config();
    let mut unrooted_f = Phases::unrooted(cfg_f, || {}, |_| {});
    unrooted_f.set_viewport(800, 80, 1.0);
    let st_f = unrooted_f.lease().insert_state(|cx| LegendModel {
        mods: cx.local(Modifiers::SHIFT),
        labels: [
            cx.local(inline32("Buy @ Bid")),
            cx.local(inline32("Sell @ Ask")),
            cx.local(inline32("Cancel")),
            cx.local(inline32("Help")),
        ],
        alt_labels: [
            cx.local(inline32("Buy @ Ask")),
            cx.local(inline32("Sell @ Bid")),
            cx.local(inline32("")),
            cx.local(inline32("")),
        ],
        states: [
            cx.local(KeymapState::READY.with_tone(Tone::Positive)),
            cx.local(KeymapState::READY.with_tone(Tone::Negative)),
            cx.local(KeymapState::READY),
            cx.local(KeymapState::READY),
        ],
    });
    let mut fresh = unrooted_f.root(Root::new(LegendScreen {
        st: st_f,
        key_style: ks_f,
        label_style: ls_f,
    }));
    let _themes_f = install_theme::<LegendScreen>(&mut fresh);
    let mut delta_f = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut fresh, &mut delta_f, true);
    assert_eq!(
        snap_shift,
        snapshot_scene(&fresh),
        "incremental Shift switch must match fresh Shift scene record-for-record"
    );

    // Release Shift -> reverts identically to base scene with 0 Build/Measure/Place.
    phases.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::NONE);
    });
    let (v_rel, def_rel) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_rel, 0);
    assert_eq!(lanes(v_rel), [0, 0, 0, 2]);
    assert_eq!(snapshot_scene(&phases), snap_base);

    // Quote tick updating segment 2's label cell repaints ONLY segment 2.
    phases.lease().update(st, |m, marks| {
        m.labels[2].set(marks, inline32("Cancel (3)"));
    });
    let (v_q, def_q) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_q, 0);
    assert_eq!(lanes(v_q), [0, 0, 0, 1]);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([seg_nodes[2].index()])
    );
}

// ---------------------------------------------------------------------------
// 3. Closed Clip overlay reads 0 row memos (MT-D2 §6.11)
// ---------------------------------------------------------------------------

thread_local! {
    static OVERLAY_LABEL_COMPUTES: Cell<usize> = const { Cell::new(0) };
    static OVERLAY_STATE_COMPUTES: Cell<usize> = const { Cell::new(0) };
}

kui_core::state! {
    struct OverlayModel {
        open: Local<bool>,
        mods: Local<Modifiers>,
        #[cells(price_at)]
        prices: [Local<u32>; 3],
        #[cells(enabled_at)]
        enabled: [Local<bool>; 3],
        #[cells(label_memo_at)]
        label_memos: [Memo<ModText<32>>; 3],
        #[cells(state_memo_at)]
        state_memos: [Memo<KeymapState>; 3],
    }
}

fn compute_label_memo<const I: usize>(
    rd: &Rd<'_, lane::Memo>,
    id: StateId<OverlayModel>,
) -> ModText<32> {
    OVERLAY_LABEL_COMPUTES.with(|c| c.set(c.get() + 1));
    let st = rd.state(id);
    let px = *rd.local(&st.prices[I]);
    let mut base = InlineText::<32>::new();
    let _ = std::fmt::Write::write_fmt(&mut base, format_args!("Act{I} @ {px}"));
    let mut sh = InlineText::<32>::new();
    let _ = std::fmt::Write::write_fmt(&mut sh, format_args!("Act{I} Mkt {px}"));
    ModText::<32> {
        base,
        shift: sh,
        alt: InlineText::new(),
        ctrl: InlineText::new(),
        super_key: InlineText::new(),
    }
}

fn compute_state_memo<const I: usize>(
    rd: &Rd<'_, lane::Memo>,
    id: StateId<OverlayModel>,
) -> KeymapState {
    OVERLAY_STATE_COMPUTES.with(|c| c.set(c.get() + 1));
    let st = rd.state(id);
    KeymapState::enabled(*rd.local(&st.enabled[I]))
}

fn build_overlay_model(cx: &mut kui_core::phase::StateCx<'_, OverlayModel>) -> OverlayModel {
    OverlayModel {
        open: cx.local(false),
        mods: cx.local(Modifiers::NONE),
        prices: [cx.local(100), cx.local(200), cx.local(300)],
        enabled: [cx.local(true), cx.local(true), cx.local(false)],
        label_memos: [
            cx.memo(compute_label_memo::<0>),
            cx.memo(compute_label_memo::<1>),
            cx.memo(compute_label_memo::<2>),
        ],
        state_memos: [
            cx.memo(compute_state_memo::<0>),
            cx.memo(compute_state_memo::<1>),
            cx.memo(compute_state_memo::<2>),
        ],
    }
}

#[derive(PartialEq)]
struct OverlayScreen {
    st: StateId<OverlayModel>,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for OverlayScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let open = *ui.read(&ui.state(self.st).open);
        if open {
            ui.sized(SizedBox::fixed(Size::new(320.0, 200.0)))
                .show(|ui| {
                    ui.surface(Elevation::Raised).clipped().show(|ui| {
                        ui.clip().show(|ui| {
                            let rows = [
                                KeymapRow::of(
                                    "B",
                                    OverlayModel::label_memo_at(self.st, 0),
                                    OverlayModel::state_memo_at(self.st, 0),
                                ),
                                KeymapRow::of(
                                    "S",
                                    OverlayModel::label_memo_at(self.st, 1),
                                    OverlayModel::state_memo_at(self.st, 1),
                                ),
                                KeymapRow::of(
                                    "X",
                                    OverlayModel::label_memo_at(self.st, 2),
                                    OverlayModel::state_memo_at(self.st, 2),
                                ),
                            ];
                            ui.add(
                                Keymap::new(&rows, self.key_style, self.label_style)
                                    .modifiers(OverlayModel::mods(self.st))
                                    .label_chars(18),
                            );
                        });
                    });
                });
        }
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "end-to-end closed/open/closed Clip overlay memo lifecycle scenario"
)]
fn closed_clip_overlay_reads_zero_row_memos() {
    OVERLAY_LABEL_COMPUTES.with(|c| c.set(0));
    OVERLAY_STATE_COMPUTES.with(|c| c.set(0));
    let label_computes = || OVERLAY_LABEL_COMPUTES.with(Cell::get);
    let state_computes = || OVERLAY_STATE_COMPUTES.with(Cell::get);

    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 320, 1.0);
    let st = unrooted.lease().insert_state(build_overlay_model);
    let mut phases = unrooted.root(Root::new(OverlayScreen {
        st,
        key_style,
        label_style,
    }));
    let _themes = install_theme::<OverlayScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);

    // Closed initially: cold frame + 5 rounds of input & modifier churn read 0 memos.
    let _ = step_frame(&mut phases, &mut delta, true);
    assert_eq!(label_computes(), 0);
    assert_eq!(state_computes(), 0);

    for step in 1_u32..=5 {
        phases.lease().update(st, |m, marks| {
            m.prices[0].set(marks, 100 + step);
            m.prices[1].set(marks, 200 + step);
            m.enabled[2].set(marks, step % 2 == 0);
            m.mods.set(
                marks,
                if step % 2 == 0 {
                    Modifiers::SHIFT
                } else {
                    Modifiers::NONE
                },
            );
        });
        let (v, def) = step_frame(&mut phases, &mut delta, false);
        assert_eq!(def, 0);
        assert_eq!(
            lanes(v),
            [0, 0, 0, 0],
            "closed overlay runs 0 lanes on churn"
        );
    }
    assert_eq!(
        label_computes(),
        0,
        "closed overlay must compute 0 label memos"
    );
    assert_eq!(
        state_computes(),
        0,
        "closed overlay must compute 0 state memos"
    );

    // Open overlay: mounts inside Clip, computes each of the 3 label & state memos once.
    phases.lease().update(st, |m, marks| {
        m.open.set(marks, true);
    });
    let (_, def_open) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_open, 0);
    assert_eq!(label_computes(), 3);
    assert_eq!(state_computes(), 3);
    // Verify a RowKind::Clip row was emitted by the overlay container.
    assert!(
        delta
            .rows()
            .iter()
            .any(|w| w.row.kind == RowKind::Clip as u32),
        "overlay inside Clip must emit RowKind::Clip"
    );
    assert_zero_color_literals(&snapshot_scene(&phases));

    // While open, mutate row 1's price -> ONLY row 1's label memo recomputes and ONLY row 1 paints!
    let km_node = *nodes_of::<
        KeymapBody<
            kui_core::phase::LensAt<OverlayModel, Memo<ModText<32>>>,
            kui_core::phase::LensAt<OverlayModel, Memo<KeymapState>>,
            kui_core::phase::Lens<OverlayModel, Local<Modifiers>>,
        >,
    >(&phases)
    .first()
    .expect("Keymap mounted when open");
    let row_nodes = children_of(&phases, km_node);
    phases.lease().update(st, |m, marks| {
        m.prices[1].set(marks, 999);
    });
    let (v_row1, def_row1) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_row1, 0);
    assert_eq!(lanes(v_row1), [0, 0, 0, 1]);
    assert_eq!(
        painted_nodes(&delta),
        BTreeSet::from([row_nodes[1].index()])
    );
    assert_eq!(label_computes(), 4);
    assert_eq!(state_computes(), 3);

    // While open, press Shift -> 0 Build/Measure/Place, 0 extra memo computes (ModText selects in Paint!).
    phases.lease().update(st, |m, marks| {
        m.mods.set(marks, Modifiers::SHIFT);
    });
    let (v_sh, def_sh) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def_sh, 0);
    assert_eq!(
        lanes(v_sh),
        [0, 0, 0, 3],
        "all 3 ModText rows repaint in Paint"
    );
    assert_eq!(
        label_computes(),
        4,
        "Shift flip does not invalidate or recompute ModText memos"
    );

    // Close overlay again: further churn computes 0 memos!
    phases.lease().update(st, |m, marks| {
        m.open.set(marks, false);
    });
    let _ = step_frame(&mut phases, &mut delta, false);

    let lc_closed = label_computes();
    let sc_closed = state_computes();
    for step in 10_u32..15 {
        phases.lease().update(st, |m, marks| {
            m.prices[0].set(marks, step);
            m.prices[1].set(marks, step);
            m.prices[2].set(marks, step);
            m.enabled[0].set(marks, step % 2 == 0);
            m.mods.set(marks, Modifiers::NONE);
        });
        let (v, def) = step_frame(&mut phases, &mut delta, false);
        assert_eq!(def, 0);
        assert_eq!(lanes(v), [0, 0, 0, 0]);
    }
    assert_eq!(label_computes(), lc_closed);
    assert_eq!(state_computes(), sc_closed);
}

// ---------------------------------------------------------------------------
// 4. Sealed Local / Latest / Shared cell coverage (MT-D2 §3.9b) & ByPtr shared rows
// ---------------------------------------------------------------------------

kui_core::state! {
    struct MirrorModel {
        latest_mods: Latest<Modifiers>,
        shared_mods: Shared<Modifiers>,
        latest_state: Latest<KeymapState>,
        shared_state: Shared<KeymapState>,
        shared_label: Shared<ModText<32>>,
        latest_qty: Latest<u32>,
    }
}

#[derive(PartialEq)]
struct MirrorScreen {
    st: StateId<MirrorModel>,
    key_style: StyleId,
    label_style: StyleId,
    shared_rows: ByPtr<Arc<[KeymapRow]>>,
}

impl Component for MirrorScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let latest_rows = [KeymapRow::of(
            "Q",
            MirrorModel::latest_qty(self.st),
            MirrorModel::latest_state(self.st),
        )];
        let shared_rows_live = [KeymapRow::of(
            "B",
            MirrorModel::shared_label(self.st),
            MirrorModel::shared_state(self.st),
        )];
        ui.column().gap(6.0).show(|ui| {
            ui.add(
                Legend::new(&latest_rows, self.key_style, self.label_style)
                    .modifiers(MirrorModel::latest_mods(self.st))
                    .label_chars(10),
            );
            ui.add(
                Keymap::new(&shared_rows_live, self.key_style, self.label_style)
                    .modifiers(MirrorModel::shared_mods(self.st))
                    .label_chars(16),
            );
            ui.add(
                Keymap::shared(self.shared_rows.share(), self.key_style, self.label_style)
                    .modifiers(MirrorModel::latest_mods(self.st)),
            );
        });
    }
}

#[test]
fn sealed_latest_and_shared_sources_work_and_state_word_round_trips() {
    // Exhaustive KeymapState Word round-trip.
    for status in [
        KeymapStatus::Ready,
        KeymapStatus::Active,
        KeymapStatus::Blocked,
        KeymapStatus::Disabled,
    ] {
        for tone in Tone::ALL {
            let st = KeymapState { status, tone };
            assert_eq!(KeymapState::from_word(st.to_word()), st);
        }
    }

    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(600, 300, 1.0);
    let (lm, mut lm_tx) = Latest::new(unrooted.lease().changes(), Modifiers::NONE);
    let (sm, mut sm_tx) = Shared::new(unrooted.lease().changes(), Modifiers::NONE);
    let (ls, mut ls_tx) = Latest::new(unrooted.lease().changes(), KeymapState::READY);
    let (ss, mut ss_tx) = Shared::new(unrooted.lease().changes(), KeymapState::READY);
    let (sl, mut sl_tx) = Shared::new(
        unrooted.lease().changes(),
        ModText::<32>::new("Buy @ Bid").shift("Buy @ Ask"),
    );
    let (lq, mut lq_tx) = Latest::new(unrooted.lease().changes(), 10_u32);

    let st = unrooted.lease().insert_state(|_| MirrorModel {
        latest_mods: lm,
        shared_mods: sm,
        latest_state: ls,
        shared_state: ss,
        shared_label: sl,
        latest_qty: lq,
    });

    let static_rows: ByPtr<Arc<[KeymapRow]>> = ByPtr::new(Arc::from(vec![
        KeymapRow::text("1", "Preset 1").on_shift("Preset 1x".into()),
        KeymapRow::text("2", "Preset 2"),
    ]));

    let mut phases = unrooted.root(Root::new(MirrorScreen {
        st,
        key_style,
        label_style,
        shared_rows: static_rows,
    }));
    let _themes = install_theme::<MirrorScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);

    let (_cold_v, cold_def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(cold_def, 0);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    let snap0 = snapshot_scene(&phases);
    assert_zero_color_literals(&snap0);

    // Latest<KeymapState> update -> 0 Build/Measure/Place, 1 Paint, quads change.
    assert!(ls_tx.store(KeymapState::DISABLED));
    let (visits_latest_state, _) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(lanes(visits_latest_state), [0, 0, 0, 1]);
    let snap_latest_state = snapshot_scene(&phases);
    assert_ne!(snap_latest_state.quads, snap0.quads);

    // Latest<u32> label update -> 0 Build/Measure/Place, 1 Paint, glyphs change.
    assert!(lq_tx.store(25));
    let (visits_latest_qty, _) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(lanes(visits_latest_qty), [0, 0, 0, 1]);
    let snap_latest_qty = snapshot_scene(&phases);
    assert_ne!(snap_latest_qty.glyphs, snap_latest_state.glyphs);

    // Latest<Modifiers> Shift press -> repaints ONLY the 1 shift-sensitive row AND changes glyphs!
    assert!(lm_tx.store(Modifiers::SHIFT));
    let (visits_latest_mods, _) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(lanes(visits_latest_mods), [0, 0, 0, 1]);
    let snap_latest_mods = snapshot_scene(&phases);
    assert_ne!(
        snap_latest_mods.glyphs, snap_latest_qty.glyphs,
        "Latest<Modifiers> Shift must actually switch painted glyphs"
    );

    // Shared<Modifiers> Shift press -> repaints ONLY the 1 ModText row AND changes glyphs!
    assert!(sm_tx.store(Modifiers::SHIFT));
    let (visits_shared_mods, _) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(lanes(visits_shared_mods), [0, 0, 0, 1]);
    let snap_shared_mods = snapshot_scene(&phases);
    assert_ne!(
        snap_shared_mods.glyphs, snap_latest_mods.glyphs,
        "Shared<Modifiers> Shift must actually switch ModText glyphs"
    );

    // Shared<KeymapState> + Shared<ModText> updates -> 0 Build/Measure/Place, 1 Paint.
    assert!(ss_tx.store(KeymapState::ACTIVE));
    assert!(sl_tx.store(ModText::<32>::new("Buy @ Mid").shift("Buy @ Mkt")));
    let (visits_shared_row, _) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(lanes(visits_shared_row), [0, 0, 0, 1]);
    assert_ne!(snapshot_scene(&phases).glyphs, snap_shared_mods.glyphs);
}

// ---------------------------------------------------------------------------
// 5. Edge cases: empty rows, >64 clamp, UTF-8 keycap truncation, ModText, feel switch
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
struct EdgeScreen {
    key_style: StyleId,
    label_style: StyleId,
    empty: bool,
    many: bool,
    mods: Modifiers,
}

impl Component for EdgeScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        if self.empty {
            ui.add(
                Keymap::<Text, KeymapState>::new(&[], self.key_style, self.label_style).gap(-5.0),
            );
            ui.add(
                Legend::<Text, KeymapState>::new(&[], self.key_style, self.label_style)
                    .gap(f32::NAN),
            );
            return;
        }
        if self.many {
            let rows: Vec<KeymapRow> = (0..(MAX_KEYMAP_ROWS + 10))
                .map(|_| KeymapRow::text("⇧⌘⌥⌃ABCDEFGH", "Action"))
                .collect();
            let km = Keymap::new(&rows, self.key_style, self.label_style)
                .gap(f32::INFINITY)
                .key_gap(-1.0)
                .key_min_width(-10.0);
            assert_eq!(km.row_count(), MAX_KEYMAP_ROWS);
            ui.add(km);
            return;
        }
        let rows = [
            KeymapRow::of(
                "B",
                ModText::<32>::new("Buy")
                    .shift("Buy Shift")
                    .alt("Buy Alt")
                    .ctrl("Buy Ctrl")
                    .super_key("Buy Cmd"),
                KeymapState::READY,
            ),
            KeymapRow::of(
                "",
                ModText::<32>::new("Empty Keycap"),
                KeymapState::DISABLED,
            ),
        ];
        ui.add(
            Keymap::new(&rows, self.key_style, self.label_style)
                .modifiers(self.mods)
                .key_min_width(36.0),
        );
    }
}

#[test]
fn edge_cases_and_feel_switch_incremental_equals_fresh() {
    // ModText precedence & truncation sanity.
    let mt = ModText::<32>::new("Base")
        .shift("Shift")
        .alt("Alt")
        .ctrl("Ctrl")
        .super_key("Super");
    assert_eq!(mt.select(Modifiers::NONE), "Base");
    assert_eq!(mt.select(Modifiers::SHIFT), "Shift");
    assert_eq!(mt.select(Modifiers::ALT), "Alt");
    assert_eq!(mt.select(Modifiers::CONTROL), "Ctrl");
    assert_eq!(mt.select(Modifiers::SUPER), "Super");
    assert!(mt.has_variants());
    assert!(!ModText::<16>::new("Plain").has_variants());

    let trunc = KeymapRow::text("⇧⌘⌥⌃ABCDEFGH", "Trunc");
    assert!(trunc.key.len() <= KEYCAP_CAP);
    assert!(std::str::from_utf8(trunc.key.as_str().as_bytes()).is_ok());

    // Empty rows + negative/NaN gap: 0 panics.
    let (cfg, ks, ls) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 200, 1.0);
    let mut phases = unrooted.root(Root::new(EdgeScreen {
        key_style: ks,
        label_style: ls,
        empty: true,
        many: false,
        mods: Modifiers::NONE,
    }));
    let _themes = install_theme::<EdgeScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(def, 0);

    // >64 rows clamped cleanly.
    let (cfg_m, ks_m, ls_m) = text_config();
    let mut unrooted_m = Phases::unrooted(cfg_m, || {}, |_| {});
    unrooted_m.set_viewport(400, 2400, 1.0);
    let mut phases_m = unrooted_m.root(Root::new(EdgeScreen {
        key_style: ks_m,
        label_style: ls_m,
        empty: false,
        many: true,
        mods: Modifiers::NONE,
    }));
    let _themes_m = install_theme::<EdgeScreen>(&mut phases_m);
    let (_, def_m) = step_frame(&mut phases_m, &mut delta, true);
    assert_eq!(def_m, 0);

    // Feel switch incremental == fresh across scales 1.0 and 1.5.
    for scale in [1.0_f32, 1.5_f32] {
        let (cfg_a, ks_a, ls_a) = text_config();
        let mut unrooted_a = Phases::unrooted(cfg_a, || {}, |_| {});
        unrooted_a.set_viewport(400, 200, scale);
        let mut inc = unrooted_a.root(Root::new(EdgeScreen {
            key_style: ks_a,
            label_style: ls_a,
            empty: false,
            many: false,
            mods: Modifiers::ALT,
        }));
        let themes = {
            let mut lease = inc.lease();
            let t = kui_widgets::probe::THEME.install(&mut lease);
            assert!(Root::<EdgeScreen>::set_look(&mut lease, t.look()));
            t
        };
        let test_feel_id = themes.add_feel(&mut inc.lease(), &TEST_FEEL);
        let _ = step_frame(&mut inc, &mut delta, true);

        // Switch feel incrementally from probe::FEEL -> TEST_FEEL.
        themes.set_feel(&mut inc.lease(), test_feel_id);
        let _ = step_frame(&mut inc, &mut delta, false);

        // Fresh tree built directly with TEST_FEEL at same scale.
        let (cfg_b, ks_b, ls_b) = text_config();
        let mut unrooted_b = Phases::unrooted(cfg_b, || {}, |_| {});
        unrooted_b.set_viewport(400, 200, scale);
        let mut fresh = unrooted_b.root(Root::new(EdgeScreen {
            key_style: ks_b,
            label_style: ls_b,
            empty: false,
            many: false,
            mods: Modifiers::ALT,
        }));
        let _themes_b = install_theme::<EdgeScreen>(&mut fresh);
        let _ = step_frame(&mut fresh, &mut delta, true);

        assert_eq!(
            snapshot_scene(&inc),
            snapshot_scene(&fresh),
            "feel switch incremental == fresh failed at scale {scale}"
        );
    }
}

// ---------------------------------------------------------------------------
// 8. A `label_chars` slot: a wider value draws the overflow mark in its slot
// ---------------------------------------------------------------------------

kui_core::state! {
    struct SlotModel {
        #[cells(slot_label_at)]
        labels: [Local<InlineText<32>>; 2],
        #[cells(slot_state_at)]
        states: [Local<KeymapState>; 2],
    }
}

#[derive(PartialEq)]
struct SlotScreen {
    st: StateId<SlotModel>,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for SlotScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let items = [
            KeymapRow::of(
                "S",
                SlotModel::slot_label_at(self.st, 0),
                SlotModel::slot_state_at(self.st, 0),
            ),
            KeymapRow::of(
                "?",
                SlotModel::slot_label_at(self.st, 1),
                SlotModel::slot_state_at(self.st, 1),
            ),
        ];
        // A modifier-aware `ModText` label takes the same slot rule.
        let sheet = [KeymapRow::of(
            "M",
            ModText::<32>::new("Modify order"),
            KeymapState::READY,
        )];
        ui.column().show(|ui| {
            ui.add(
                Legend::new(&items, self.key_style, self.label_style)
                    .label_chars(4)
                    .gap(12.0),
            );
            ui.add(Keymap::new(&sheet, self.key_style, self.label_style).label_chars(4));
        });
    }
}

type SlotLegendBody = LegendBody<
    kui_core::phase::LensAt<SlotModel, Local<InlineText<32>>>,
    kui_core::phase::LensAt<SlotModel, Local<KeymapState>>,
>;

/// The [`SlotScreen`] with `first` as the first item's label, its state and
/// the look's warning ink.
fn slot_phases(first: &str) -> (Phases, StateId<SlotModel>, Paint32) {
    let (cfg, key_style, label_style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 80, 1.0);
    let st = unrooted.lease().insert_state(|cx| SlotModel {
        labels: [cx.local(inline32(first)), cx.local(inline32("Help"))],
        states: [cx.local(KeymapState::READY), cx.local(KeymapState::READY)],
    });
    let mut phases = unrooted.root(Root::new(SlotScreen {
        st,
        key_style,
        label_style,
    }));
    let themes = install_theme::<SlotScreen>(&mut phases);
    let warning = themes.look().paint(Token::Warning).word();
    (phases, st, warning)
}

/// The label glyphs of a legend item: every glyph right of its keycap quad.
fn label_glyphs(delta: &FrameDelta, item: NodeId) -> Vec<GlyphRec> {
    let (qs, gs) = node_quads_and_glyphs(delta, item);
    let key_x1 = qs.iter().map(|q| q.rect[2]).fold(0.0_f32, f32::max);
    gs.into_iter().filter(|g| g.origin[0] > key_x1).collect()
}

#[test]
fn legend_label_chars_slot_draws_the_overflow_mark_inside_its_slot() {
    let (mut phases, st, warning) = slot_phases("BUY");
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(def, 0);
    let leg = *nodes_of::<SlotLegendBody>(&phases)
        .first()
        .expect("Legend mounted");
    let items = children_of(&phases, leg);
    assert_eq!(items.len(), 2);
    let [_, _, item_w, _] = phases.rect(items[0]).expect("item 0 placed");
    let [next_x, ..] = phases.rect(items[1]).expect("item 1 placed");

    // A value that fits by count draws whole, in the label ink.
    let fits = label_glyphs(&delta, items[0]);
    assert_eq!(fits.len(), 3, "'BUY' draws its 3 letters");
    let text_ink = fits[0].color();

    // A `ModText` row wider than its slot draws the mark too.
    let sheet = *nodes_of::<KeymapBody<ModText<32>, KeymapState>>(&phases)
        .first()
        .expect("Keymap mounted");
    let sheet_rows = children_of(&phases, sheet);
    let modtext = label_glyphs(&delta, sheet_rows[0]);
    assert_eq!(
        modtext.len(),
        4,
        "'Modify order' in a 4-character slot draws '####'"
    );
    assert!(modtext.iter().all(|g| g.color() == warning));

    // A wider value draws the 4-character mark in the warning ink, inside the
    // item's own box, with 0 Build, Measure and Place.
    phases.lease().update(st, |m, marks| {
        m.labels[0].set(marks, inline32("Sell @ Ask"));
    });
    let (v, def) = step_frame(&mut phases, &mut delta, false);
    assert_eq!(def, 0);
    assert_eq!(lanes(v), [0, 0, 0, 1], "a label tick repaints one item");
    assert_eq!(painted_nodes(&delta), BTreeSet::from([items[0].index()]));
    assert_eq!(phases.paint_stats().over_reserve, 0);
    let mark = label_glyphs(&delta, items[0]);
    assert_eq!(
        mark.len(),
        4,
        "a 10-character value in a 4-character slot draws '####'"
    );
    assert!(
        mark.iter().all(|g| g.color() == warning),
        "the mark draws in the warning ink, not the label's"
    );
    let right = mark.iter().map(|g| g.origin[0]).fold(0.0_f32, f32::max);
    assert!(
        right < item_w && right < next_x,
        "the mark stays inside its item ({right} vs width {item_w}, next item at {next_x})"
    );

    // Incremental equals fresh for the overflowing value.
    let (mut fresh, _, _) = slot_phases("Sell @ Ask");
    let mut delta_f = FrameDelta::with_capacity(CAP);
    let _ = step_frame(&mut fresh, &mut delta_f, true);
    assert_eq!(snapshot_scene(&phases), snapshot_scene(&fresh));

    // A fitting value draws whole again.
    phases.lease().update(st, |m, marks| {
        m.labels[0].set(marks, inline32("SELL"));
    });
    let _ = step_frame(&mut phases, &mut delta, false);
    let back = label_glyphs(&delta, items[0]);
    assert_eq!(back.len(), 4, "'SELL' fits its 4-character slot");
    assert!(back.iter().all(|g| g.color() == text_ink));
}

/// The keycap width and gap of every [`RoomScreen`] row: wider than an `S`
/// keycap, so each label starts at `ROOM_KEY + ROOM_GAP`.
const ROOM_KEY: f32 = 40.0;
const ROOM_GAP: f32 = 8.0;

/// Three keymaps of `S` rows with a numeric label style, so the numeric
/// table places their figures: two rows in a 4-character slot, three
/// reference rows with no slot, and one slot row in a keymap `squeeze`
/// points wide.
#[derive(PartialEq)]
struct RoomScreen {
    squeeze: f32,
    key_style: StyleId,
    label_style: StyleId,
}

impl Component for RoomScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let (key, label) = (self.key_style, self.label_style);
        let slotted = [KeymapRow::text("S", "BUY"), KeymapRow::text("S", "%%%%")];
        let plain = [
            KeymapRow::text("S", "####"),
            KeymapRow::text("S", "0000"),
            KeymapRow::text("S", "%%%%"),
        ];
        let squeezed = [KeymapRow::text("S", "1234")];
        let sheet = |rows| {
            Keymap::new(rows, key, label)
                .key_min_width(ROOM_KEY)
                .key_gap(ROOM_GAP)
        };
        ui.column().show(|ui| {
            ui.add(sheet(&slotted).label_chars(4));
            ui.add(sheet(&plain));
            ui.sized(SizedBox::width(self.squeeze)).show(|ui| {
                ui.add(sheet(&squeezed).label_chars(4));
            });
        });
    }
}

/// The [`RoomScreen`] rows after its numeric table landed and one full
/// frame: `[slotted, plain, squeezed]` rows, the frame's records and the
/// look's warning ink.
fn room_frame(squeeze: f32) -> (Phases, [Vec<NodeId>; 3], FrameDelta, Paint32) {
    let mut declared = DeclaredStyles::new();
    let key_style = declared.declare(&TextStyle::default().font_size(11.0).single_line());
    let label_style =
        declared.declare(&TextStyle::default().font_size(13.0).numeric().single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(library(), declared));
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(800, 200, 1.0);
    let mut phases = unrooted.root(Root::new(RoomScreen {
        squeeze,
        key_style,
        label_style,
    }));
    let themes = install_theme::<RoomScreen>(&mut phases);
    let warning = themes.look().paint(Token::Warning).word();
    let engine = phases.text_mut().expect("text engine");
    kui_text::testing::wait_for_numeric_worker(
        &library(),
        || {
            engine.drain_numeric();
            engine.numeric(label_style).map(|_| ())
        },
        "numeric table did not land",
    );
    let mut delta = FrameDelta::with_capacity(CAP);
    let (_, def) = step_frame(&mut phases, &mut delta, true);
    assert_eq!(def, 0);
    let sheets = nodes_of::<KeymapBody<Text, KeymapState>>(&phases);
    assert_eq!(sheets.len(), 3);
    let rows = [0, 1, 2].map(|i| children_of(&phases, sheets[i]));
    (phases, rows, delta, warning)
}

/// The slot's room, with the numeric table landed: Measure reserves the
/// wider of `label_chars` zeros and the overflow mark, a value the table
/// places wider than that room draws the mark (in the look's warning ink),
/// and a row squeezed narrower than its Measure keeps the reservation, so a
/// value within the slot still draws whole.
#[test]
fn keymap_label_chars_slot_reserves_the_mark_and_keeps_its_room_when_squeezed() {
    let label_x = ROOM_KEY + ROOM_GAP;
    let (phases, rows, delta, warning) = room_frame(400.0);
    let label_w = |node: NodeId| phases.rect(node).expect("row placed")[2] - label_x;
    let [slotted, plain, _] = &rows;
    let (mark_w, zeros_w, pct_w) = (label_w(plain[0]), label_w(plain[1]), label_w(plain[2]));
    assert!(
        0.0 < zeros_w && zeros_w < mark_w && mark_w < pct_w,
        "the control: in the test face `0000` < `####` < `%%%%` ({zeros_w}, {mark_w}, {pct_w})"
    );
    assert_eq!(
        label_w(slotted[0]),
        mark_w,
        "a 4-character slot holds `####`, not just `0000`"
    );

    // By count `%%%%` fits; by width, placed from the numeric table, it does
    // not: the mark, in the warning ink.
    let text_ink = label_glyphs(&delta, slotted[0])[0].color();
    assert_ne!(text_ink, warning);
    let pct = label_glyphs(&delta, slotted[1]);
    assert_eq!(pct.len(), 4);
    assert!(
        pct.iter().all(|g| g.color() == warning),
        "`%%%%` wider than its slot draws the mark in the warning ink"
    );
    let plain_pct = label_glyphs(&delta, plain[2]);
    assert!(
        plain_pct.len() == 4 && plain_pct.iter().all(|g| g.color() == text_ink),
        "the control: with no slot `%%%%` draws itself"
    );

    // A row whose box leaves 8 points for a slot of four figures: `1234`
    // still draws whole in the label ink.
    let squeeze = label_x + 8.0;
    let (phases, rows, delta, _) = room_frame(squeeze);
    let row = rows[2][0];
    assert_eq!(
        phases.rect(row).expect("row placed")[2],
        squeeze,
        "the row is narrower than its Measure"
    );
    let figures = label_glyphs(&delta, row);
    assert_eq!(figures.len(), 4);
    assert!(
        figures.iter().all(|g| g.color() == text_ink),
        "`1234` within its slot draws whole in a squeezed row, not the mark"
    );
}
