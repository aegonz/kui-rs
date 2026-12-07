//! Behavioral, layout, baseline, press-shift, Toggle latching, two-clicks
//! stale-props batch guard, record-level LIT0 gate, kui-oracle pixel check,
//! F-398 scale invariance, theme isolation, and incremental==fresh oracle
//! tests for W1a-2c (text-bearing `Button` and `Toggle`).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::{ByPtr, Local};
use kui_core::input::{
    Button as Pointer, CursorIcon, Input, Key, Modifiers, NamedKey, Pending, Point, Stamp,
    Text as InputText,
};
use kui_core::layout::{Cross, EdgeInsets, Size, SizedBox};
use kui_core::node::{MountSpec, NodeFlags, NodeId, NodeKind, SegmentSpec};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, Config, Lease, MEASURE, PAINT, PLACE, PaintCx, Phases, Rd,
    StateId, TextConfig, lane,
};
use kui_core::visits::Visits;
use kui_oracle::{Item, OracleFrame, Scene};
use kui_records::{
    DashEntry, DeltaCapacity, DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, LineRec, Paint,
    Paint32, PaletteEntry, QuadRec, RowLocal, RowResolved, SlotRef, flags,
};
use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphRasterizer, RasterImage, StyleId, TextStyle,
};
use kui_types::Color;
use kui_widgets::feel::{Layout, Recipe};
use kui_widgets::theme::{CHROME_TOKENS, Srgb};
use kui_widgets::{
    Button, ButtonBody, Component, Feel, FeelId, Finish, Label, LabelBody, Lay, Palette, PaletteId,
    Part, Root, Scheme, SchemeId, State, Text, Theme, Themes, Toggle, ToggleBody, Token, Ui,
    Widget, WidgetProps,
};

const THEME: Theme = kui_widgets::probe::THEME;

const SLATE: Scheme = kui_widgets::probe::SCHEME
    .derive("controls slate")
    .with(Token::TextStrong, Srgb::hex(0xf5_f7_fa))
    .with(Token::Bg, Srgb::hex(0x16_1a_20));

const TEAL: Palette = kui_widgets::probe::PALETTE
    .derive("controls teal")
    .with(Token::Accent, Srgb::hex(0x00_aa_99));

static ALT_KEY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(4.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static ALT_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("controls alt")
    .part(Part::Key, &ALT_KEY);

static WIDE_KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 10.0,
        right: 20.0,
        bottom: 10.0,
        left: 20.0,
    },
    min: Size::new(40.0, 40.0),
};
static WIDE_KEY: Recipe = Recipe {
    layout: &WIDE_KEY_LAYOUT,
    ..*kui_widgets::probe::FEEL.recipe(Part::Key, Finish::Neutral)
};
static WIDE_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("controls wide")
    .part(Part::Key, &WIDE_KEY);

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

fn text_config() -> (Config, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    let cfg = Config {
        nodes: 256,
        rows: 64,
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

fn step_frame(phases: &mut Phases, delta: &mut FrameDelta, full: bool) -> (Visits, bool) {
    delta.reset();
    let before = phases.visits();
    let frame = phases.frame(full, delta);
    phases.rehover(Instant::now());
    (phases.visits().since(before), frame.shown)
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

fn lane_counts(v: Visits) -> [u64; 4] {
    [v.lane(BUILD), v.lane(MEASURE), v.lane(PLACE), v.lane(PAINT)]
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

fn key_input(named: NamedKey, pressed: bool) -> Input {
    Input::Key {
        key: Key::Named(named),
        scancode: None,
        pressed,
        repeat: false,
        modifiers: Modifiers::NONE,
        text: InputText::EMPTY,
        command: None,
        stamp: Stamp::at(Instant::now()),
    }
}

fn tab() -> [Input; 2] {
    [
        key_input(NamedKey::Tab, true),
        key_input(NamedKey::Tab, false),
    ]
}

fn bounds_of(phases: &Phases, node: NodeId) -> [f32; 4] {
    let nodes = phases.nodes();
    let [_, _, w, h] = phases.rect(node).expect("laid out");
    let (mut x, mut y) = (0.0, 0.0);
    let mut at = Some(node);
    while let Some(id) = at {
        let rect = phases.rect(id).expect("laid out");
        x += rect[0];
        y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    [x, y, x + w, y + h]
}

fn center_of(phases: &Phases, node: NodeId) -> Point {
    let [x0, y0, x1, y1] = bounds_of(phases, node);
    Point::new(0.5 * (x0 + x1), 0.5 * (y0 + y1))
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

#[derive(Default)]
struct SlotTracker {
    slots: BTreeMap<u32, (u8, GlyphKeyBits)>,
}

impl SlotTracker {
    fn apply(&mut self, delta: &FrameDelta) {
        if delta.flags.resets_slots() {
            self.slots.clear();
        }
        for assign in delta.slot_assignments() {
            self.slots
                .insert(assign.slot.index(), (assign.slot.generation(), assign.key));
        }
    }

    fn resolve(&self, slot: SlotRef) -> Option<GlyphKey> {
        let &(generation, bits) = self.slots.get(&slot.index())?;
        (generation == slot.generation() && generation != 0)
            .then(|| GlyphKey::from_bits(bits.words()).expect("valid glyph key"))
    }
}

fn assert_no_literal_records(delta: &FrameDelta) -> (usize, usize) {
    let mut quads_checked = 0;
    let mut glyphs_checked = 0;
    for seg in delta.segments() {
        for run in delta.runs_of(seg) {
            if let Some(qs) = delta.run_records::<QuadRec>(run) {
                for q in qs {
                    assert_eq!(
                        q.flags() & (flags::LIT0 | flags::LIT1 | flags::QUAD_AUX_LITERAL),
                        0,
                        "literal colour in QuadRec: {q:?}"
                    );
                    quads_checked += 1;
                }
            }
            if let Some(ls) = delta.run_records::<LineRec>(run) {
                for l in ls {
                    assert_eq!(
                        l.flags() & (flags::LIT0 | flags::LIT1),
                        0,
                        "literal colour in LineRec: {l:?}"
                    );
                }
            }
            if let Some(gs) = delta.run_records::<GlyphRec>(run) {
                for g in gs {
                    assert_eq!(
                        g.flags() & (flags::LIT0 | flags::LIT1),
                        0,
                        "literal colour in GlyphRec: {g:?}"
                    );
                    glyphs_checked += 1;
                }
            }
        }
    }
    (quads_checked, glyphs_checked)
}

fn srgb_of(token: Token) -> Srgb {
    let scheme = THEME.scheme();
    scheme
        .value(token)
        .unwrap_or_else(|| THEME.palette().block(&scheme)[token as usize - CHROME_TOKENS])
}

fn near(a: [u8; 4], b: [u8; 3], tol: u8) -> bool {
    (0..3).all(|i| a[i].abs_diff(b[i]) <= tol)
}

fn resolve_rows(writes: &[kui_records::RowWrite]) -> Vec<RowResolved> {
    let len = writes
        .iter()
        .map(|w| w.id.index() as usize + 1)
        .max()
        .unwrap_or(0);
    let mut local = vec![None; len];
    for w in writes {
        local[w.id.index() as usize] = Some(w.row);
    }
    let mut out: Vec<Option<RowResolved>> = vec![None; len];
    fn get(i: usize, local: &[Option<RowLocal>], out: &mut [Option<RowResolved>]) -> RowResolved {
        if let Some(done) = out[i] {
            return done;
        }
        let row = local[i].expect("row written");
        let affine = match row.parent() {
            None => row.affine,
            Some(parent) => {
                let outer = get(parent.get() as usize, local, out).affine;
                let inner = row.affine;
                let apply = |v: [f32; 2]| {
                    [
                        outer[0][0] * v[0] + outer[1][0] * v[1],
                        outer[0][1] * v[0] + outer[1][1] * v[1],
                    ]
                };
                let t = apply(inner[2]);
                [
                    apply(inner[0]),
                    apply(inner[1]),
                    [t[0] + outer[2][0], t[1] + outer[2][1]],
                ]
            }
        };
        let resolved = RowResolved::new(affine, 1.0, RowLocal::NO_CLIP, RowResolved::UNCLIPPED_BOX);
        out[i] = Some(resolved);
        resolved
    }
    (0..len)
        .map(|i| {
            if local[i].is_some() {
                get(i, &local, &mut out)
            } else {
                RowResolved::new(
                    [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]],
                    1.0,
                    RowLocal::NO_CLIP,
                    RowResolved::UNCLIPPED_BOX,
                )
            }
        })
        .collect()
}

fn rasterize_quads(phases: &mut Phases, width: f32, height: f32, scale: f32) -> OracleFrame {
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; 1 << 10];
    for w in delta.palette_writes() {
        let entries = delta.palette_entries(w);
        let first = w.first as usize;
        palette[first..first + entries.len()].copy_from_slice(entries);
    }
    let rows = resolve_rows(delta.rows());
    let mut segs: Vec<_> = delta.segments().iter().collect();
    segs.sort_by_key(|s| (s.layer as u8, s.order_key));
    let items: Vec<Item> = segs
        .into_iter()
        .flat_map(|s| delta.runs_of(s).iter())
        .filter_map(|r| delta.run_records::<QuadRec>(r))
        .flatten()
        .map(|&q| q.into())
        .collect();
    kui_oracle::render(
        &Scene {
            width: (width * scale).ceil() as u32,
            height: (height * scale).ceil() as u32,
            clear: PaletteEntry::from_color(THEME.layer_background()).rgba,
            palette: &palette,
            rows: &rows,
            dashes: &DashEntry::default_table(),
        },
        &items,
    )
}

kui_core::state! {
    struct ButtonTestState {
        text: Local<Text>,
        enabled: Local<bool>,
        clicks: Local<u32>,
    }
}

fn bump_button(cx: &mut ActionCx<'_>, st: StateId<ButtonTestState>, (): (), (): ()) {
    cx.update(st, |m, marks| m.clicks.edit(marks, |c| *c += 1));
}

#[derive(PartialEq)]
struct LabeledButtonScreen {
    st: Option<StateId<ButtonTestState>>,
    style: StyleId,
}

impl Component for LabeledButtonScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let text = ui.read(&m.text).share();
        let enabled = *ui.read(&m.enabled);
        let act = Action::new(st, (), bump_button);
        ui.build().column().gap(16.0).show(|ui| {
            ui.build()
                .row()
                .cross(Cross::Baseline)
                .gap(12.0)
                .show(|ui| {
                    ui.add(Button::new(act));
                    ui.add(Button::labeled(text, self.style, act).enabled(enabled));
                    ui.add(Label::text("OK", self.style));
                    ui.add(kui_widgets::Spacer::fixed(Size::new(10.0, 20.0)));
                });
            ui.add(Button::labeled("Submit", self.style, act).primary());
        });
    }
}

#[test]
fn labeled_button_measures_insets_baseline_paints_ink_press_shift_and_rebind_reserve() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 200, 2.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ButtonTestState {
            text: cx.local(Text::from("OK")),
            enabled: cx.local(true),
            clicks: cx.local(0),
        });
        (themes, st)
    };
    let look = themes.look();
    let mut phases = unrooted.root(themes.root(LabeledButtonScreen {
        st: Some(st),
        style,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let btns = nodes_of::<ButtonBody<Action<ButtonTestState, (), ()>>>(&phases);
    let lbls = nodes_of::<LabelBody<Text>>(&phases);
    let spacers = nodes_of::<kui_widgets::SpacerBody>(&phases);
    assert_eq!(btns.len(), 3);
    let (unlabeled, labeled, primary) = (btns[0], btns[1], btns[2]);

    let r_un = phases.rect(unlabeled).unwrap();
    let r_lbl = phases.rect(labeled).unwrap();
    let r_sib = phases.rect(lbls[0]).unwrap();
    let r_spc = phases.rect(spacers[0]).unwrap();
    let ok_w = phases
        .text_mut()
        .unwrap()
        .shape("OK", style, None, 2.0)
        .unwrap()
        .size()
        .width
        / 2.0;
    let insets = kui_widgets::probe::FEEL
        .recipe(Part::Key, Finish::Neutral)
        .layout
        .insets;
    assert_eq!(r_un[2], 30.0);
    assert!(
        (r_lbl[2] - (ok_w + insets.left + insets.right).max(30.0)).abs() <= 1.0,
        "labeled button width includes text + insets: r_lbl={r_lbl:?} ok_w={ok_w}"
    );
    // Baseline alignment: sibling Label aligns to labeled Button's declared
    // baseline (not bottom edge!), placing it strictly above the non-baseline
    // spacer's bottom-edge alignment.
    assert!(
        r_sib[1] > 0.0 && r_sib[1] + r_sib[3] < r_lbl[1] + r_lbl[3],
        "labeled button declared baseline: btn={r_lbl:?} sib={r_sib:?}"
    );
    assert_ne!(
        r_sib[1], r_spc[1],
        "baseline-aligned label differs from non-baseline spacer"
    );

    // Ink tokens: Neutral -> TextStrong, Primary -> AccentInk.
    let (_, g_neut) = segment_records(&delta, labeled);
    let (_, g_prim_idle) = segment_records(&delta, primary);
    assert_eq!(g_neut.len(), 2);
    assert_eq!(g_neut[0].color(), look.paint(Token::TextStrong).word());
    assert_eq!(g_prim_idle.len(), 6);
    assert_eq!(g_prim_idle[0].color(), look.paint(Token::AccentInk).word());

    // Pressing Primary dome shifts its label down by `RUBBER_DOME.press.dy` (+1.5 pt).
    let at_prim = center_of(&phases, primary);
    let (v, shown) = send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(at_prim), down(at_prim)],
    );
    assert!(shown);
    assert_eq!(
        lane_counts(v),
        [0, 0, 0, 1],
        "press only repaints the button"
    );
    let (_, g_prim_pressed) = segment_records(&delta, primary);
    let dy = g_prim_pressed[0].origin[1] - g_prim_idle[0].origin[1];
    assert!(
        (dy - 1.5).abs() <= 0.5,
        "primary press shifted label by +1.5pt, got dy={dy}"
    );
    send_inputs(&mut phases, &mut pending, &mut delta, &[up(at_prim)]);
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().clicks.get(&lease), 1);
    }

    // Disable labeled neutral button: ink flips to MutedDim.
    phases
        .lease()
        .update(st, |m, marks| m.enabled.set(marks, false));
    step_frame(&mut phases, &mut delta, false);
    let (_, g_dis) = segment_records(&delta, labeled);
    assert_eq!(g_dis[0].color(), look.paint(Token::MutedDim).word());

    // Unequal rebind from 2 chars ("OK") to 23 chars ("Confirm Execution Order"):
    // set_reserve grows chunk before Paint => over_reserve == 0, chunk_moves == 0!
    phases.lease().update(st, |m, marks| {
        m.enabled.set(marks, true);
        m.text.set(marks, Text::from("Confirm Execution Order"));
    });
    step_frame(&mut phases, &mut delta, false);
    let (_, g_long) = segment_records(&delta, labeled);
    // "Confirm Execution Order" shapes with an "fi" ligature in Inter (22 glyphs for 23 chars).
    assert!(
        g_long.len() >= 20,
        "expected >= 20 glyphs, got {}",
        g_long.len()
    );
    assert!(phases.rect(labeled).unwrap()[2] > r_lbl[2] + 60.0);
    let stats = phases.paint_stats();
    assert_eq!(stats.over_reserve, 0);
    assert_eq!(stats.chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

kui_core::state! {
    struct ToggleTestState {
        checked_a: Local<bool>,
        checked_b: Local<bool>,
        enabled_a: Local<bool>,
        label_a: Local<Text>,
        flips: Local<u32>,
    }
}

fn toggle_flip_a(cx: &mut ActionCx<'_>, st: StateId<ToggleTestState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        m.checked_a.edit(marks, |v| *v = !*v);
        m.flips.edit(marks, |n| *n += 1);
    });
}

fn toggle_flip_b(cx: &mut ActionCx<'_>, st: StateId<ToggleTestState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        m.checked_b.edit(marks, |v| *v = !*v);
        m.flips.edit(marks, |n| *n += 1);
    });
}

#[derive(PartialEq)]
struct ToggleScreen {
    st: Option<StateId<ToggleTestState>>,
    style: StyleId,
}

impl Component for ToggleScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let checked_a = *ui.read(&m.checked_a);
        let checked_b = *ui.read(&m.checked_b);
        let enabled_a = *ui.read(&m.enabled_a);
        let label_a = ui.read(&m.label_a).share();
        ui.build().column().gap(12.0).show(|ui| {
            ui.build()
                .row()
                .cross(Cross::Baseline)
                .gap(10.0)
                .show(|ui| {
                    ui.add(
                        Toggle::labeled(
                            checked_a,
                            label_a,
                            self.style,
                            Action::new(st, (), toggle_flip_a),
                        )
                        .enabled(enabled_a),
                    );
                    ui.add(Label::text("Auto", self.style));
                    ui.add(kui_widgets::Spacer::fixed(Size::new(10.0, 20.0)));
                });
            ui.add(Toggle::new(checked_b, Action::new(st, (), toggle_flip_b)).primary());
            ui.add(Toggle::labeled(true, "Prim", self.style, ()).primary());
        });
    }
}

fn assert_toggle_keyboard_and_disable(
    phases: &mut Phases,
    pending: &mut Pending,
    delta: &mut FrameDelta,
    st: StateId<ToggleTestState>,
    look: kui_widgets::Look,
    ta: NodeId,
    tb: NodeId,
) {
    let at_a = center_of(phases, ta);
    // Clicking ta already focused it; Space toggles checked_a back off.
    assert_eq!(phases.focused(), Some(ta));
    send_inputs(
        phases,
        pending,
        delta,
        &[
            key_input(NamedKey::Space, true),
            key_input(NamedKey::Space, false),
        ],
    );
    {
        let lease = phases.lease();
        assert!(!*lease.state(st).unwrap().checked_a.get(&lease));
    }
    // Tab moves keyboard focus to tb and shows the keyboard focus ring on tb.
    let (v_tab, _) = send_inputs(phases, pending, delta, &tab());
    assert_eq!(phases.focused(), Some(tb));
    assert_eq!(v_tab.lane(PAINT), 1);
    send_inputs(phases, pending, delta, &[key_input(NamedKey::Enter, true)]);
    {
        let lease = phases.lease();
        assert!(*lease.state(st).unwrap().checked_b.get(&lease));
    }

    // Disable ta while checked: Muted pip (distinct from unchecked MutedDim),
    // MutedDim ink, NotAllowed cursor, not focusable, clicks ignored.
    phases.lease().update(st, |m, marks| {
        m.checked_a.set(marks, true);
        m.enabled_a.set(marks, false);
    });
    step_frame(phases, delta, false);
    assert!(
        !phases
            .nodes()
            .node(ta)
            .unwrap()
            .flags()
            .contains(NodeFlags::FOCUSABLE)
    );
    let (q_dis_on, g_dis_on) = segment_records(delta, ta);
    assert_eq!(
        q_dis_on.last().unwrap().fill(),
        look.paint(Token::Muted).word()
    );
    assert_eq!(g_dis_on[0].color(), look.paint(Token::MutedDim).word());
    let flips_before = {
        let lease = phases.lease();
        *lease.state(st).unwrap().flips.get(&lease)
    };
    send_inputs(
        phases,
        pending,
        delta,
        &[move_to(at_a), down(at_a), up(at_a)],
    );
    assert_eq!(phases.take_cursor(), Some(CursorIcon::NotAllowed));
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().flips.get(&lease), flips_before);
    }

    // Disabled unchecked uses MutedDim pip, remaining visually distinct from disabled checked.
    phases.lease().update(st, |m, marks| {
        m.checked_a.set(marks, false);
    });
    step_frame(phases, delta, false);
    let (q_dis_off, g_dis_off) = segment_records(delta, ta);
    assert_eq!(
        q_dis_off.last().unwrap().fill(),
        look.paint(Token::MutedDim).word()
    );
    assert_eq!(g_dis_off[0].color(), look.paint(Token::MutedDim).word());
    assert_ne!(
        q_dis_on.last().unwrap().fill(),
        q_dis_off.last().unwrap().fill(),
        "disabled checked vs disabled unchecked pip must stay distinguishable"
    );

    // Unequal label rebind on Toggle updates reserve via set_reserve.
    phases.lease().update(st, |m, marks| {
        m.enabled_a.set(marks, true);
        m.label_a.set(marks, Text::from("Automatic Smart Routing"));
    });
    step_frame(phases, delta, false);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn toggle_latch_states_indicator_pip_ink_hover_outranking_and_keyboard_pointer() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(480, 240, 2.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| ToggleTestState {
            checked_a: cx.local(false),
            checked_b: cx.local(false),
            enabled_a: cx.local(true),
            label_a: cx.local(Text::from("Auto")),
            flips: cx.local(0),
        });
        (themes, st)
    };
    let look = themes.look();
    let mut phases = unrooted.root(themes.root(ToggleScreen {
        st: Some(st),
        style,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let action_toggles = nodes_of::<ToggleBody<Action<ToggleTestState, (), ()>>>(&phases);
    assert_eq!(action_toggles.len(), 2);
    let (ta, tb) = (action_toggles[0], action_toggles[1]);
    let tp = nodes_of::<ToggleBody<()>>(&phases)[0];
    let sib_lbl = nodes_of::<LabelBody<Text>>(&phases)[0];
    let sib_spc = nodes_of::<kui_widgets::SpacerBody>(&phases)[0];

    let r_ta = phases.rect(ta).unwrap();
    let r_sib = phases.rect(sib_lbl).unwrap();
    let r_spc = phases.rect(sib_spc).unwrap();
    assert!(r_sib[1] > 0.0 && r_sib[1] + r_sib[3] < r_ta[1] + r_ta[3]);
    assert_ne!(r_sib[1], r_spc[1]);
    let insets = kui_widgets::probe::FEEL
        .recipe(Part::Key, Finish::Neutral)
        .layout
        .insets;
    let auto_w = phases
        .text_mut()
        .unwrap()
        .shape("Auto", style, None, 2.0)
        .unwrap()
        .size()
        .width
        / 2.0;

    let (q_off, g_off) = segment_records(&delta, ta);
    let pip_rect = q_off.last().unwrap().rect;
    let pip_w = pip_rect[2] - pip_rect[0];
    let pip_h = pip_rect[3] - pip_rect[1];
    assert!(
        pip_w > 0.0 && (pip_w - pip_h).abs() < 1e-4,
        "square indicator pip"
    );
    assert!(
        g_off[0].origin[0] > pip_rect[2],
        "toggle label glyphs start strictly right of the pip"
    );
    assert!(
        r_ta[2] >= (insets.left + pip_w + auto_w + insets.right).max(30.0) - 1.0
            && r_ta[2] <= (insets.left + pip_w + 16.0 + auto_w + insets.right).max(30.0) + 1.0,
        "labeled toggle width includes insets + pip + gap + text: got {}",
        r_ta[2]
    );
    assert_eq!(
        q_off.last().unwrap().fill(),
        look.paint(Token::MutedDim).word()
    );
    assert_eq!(g_off[0].color(), look.paint(Token::TextStrong).word());

    let at_a = center_of(&phases, ta);
    let away = Point::new(450.0, 220.0);
    let (v_hov, _) = send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(at_a)]);
    assert_eq!(lane_counts(v_hov), [0, 0, 0, 1]);
    assert_eq!(
        phases
            .body::<ToggleBody<Action<ToggleTestState, (), ()>>>(ta)
            .unwrap()
            .state(true, false),
        State::Hover
    );
    send_inputs(&mut phases, &mut pending, &mut delta, &click(at_a));
    {
        let lease = phases.lease();
        assert!(*lease.state(st).unwrap().checked_a.get(&lease));
    }
    let (q_on, g_on) = segment_records(&delta, ta);
    assert_eq!(
        q_on.last().unwrap().fill(),
        look.paint(Token::Accent).word()
    );
    assert_eq!(g_on[0].color(), look.paint(Token::Accent).word());

    // Selected outranks hover: leaving and re-entering a checked Toggle runs 0 Paint!
    let (v_leave, _) = send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(away)]);
    assert_eq!(lane_counts(v_leave), [0, 0, 0, 0]);
    let (v_enter, _) = send_inputs(&mut phases, &mut pending, &mut delta, &[move_to(at_a)]);
    assert_eq!(lane_counts(v_enter), [0, 0, 0, 0]);
    assert_eq!(
        phases
            .body::<ToggleBody<Action<ToggleTestState, (), ()>>>(ta)
            .unwrap()
            .state(true, true),
        State::Selected
    );

    // Primary checked Toggle: pip uses AccentInk and shifts down by press.dy (+1.5pt).
    let full = replay_delta(&phases);
    let (q_prim, g_prim) = segment_records(&full, tp);
    assert_eq!(
        q_prim.last().unwrap().fill(),
        look.paint(Token::AccentInk).word()
    );
    let [_, py0, _, py1] = q_prim.last().unwrap().rect;
    let prim_rect = bounds_of(&phases, tp);
    // Toggle mounts as a segment root (`Part::Key.chassis()`), so quad rects are in local points.
    let expected_pip_cy = 0.5 * (prim_rect[3] - prim_rect[1]) + 1.5;
    assert!(((0.5 * (py0 + py1)) - expected_pip_cy).abs() <= 0.5);
    assert_eq!(g_prim[0].color(), look.paint(Token::AccentInk).word());

    assert_toggle_keyboard_and_disable(&mut phases, &mut pending, &mut delta, st, look, ta, tb);
}

kui_core::state! {
    struct BatchGuardState {
        one_shot_enabled: Local<bool>,
        one_shot_fired: Local<u32>,
        unguarded_fired: Local<u32>,
        toggle_flip_state: Local<bool>,
        toggle_flips: Local<u32>,
        toggle_latch_checked: Local<bool>,
        toggle_latch_fires: Local<u32>,
    }
}

/// One-shot reducer (w-design.md:326): checks state, disables on first click.
fn one_shot_click(cx: &mut ActionCx<'_>, st: StateId<BatchGuardState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        let mut active = false;
        m.one_shot_enabled.edit(marks, |enabled| {
            if *enabled {
                *enabled = false;
                active = true;
            }
        });
        if active {
            m.one_shot_fired.edit(marks, |n| *n += 1);
        }
    });
}

/// Positive control: unguarded reducer fires on every click in the batch.
fn unguarded_click(cx: &mut ActionCx<'_>, st: StateId<BatchGuardState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        m.unguarded_fired.edit(marks, |n| *n += 1);
    });
}

fn batch_flip(cx: &mut ActionCx<'_>, st: StateId<BatchGuardState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        m.toggle_flip_state.edit(marks, |v| *v = !*v);
        m.toggle_flips.edit(marks, |n| *n += 1);
    });
}

fn batch_latch_once(cx: &mut ActionCx<'_>, st: StateId<BatchGuardState>, (): (), (): ()) {
    cx.update(st, |m, marks| {
        let mut latched = false;
        m.toggle_latch_checked.edit(marks, |checked| {
            if !*checked {
                *checked = true;
                latched = true;
            }
        });
        if latched {
            m.toggle_latch_fires.edit(marks, |n| *n += 1);
        }
    });
}

#[derive(PartialEq)]
struct BatchGuardScreen {
    st: Option<StateId<BatchGuardState>>,
    style: StyleId,
}

impl Component for BatchGuardScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let one_shot_enabled = *ui.read(&m.one_shot_enabled);
        let flip_checked = *ui.read(&m.toggle_flip_state);
        let latch_checked = *ui.read(&m.toggle_latch_checked);
        ui.build().column().gap(10.0).show(|ui| {
            ui.add(
                Button::labeled("OneShot", self.style, Action::new(st, (), one_shot_click))
                    .enabled(one_shot_enabled),
            );
            ui.add(Button::labeled(
                "Open",
                self.style,
                Action::new(st, (), unguarded_click),
            ));
            ui.add(Toggle::labeled(
                flip_checked,
                "Flip",
                self.style,
                Action::new(st, (), batch_flip),
            ));
            ui.add(Toggle::labeled(
                latch_checked,
                "Latch",
                self.style,
                Action::new(st, (), batch_latch_once),
            ));
        });
    }
}

/// Stale props within one input batch (`w-design.md:326`): two clicks arrive
/// in one `dispatch` batch with no Build in between.
#[test]
fn two_clicks_in_one_batch_guard_against_stale_props() {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(320, 280, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let st = lease.insert_state(|cx| BatchGuardState {
            one_shot_enabled: cx.local(true),
            one_shot_fired: cx.local(0),
            unguarded_fired: cx.local(0),
            toggle_flip_state: cx.local(false),
            toggle_flips: cx.local(0),
            toggle_latch_checked: cx.local(false),
            toggle_latch_fires: cx.local(0),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(BatchGuardScreen {
        st: Some(st),
        style,
    }));

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);

    let btns = nodes_of::<ButtonBody<Action<BatchGuardState, (), ()>>>(&phases);
    let togs = nodes_of::<ToggleBody<Action<BatchGuardState, (), ()>>>(&phases);
    let (one_shot_btn, open_btn) = (btns[0], btns[1]);
    let (flip_tog, latch_tog) = (togs[0], togs[1]);

    // 1. Two clicks in one batch on one-shot Button: first disables it in state,
    // second sees disabled state and does nothing => fired == 1.
    let p1 = center_of(&phases, one_shot_btn);
    let [d1, u1] = click(p1);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(p1), d1, u1, d1, u1],
    );
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(*m.one_shot_fired.get(&lease), 1, "second click guarded");
        assert!(
            !*m.one_shot_enabled.get(&lease),
            "button disabled after batch"
        );
    }
    assert_eq!(phases.take_cursor(), Some(CursorIcon::NotAllowed));

    // 2. Positive control: unguarded Button in the same 2-click batch fires twice.
    let p2 = center_of(&phases, open_btn);
    let [d2, u2] = click(p2);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(p2), d2, u2, d2, u2],
    );
    {
        let lease = phases.lease();
        assert_eq!(*lease.state(st).unwrap().unguarded_fired.get(&lease), 2);
    }

    // 3. Toggle with state-reading flip reducer: 2 clicks in one batch flip
    // false -> true -> false (flips == 2, checked == false).
    let p3 = center_of(&phases, flip_tog);
    let [d3, u3] = click(p3);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(p3), d3, u3, d3, u3],
    );
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(*m.toggle_flips.get(&lease), 2);
        assert!(!*m.toggle_flip_state.get(&lease));
    }

    // 4. Toggle one-shot latch reducer: 2 clicks in one batch latch once.
    let p4 = center_of(&phases, latch_tog);
    let [d4, u4] = click(p4);
    send_inputs(
        &mut phases,
        &mut pending,
        &mut delta,
        &[move_to(p4), d4, u4, d4, u4],
    );
    {
        let lease = phases.lease();
        let m = lease.state(st).unwrap();
        assert_eq!(*m.toggle_latch_fires.get(&lease), 1);
        assert!(*m.toggle_latch_checked.get(&lease));
    }
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct AllControlsScreen(StyleId);

impl Component for AllControlsScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().column().gap(4.0).show(|ui| {
            for (i, &finish) in Finish::ALL.iter().enumerate() {
                let base = (i as u64) * 10;
                ui.add(Button::labeled("Btn", self.0, ()).finish(finish).key(base));
                ui.add(
                    Button::labeled("Dis", self.0, ())
                        .finish(finish)
                        .enabled(false)
                        .key(base + 1),
                );
                ui.add(
                    Toggle::labeled(false, "Off", self.0, ())
                        .finish(finish)
                        .key(base + 2),
                );
                ui.add(
                    Toggle::labeled(true, "On", self.0, ())
                        .finish(finish)
                        .key(base + 3),
                );
                ui.add(
                    Toggle::labeled(true, "Off", self.0, ())
                        .finish(finish)
                        .enabled(false)
                        .key(base + 4),
                );
            }
        });
    }
}

#[derive(PartialEq)]
struct PlantedLiteralControl(StyleId);

struct PlantedLiteralControlBody;

impl Body for PlantedLiteralControlBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut kui_core::phase::MeasureCx<'_>) -> Size {
        let style = rd.widget::<PlantedLiteralControl>().0;
        cx.text("Bad", style).size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let style = rd.widget::<PlantedLiteralControl>().0;
        cx.fill_rect([0.0, 0.0, 20.0, 20.0], Paint::Literal(Color::RED));
        cx.text_str(
            [0.0, 0.0],
            "Bad",
            style,
            kui_core::layout::Align2::LEFT_TOP,
            Paint::Literal(Color::WHITE),
        );
    }
}

impl Widget for PlantedLiteralControl {
    type Body = PlantedLiteralControlBody;

    fn spec(&self) -> MountSpec {
        MountSpec::new(NodeKind::new(9)).segment(SegmentSpec {
            overlay: false,
            root: false,
        })
    }

    fn make() -> PlantedLiteralControlBody {
        PlantedLiteralControlBody
    }
}

#[derive(PartialEq)]
struct PlantedScreen(StyleId);

impl Component for PlantedScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.add(PlantedLiteralControl(self.0));
    }
}

#[test]
fn labeled_controls_have_zero_literal_colours_plus_planted_control() {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(cfg, || {}, Root::new(AllControlsScreen(style)));
    phases.set_viewport(300, 900, 1.0);
    install_theme::<AllControlsScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    let mut pending = Pending::new();
    step_frame(&mut phases, &mut delta, true);
    // Focus the first button so FocusRing quads are also audited.
    send_inputs(&mut phases, &mut pending, &mut delta, &tab());

    let replay = replay_delta(&phases);
    let (quads, glyphs) = assert_no_literal_records(&replay);
    assert!(
        quads >= 30 && glyphs >= 50,
        "checked {quads} quads, {glyphs} glyphs"
    );

    // Positive control: planted literal quad+glyph fails the exact same gate.
    let (cfg2, style2) = text_config();
    let mut bad = Phases::new(cfg2, || {}, Root::new(PlantedScreen(style2)));
    bad.set_viewport(200, 100, 1.0);
    install_theme::<PlantedScreen>(&mut bad);
    step_frame(&mut bad, &mut delta, true);
    let bad_replay = replay_delta(&bad);
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        assert_no_literal_records(&bad_replay);
    }));
    assert!(caught.is_err(), "planted literal control must fail gate");
}

#[derive(PartialEq)]
struct PixelScreen(StyleId);

impl Component for PixelScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().padding(EdgeInsets::all(24.0)).show(|ui| {
            ui.build().column().gap(24.0).show(|ui| {
                ui.build()
                    .sized(SizedBox::fixed(Size::new(120.0, 36.0)))
                    .show(|ui| {
                        ui.add(Button::labeled("Key", self.0, ()));
                    });
                ui.build()
                    .sized(SizedBox::fixed(Size::new(120.0, 36.0)))
                    .show(|ui| {
                        ui.add(Button::labeled("Submit", self.0, ()).primary());
                    });
                ui.build()
                    .sized(SizedBox::fixed(Size::new(120.0, 36.0)))
                    .show(|ui| {
                        ui.add(Toggle::labeled(false, "Off", self.0, ()));
                    });
                ui.build()
                    .sized(SizedBox::fixed(Size::new(120.0, 36.0)))
                    .show(|ui| {
                        ui.add(Toggle::labeled(true, "On", self.0, ()));
                    });
            });
        });
    }
}

#[test]
fn labeled_controls_pixel_oracle_at_three_scales() {
    for scale in [1.0_f32, 1.5_f32, 2.0_f32] {
        let (cfg, style) = text_config();
        let mut phases = Phases::new(cfg, || {}, Root::new(PixelScreen(style)));
        phases.set_viewport((200.0 * scale) as u32, (280.0 * scale) as u32, scale);
        install_theme::<PixelScreen>(&mut phases);
        let mut delta = FrameDelta::with_capacity(CAP);
        step_frame(&mut phases, &mut delta, true);

        let frame = rasterize_quads(&mut phases, 200.0, 280.0, scale);
        let px = |pt: Point| {
            frame
                .image()
                .get_pixel((pt.x * scale).floor() as u32, (pt.y * scale).floor() as u32)
                .0
        };
        let btns = nodes_of::<ButtonBody<()>>(&phases);
        let togs = nodes_of::<ToggleBody<()>>(&phases);

        // Neutral Button face -> RaiseHi (probe), Primary dome face -> AccentHi.
        let p_neut = px(center_of(&phases, btns[0]));
        let p_prim = px(center_of(&phases, btns[1]));
        assert!(
            near(p_neut, srgb_of(Token::RaiseHi).rgb, 3),
            "scale={scale} neutral face {p_neut:?}"
        );
        assert!(
            near(p_prim, srgb_of(Token::AccentHi).rgb, 3),
            "scale={scale} primary face {p_prim:?}"
        );

        // Unchecked Toggle pip -> MutedDim; Checked Toggle pip -> Accent, face -> PressHi!
        let full = replay_delta(&phases);
        let pip_center = |id: NodeId| {
            let [bx0, by0, _, _] = bounds_of(&phases, id);
            let [x0, y0, x1, y1] = segment_records(&full, id).0.last().unwrap().rect;
            Point::new(bx0 + 0.5 * (x0 + x1), by0 + 0.5 * (y0 + y1))
        };
        let pip_off = pip_center(togs[0]);
        let pip_on = pip_center(togs[1]);
        let c_pip_off = px(pip_off);
        let c_pip_on = px(pip_on);
        let c_face_on = px(center_of(&phases, togs[1]));
        assert!(
            near(c_pip_off, srgb_of(Token::MutedDim).rgb, 4),
            "scale={scale} unchecked pip {c_pip_off:?}"
        );
        assert!(
            near(c_pip_on, srgb_of(Token::Accent).rgb, 4),
            "scale={scale} checked pip {c_pip_on:?}"
        );
        assert!(
            near(c_face_on, srgb_of(Token::PressHi).rgb, 3),
            "scale={scale} checked face {c_face_on:?}"
        );
    }
}

#[derive(Debug, PartialEq)]
struct ControlSnap {
    rect: [f32; 4],
    quads: Vec<QuadRec>,
    glyphs: Vec<([f32; 2], GlyphKey, Paint32)>,
}

fn build_scale_controls(scale: f32) -> (Phases, Vec<NodeId>) {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(cfg, || {}, Root::new(PixelScreen(style)));
    phases.set_viewport((200.0 * scale) as u32, (280.0 * scale) as u32, scale);
    install_theme::<PixelScreen>(&mut phases);
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    let mut nodes = nodes_of::<ButtonBody<()>>(&phases);
    nodes.extend(nodes_of::<ToggleBody<()>>(&phases));
    assert_eq!(nodes.len(), 4);
    (phases, nodes)
}

fn snap_controls(
    phases: &Phases,
    delta: &FrameDelta,
    tracker: &SlotTracker,
    nodes: &[NodeId],
) -> Vec<ControlSnap> {
    nodes
        .iter()
        .map(|&n| {
            let (quads, glyphs) = segment_records(delta, n);
            let resolved = glyphs
                .iter()
                .map(|g| {
                    (
                        g.origin,
                        tracker.resolve(g.slot).expect("slot resolves"),
                        g.color(),
                    )
                })
                .collect();
            ControlSnap {
                rect: phases.rect(n).unwrap(),
                quads,
                glyphs: resolved,
            }
        })
        .collect()
}

#[test]
fn f398_scale_invariance_two_to_one_to_two_on_labeled_button_and_toggle() {
    let (mut phases, nodes) = build_scale_controls(2.0);
    let mut tracker = SlotTracker::default();
    let r2 = replay_delta(&phases);
    tracker.apply(&r2);
    let initial_2x = snap_controls(&phases, &r2, &tracker, &nodes);
    assert!(
        initial_2x
            .iter()
            .flat_map(|s| &s.glyphs)
            .all(|(_, k, _)| k.font_size() == 28.0)
    );

    let mut delta = FrameDelta::with_capacity(CAP);
    phases.set_viewport(200, 280, 1.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    tracker.apply(&delta);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 1);
    let scaled_1x = snap_controls(&phases, &delta, &tracker, &nodes);

    let (fresh_1, fresh_nodes) = build_scale_controls(1.0);
    let fr = replay_delta(&fresh_1);
    let mut ft = SlotTracker::default();
    ft.apply(&fr);
    assert_eq!(scaled_1x, snap_controls(&fresh_1, &fr, &ft, &fresh_nodes));

    phases.set_viewport(400, 560, 2.0);
    let (_, shown) = step_frame(&mut phases, &mut delta, false);
    tracker.apply(&delta);
    assert!(shown);
    assert!(delta.flags.contains(DeltaFlags::SLOTS_RESET));
    assert_eq!(phases.slot_stats().unwrap().resets, 2);
    assert_eq!(
        snap_controls(&phases, &delta, &tracker, &nodes),
        initial_2x,
        "2x -> 1x -> 2x returns bit-exact"
    );
    assert_eq!(phases.recheck_paint(), []);
}

#[derive(PartialEq)]
struct SwitchScreen(StyleId);

impl Component for SwitchScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        ui.build().column().gap(8.0).show(|ui| {
            ui.add(Label::text("Static", self.0));
            ui.add(Button::labeled("Trade", self.0, ()));
            ui.add(Toggle::labeled(true, "Armed", self.0, ()));
        });
    }
}

#[test]
fn theme_scheme_palette_and_feel_switches_on_labeled_controls() {
    let (cfg, style) = text_config();
    let mut phases = Phases::new(cfg, || {}, Root::new(SwitchScreen(style)));
    phases.set_viewport(320, 240, 2.0);
    let (themes, slate, teal, alt, wide) = {
        let mut lease = phases.lease();
        let themes = THEME.install(&mut lease);
        assert!(Root::<SwitchScreen>::set_look(&mut lease, themes.look()));
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let wide = themes.add_feel(&mut lease, &WIDE_FEEL);
        (themes, slate, teal, alt, wide)
    };
    let mut delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut delta, true);

    // Scheme & palette switches: 0 lanes, palette writes only.
    themes.set_scheme(&mut phases.lease(), slate);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown && lane_counts(v) == [0, 0, 0, 0]);
    assert!(delta.segments().is_empty() && !delta.palette_writes().is_empty());

    themes.set_palette(&mut phases.lease(), teal);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown && lane_counts(v) == [0, 0, 0, 0]);
    assert!(delta.segments().is_empty() && !delta.palette_writes().is_empty());

    // Feel switch changing Part::Key recipe only (same layout): 0 Measure, 2 Paints (Button + Toggle, NOT Label!).
    themes.set_feel(&mut phases.lease(), alt);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(lane_counts(v), [0, 0, 0, 2]);

    // Feel switch changing Part::Key layout insets: re-measures and repaints Button + Toggle.
    themes.set_feel(&mut phases.lease(), wide);
    let (v, shown) = step_frame(&mut phases, &mut delta, false);
    assert!(shown);
    assert_eq!(v.lane(BUILD), 0);
    assert!(v.lane(MEASURE) >= 2 && v.lane(PAINT) == 2);
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

kui_core::state! {
    struct OracleState {
        btn_label: Local<Option<Text>>,
        btn_finish: Local<Finish>,
        btn_enabled: Local<bool>,
        tog_checked: Local<bool>,
        tog_label: Local<Option<Text>>,
        tog_finish: Local<Finish>,
        tog_enabled: Local<bool>,
    }
}

#[derive(PartialEq)]
struct OracleScreen {
    st: Option<StateId<OracleState>>,
    style: StyleId,
}

impl Component for OracleScreen {
    fn view_ui(&self, ui: &mut Ui<'_>) {
        let st = self.st.expect("attached");
        let m = ui.state(st);
        let btn_finish = *ui.read(&m.btn_finish);
        let btn_enabled = *ui.read(&m.btn_enabled);
        let tog_checked = *ui.read(&m.tog_checked);
        let tog_finish = *ui.read(&m.tog_finish);
        let tog_enabled = *ui.read(&m.tog_enabled);
        let btn = match ui.read(&m.btn_label) {
            Some(t) => Button::labeled(t.share(), self.style, ())
                .finish(btn_finish)
                .enabled(btn_enabled),
            None => Button::new(()).finish(btn_finish).enabled(btn_enabled),
        };
        let tog = match ui.read(&m.tog_label) {
            Some(t) => Toggle::labeled(tog_checked, t.share(), self.style, ())
                .finish(tog_finish)
                .enabled(tog_enabled),
            None => Toggle::new(tog_checked, ())
                .finish(tog_finish)
                .enabled(tog_enabled),
        };
        ui.build().column().gap(8.0).show(|ui| {
            ui.add(btn);
            ui.add(tog);
        });
    }
}

struct OracleSnap {
    btn_label: Option<Text>,
    btn_finish: Finish,
    btn_enabled: bool,
    tog_checked: bool,
    tog_label: Option<Text>,
    tog_finish: Finish,
    tog_enabled: bool,
    scheme_slate: bool,
    palette_teal: bool,
    feel_alt: bool,
    scale: f32,
}

type SemGlyph = ([f32; 2], GlyphKey, Paint32, u32);
type SemRun = ([f32; 4], Vec<QuadRec>, Vec<SemGlyph>);
type SemReplay = (
    Vec<(u64, u8, u32, Vec<SemRun>)>,
    Vec<(u32, RowLocal)>,
    Vec<(u32, Vec<PaletteEntry>)>,
);

fn semantic_replay(phases: &Phases) -> SemReplay {
    let delta = replay_delta(phases);
    let mut tracker = SlotTracker::default();
    tracker.apply(&delta);
    let mut segs: Vec<_> = delta.segments().iter().collect();
    segs.sort_by_key(|s| (s.layer as u8, s.order_key));
    let segments = segs
        .into_iter()
        .map(|s| {
            let runs = delta
                .runs_of(s)
                .iter()
                .map(|r| {
                    let qs = delta.run_records::<QuadRec>(r).unwrap_or(&[]).to_vec();
                    let gs = delta
                        .run_records::<GlyphRec>(r)
                        .unwrap_or(&[])
                        .iter()
                        .map(|g| {
                            (
                                g.origin,
                                tracker.resolve(g.slot).expect("slot"),
                                g.color(),
                                g.flags(),
                            )
                        })
                        .collect();
                    (r.bounds, qs, gs)
                })
                .collect();
            (s.order_key, s.layer as u8, s.root_row.get(), runs)
        })
        .collect();
    let rows = delta.rows().iter().map(|w| (w.id.index(), w.row)).collect();
    let palette = delta
        .palette_writes()
        .iter()
        .map(|w| (w.first, delta.palette_entries(w).to_vec()))
        .collect();
    (segments, rows, palette)
}

fn build_oracle(
    snap: &OracleSnap,
) -> (
    Phases,
    StateId<OracleState>,
    Themes,
    SchemeId,
    PaletteId,
    FeelId,
) {
    let (cfg, style) = text_config();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(
        (360.0 * snap.scale) as u32,
        (200.0 * snap.scale) as u32,
        snap.scale,
    );
    let (st, themes, slate, teal, alt) = {
        let mut lease = unrooted.lease();
        let themes = THEME.install(&mut lease);
        let slate = themes.add_scheme(&mut lease, SLATE);
        let teal = themes.add_palette(&mut lease, TEAL);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        apply_oracle_theme(&mut lease, snap, themes, slate, teal, alt);
        let st = lease.insert_state(|cx| OracleState {
            btn_label: cx.local(snap.btn_label.as_ref().map(Text::share)),
            btn_finish: cx.local(snap.btn_finish),
            btn_enabled: cx.local(snap.btn_enabled),
            tog_checked: cx.local(snap.tog_checked),
            tog_label: cx.local(snap.tog_label.as_ref().map(Text::share)),
            tog_finish: cx.local(snap.tog_finish),
            tog_enabled: cx.local(snap.tog_enabled),
        });
        (st, themes, slate, teal, alt)
    };
    let mut phases = unrooted.root(themes.root(OracleScreen {
        st: Some(st),
        style,
    }));
    let mut delta = FrameDelta::with_capacity(CAP);
    phases.frame(true, &mut delta);
    (phases, st, themes, slate, teal, alt)
}

fn apply_oracle_theme(
    lease: &mut Lease<'_>,
    snap: &OracleSnap,
    themes: Themes,
    slate: SchemeId,
    teal: PaletteId,
    alt: FeelId,
) {
    themes.set_scheme(
        lease,
        if snap.scheme_slate {
            slate
        } else {
            SchemeId::INSTALLED
        },
    );
    themes.set_palette(
        lease,
        if snap.palette_teal {
            teal
        } else {
            PaletteId::INSTALLED
        },
    );
    themes.set_feel(
        lease,
        if snap.feel_alt {
            alt
        } else {
            FeelId::INSTALLED
        },
    );
}

#[test]
fn incremental_equals_fresh_oracle_across_button_toggle_and_theme_switches() {
    let mut snap = OracleSnap {
        btn_label: None,
        btn_finish: Finish::Neutral,
        btn_enabled: true,
        tog_checked: false,
        tog_label: None,
        tog_finish: Finish::Neutral,
        tog_enabled: true,
        scheme_slate: false,
        palette_teal: false,
        feel_alt: false,
        scale: 2.0,
    };
    let (mut inc, st, themes, slate, teal, alt) = build_oracle(&snap);
    let mut delta = FrameDelta::with_capacity(CAP);
    let shared_lbl = ByPtr::new(Arc::<str>::from("Execute Limit Order"));

    type EditStep = (&'static str, Box<dyn Fn(&mut OracleSnap)>);
    let steps: Vec<EditStep> = vec![
        (
            "add button label",
            Box::new(|s| s.btn_label = Some(Text::from("OK"))),
        ),
        (
            "rebind longer shared button label",
            Box::new(move |s| s.btn_label = Some(Text::from(shared_lbl.share()))),
        ),
        (
            "button primary",
            Box::new(|s| s.btn_finish = Finish::Primary),
        ),
        ("button disabled", Box::new(|s| s.btn_enabled = false)),
        ("toggle checked", Box::new(|s| s.tog_checked = true)),
        (
            "toggle labeled",
            Box::new(|s| s.tog_label = Some(Text::from("Auto-Route"))),
        ),
        (
            "toggle primary",
            Box::new(|s| s.tog_finish = Finish::Primary),
        ),
        ("toggle disabled", Box::new(|s| s.tog_enabled = false)),
        (
            "toggle re-enabled unchecked",
            Box::new(|s| {
                s.tog_enabled = true;
                s.tog_checked = false;
            }),
        ),
        (
            "scheme+palette+feel switch",
            Box::new(|s| {
                s.scheme_slate = true;
                s.palette_teal = true;
                s.feel_alt = true;
            }),
        ),
        ("scale 2->1", Box::new(|s| s.scale = 1.0)),
        ("scale 1->2", Box::new(|s| s.scale = 2.0)),
    ];

    for (name, edit) in steps {
        edit(&mut snap);
        inc.set_viewport(
            (360.0 * snap.scale) as u32,
            (200.0 * snap.scale) as u32,
            snap.scale,
        );
        {
            let mut lease = inc.lease();
            apply_oracle_theme(&mut lease, &snap, themes, slate, teal, alt);
            lease.update(st, |m, marks| {
                m.btn_label
                    .set(marks, snap.btn_label.as_ref().map(Text::share));
                m.btn_finish.set(marks, snap.btn_finish);
                m.btn_enabled.set(marks, snap.btn_enabled);
                m.tog_checked.set(marks, snap.tog_checked);
                m.tog_label
                    .set(marks, snap.tog_label.as_ref().map(Text::share));
                m.tog_finish.set(marks, snap.tog_finish);
                m.tog_enabled.set(marks, snap.tog_enabled);
            });
        }
        step_frame(&mut inc, &mut delta, false);
        assert_eq!(inc.recheck_paint(), [], "recheck at {name}");
        assert_eq!(inc.paint_stats().over_reserve, 0, "over_reserve at {name}");
        assert_eq!(inc.paint_stats().chunk_moves, 0, "chunk_moves at {name}");

        let (fresh, ..) = build_oracle(&snap);
        assert_eq!(
            semantic_replay(&inc),
            semantic_replay(&fresh),
            "incremental != fresh at '{name}'"
        );
    }
}

fn check_control_glyph_ink(
    glyphs: &[GlyphRec],
    tracker: &SlotTracker,
    min_x: f32,
    max_x: f32,
    scale: f32,
) -> Vec<GlyphKey> {
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();
    let mut faces = library().raster_faces();
    let mut keys = Vec::with_capacity(glyphs.len());
    for g in glyphs {
        let key = tracker.resolve(g.slot).expect("resolved slot");
        keys.push(key);
        if !faces.rasterize(key, &mut raster, &mut img).expect("face") {
            continue;
        }
        let ([bx, _], [w, h]) = (img.offset(), img.size().map(|v| v as i32));
        if w == 0 || h == 0 {
            continue;
        }
        let left = g.origin[0] + bx as f32 / scale;
        let right = g.origin[0] + (bx + w) as f32 / scale;
        assert!(
            left >= min_x - 1.0,
            "scale={scale}: glyph left {left} intruded before content start {min_x}"
        );
        assert!(
            right <= max_x + 1.0,
            "scale={scale}: glyph right {right} overflowed content end {max_x}"
        );
    }
    keys
}

fn assert_narrow_controls_at_scale(scale: f32) {
    const LONG: &str = "Automatic Smart Routing Venue";
    const NARROW_W: f32 = 104.0;
    const WIDE_W: f32 = 340.0;

    #[derive(PartialEq)]
    struct NarrowControlsScreen(StyleId);

    impl Component for NarrowControlsScreen {
        fn view_ui(&self, ui: &mut Ui<'_>) {
            ui.build().column().gap(8.0).show(|ui| {
                ui.build().sized(SizedBox::width(NARROW_W)).show(|ui| {
                    ui.add(Button::labeled(LONG, self.0, ()));
                });
                ui.build().sized(SizedBox::width(WIDE_W)).show(|ui| {
                    ui.add(Button::labeled(LONG, self.0, ()));
                });
                ui.build().sized(SizedBox::width(NARROW_W)).show(|ui| {
                    ui.add(Toggle::labeled(true, LONG, self.0, ()));
                });
                ui.build().sized(SizedBox::width(WIDE_W)).show(|ui| {
                    ui.add(Toggle::labeled(true, LONG, self.0, ()));
                });
            });
        }
    }

    let insets = kui_widgets::probe::FEEL
        .recipe(Part::Key, Finish::Neutral)
        .layout
        .insets;
    let (cfg, style) = text_config();
    let mut phases = Phases::new(cfg, || {}, Root::new(NarrowControlsScreen(style)));
    phases.set_viewport((400.0 * scale) as u32, (240.0 * scale) as u32, scale);
    install_theme::<NarrowControlsScreen>(&mut phases);

    let mut delta = FrameDelta::with_capacity(CAP);
    let mut tracker = SlotTracker::default();
    step_frame(&mut phases, &mut delta, true);
    tracker.apply(&delta);

    // Measure and Paint must pass identical content max_width so Paint hits
    // Measure's shape cache entry (4 controls -> exactly 4 shape calls, 0 extra on repaint).
    let shapes_first = phases.text().unwrap().shape_invocations();
    assert_eq!(shapes_first, 4, "scale={scale}: cache hit symmetry");
    let mut repaint_delta = FrameDelta::with_capacity(CAP);
    step_frame(&mut phases, &mut repaint_delta, true);
    assert_eq!(phases.text().unwrap().shape_invocations(), shapes_first);

    let dot_id = phases
        .text_mut()
        .unwrap()
        .shape(".", style, None, scale)
        .unwrap()
        .displayed_runs()[0]
        .located()
        .next()
        .unwrap()
        .0
        .glyph_id();

    let btns = nodes_of::<ButtonBody<()>>(&phases);
    let togs = nodes_of::<ToggleBody<()>>(&phases);
    assert_eq!((btns.len(), togs.len()), (2, 2));

    let btn_box = bounds_of(&phases, btns[0]);
    let tog_box = bounds_of(&phases, togs[0]);
    assert!((btn_box[2] - btn_box[0] - NARROW_W).abs() <= 0.5);
    assert!((tog_box[2] - tog_box[0] - NARROW_W).abs() <= 0.5);

    let (_, narrow_btn_glyphs) = segment_records(&delta, btns[0]);
    let (_, wide_btn_glyphs) = segment_records(&delta, btns[1]);
    let (narrow_tog_quads, narrow_tog_glyphs) = segment_records(&delta, togs[0]);
    let (wide_tog_quads, wide_tog_glyphs) = segment_records(&delta, togs[1]);

    let narrow_btn_keys = check_control_glyph_ink(
        &narrow_btn_glyphs,
        &tracker,
        btn_box[0] + insets.left,
        btn_box[2] - insets.right,
        scale,
    );
    let wide_btn_keys = check_control_glyph_ink(
        &wide_btn_glyphs,
        &tracker,
        bounds_of(&phases, btns[1])[0] + insets.left,
        bounds_of(&phases, btns[1])[2] - insets.right,
        scale,
    );
    let pip = narrow_tog_quads.last().unwrap().rect;
    let narrow_tog_keys = check_control_glyph_ink(
        &narrow_tog_glyphs,
        &tracker,
        pip[2],
        tog_box[2] - insets.right,
        scale,
    );
    let pip_wide = wide_tog_quads.last().unwrap().rect;
    let wide_tog_keys = check_control_glyph_ink(
        &wide_tog_glyphs,
        &tracker,
        pip_wide[2],
        bounds_of(&phases, togs[1])[2] - insets.right,
        scale,
    );

    let ends_with_dots = |ks: &[GlyphKey]| {
        ks.len() >= 3 && ks[ks.len() - 3..].iter().all(|k| k.glyph_id() == dot_id)
    };
    assert!(narrow_btn_keys.len() < wide_btn_keys.len() && ends_with_dots(&narrow_btn_keys));
    assert!(!ends_with_dots(&wide_btn_keys));
    assert!(narrow_tog_keys.len() < wide_tog_keys.len() && ends_with_dots(&narrow_tog_keys));
    assert!(narrow_tog_keys.len() <= narrow_btn_keys.len());
    assert!(!ends_with_dots(&wide_tog_keys));
    assert_eq!(phases.paint_stats().over_reserve, 0);
    assert_eq!(phases.paint_stats().chunk_moves, 0);
    assert_eq!(phases.recheck_paint(), []);
}

#[test]
fn narrow_button_and_toggle_labels_ellipsize_inside_content_insets_vs_wide_control() {
    for scale in [1.0_f32, 2.0] {
        assert_narrow_controls_at_scale(scale);
    }
}
