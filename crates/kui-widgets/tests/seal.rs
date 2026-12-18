//! Verification tests for `WT-seal`:
//! - `Look::sealed(&'static Feel)` (`const fn`, `size_of::<Look>() <= 16`):
//!   sealed subtrees resolve recipes, layouts, and scrollbar metrics with zero
//!   scope cell reads and receive zero visits across global and scoped feel
//!   switches (while working across Button, Surface, Scroll, Divider, Label,
//!   and TextField).
//! - Per-instance `Button::recipe(&'static Recipe)`: inheritance chain step 1
//!   (instance > subtree > app), zero visits on feel switches, dynamic swap
//!   matching fresh, cap enforcement, and `Look::BARE` rejection.
//! - Mode-following fixed chrome blocks (`Themes::fixed_chrome_pair`): rewrite
//!   only when `Scheme::is_dark()` flips (`0` lanes, `0` segment writes),
//!   leaving same-polarity switches untouched.
//! - `Mute` bitflags on `Look` & `Ui`: bit algebra, cumulative propagation
//!   through `Themed<W>`, drop/unwind restoration, and `incremental == fresh`.

use std::sync::{Arc, OnceLock};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{Button as PointerButton, Input, Modifiers, Pending, Stamp};
use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::node::{
    CatalogId, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use kui_core::phase::{
    BUILD, Body, Config, MEASURE, PAINT, PLACE, PROPS, Phases, Rd, StateId, TextConfig, lane,
};
use kui_core::state;
use kui_core::visits::Visits;
use kui_records::{DeltaCapacity, FrameDelta, KindId, PaletteEntry, QuadRec};
use kui_text::{DeclaredStyles, FontLibrary, StyleId, TextOverflow, TextStyle};
use kui_widgets::feel::Corners;
use kui_widgets::feel::{
    Feel, Fill, Finish, Layer, Layout, Part, Recipe, STATES, ScrollMetrics, StateLook,
};
use kui_widgets::probe;
use kui_widgets::theme::{APP_SLOTS, CHROME_TOKENS, ChromeBlock, Scheme, Srgb, Token};
use kui_widgets::{
    Button, ButtonBody, Component, Divider, Elevation, FeelId, FieldState, Label, Look, Mute, Root,
    SchemeId, ScrollBarBody, ScrollState, SurfaceBody, TextField, TextFieldBody, Themed, Ui,
    Widget,
};

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 128 << 10,
    segments: 128,
    runs: 256,
    edits: 128,
    ids: 256,
};

fn font_library() -> Arc<FontLibrary> {
    static LIB: OnceLock<Arc<FontLibrary>> = OnceLock::new();
    Arc::clone(LIB.get_or_init(|| Arc::new(kui_text::testing::plex_sans())))
}

fn text_cfg() -> (Config, StyleId) {
    let mut declared = DeclaredStyles::new();
    let style = declared.declare(
        &TextStyle::default()
            .font_size(14.0)
            .max_lines(1)
            .overflow(TextOverflow::Visible),
    );
    let cfg = Config {
        nodes: 256,
        rows: 64,
        ..Config::default()
    }
    .with_text(TextConfig::new(font_library(), declared));
    (cfg, style)
}

const fn light_scheme(name: &'static str, bg: u32) -> Scheme {
    probe::SCHEME
        .derive(name)
        .with_dark(false)
        .with(Token::Bg, Srgb::hex(bg))
}

static SEALED_KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::symmetric(18.0, 9.0),
    min: Size::new(54.0, 38.0),
};
static SEALED_KEY: Recipe = Recipe {
    radius: Corners::all(3.0),
    layout: &SEALED_KEY_LAYOUT,
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static SEALED_RAISED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(16.0),
    min: Size::ZERO,
};
static SEALED_RAISED: Recipe = Recipe {
    radius: Corners::all(5.0),
    layout: &SEALED_RAISED_LAYOUT,
    ..*probe::FEEL.recipe(Part::RAISED, Finish::Neutral)
};
static SEALED_BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(11.0),
    min: Size::ZERO,
};
static SEALED_BAY: Recipe = Recipe {
    radius: Corners::all(4.0),
    layout: &SEALED_BAY_LAYOUT,
    ..*probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral)
};
static SEALED_FEEL: Feel = probe::FEEL
    .derive("SealedKit")
    .part(Part::KEY, &SEALED_KEY)
    .part(Part::SUNKEN, &SEALED_BAY)
    .part(Part::RAISED, &SEALED_RAISED)
    .with_scroll_metrics(ScrollMetrics {
        thickness: 10.0,
        inset: 3.0,
        min_thumb: 28.0,
    });

static ALT_KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::symmetric(20.0, 10.0),
    min: Size::new(62.0, 44.0),
};
static ALT_KEY: Recipe = Recipe {
    radius: Corners::all(6.0),
    layout: &ALT_KEY_LAYOUT,
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static ALT_RAISED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(14.0),
    min: Size::ZERO,
};
static ALT_RAISED: Recipe = Recipe {
    radius: Corners::all(7.0),
    layout: &ALT_RAISED_LAYOUT,
    ..*probe::FEEL.recipe(Part::RAISED, Finish::Neutral)
};
static ALT_FEEL: Feel = probe::FEEL
    .derive("AltWide")
    .part(Part::KEY, &ALT_KEY)
    .part(Part::RAISED, &ALT_RAISED);

static INST_KEY_LAYOUT_A: Layout = Layout {
    insets: EdgeInsets::symmetric(22.0, 11.0),
    min: Size::new(72.0, 42.0),
};
static INST_KEY_A: Recipe = Recipe {
    radius: Corners::all(1.5),
    layout: &INST_KEY_LAYOUT_A,
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static INST_KEY_LAYOUT_B: Layout = Layout {
    insets: EdgeInsets::symmetric(14.0, 7.0),
    min: Size::new(48.0, 34.0),
};
static INST_KEY_B: Recipe = Recipe {
    radius: Corners::all(15.0),
    layout: &INST_KEY_LAYOUT_B,
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};

static OVER_LAYERS: [Layer; 6] = [Layer::Face(Fill::Flat(Token::RaiseHi)); 6];
static OVER_KEY: Recipe = Recipe {
    states: [StateLook {
        border: Token::Clear,
        ink: Token::TextStrong,
        layers: &OVER_LAYERS,
    }; STATES],
    ..*probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static OVER_FEEL: Feel = probe::FEEL
    .derive("OverCap")
    .with(Part::KEY, Finish::Neutral, &OVER_KEY);

const SEALED_CONST_LOOK: Look = Look::sealed(&SEALED_FEEL);

fn quads_for(phases: &Phases, node: NodeId) -> Vec<QuadRec> {
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.replay(&mut delta);
    let Some(seg) = delta
        .segments()
        .iter()
        .find(|w| w.id.index() == node.index())
    else {
        return Vec::new();
    };
    delta
        .runs_of(seg)
        .iter()
        .filter(|run| run.kind == KindId::Quad)
        .filter_map(|run| delta.run_records::<QuadRec>(run))
        .flatten()
        .copied()
        .collect()
}

fn window_rect(phases: &Phases, target: NodeId) -> [f32; 4] {
    fn walk(phases: &Phases, id: NodeId, origin: [f32; 2], target: NodeId) -> Option<[f32; 4]> {
        let [rx, ry, rw, rh] = phases.rect(id).unwrap_or([0.0; 4]);
        let x0 = origin[0] + rx;
        let y0 = origin[1] + ry;
        if id == target {
            return Some([x0, y0, x0 + rw, y0 + rh]);
        }
        let [ox, oy] = phases.child_offset(id);
        if let Some(children) = phases.nodes().children(id) {
            for c in children {
                if let Some(found) = walk(phases, c, [x0 + ox, y0 + oy], target) {
                    return Some(found);
                }
            }
        }
        None
    }
    walk(phases, phases.root(), [0.0, 0.0], target).expect("target node present")
}

fn nodes_of<B: Body>(phases: &Phases) -> Vec<NodeId> {
    let mut out = Vec::new();
    let mut stack = vec![phases.root()];
    while let Some(id) = stack.pop() {
        if phases.body::<B>(id).is_some() {
            out.push(id);
        }
        if let Some(children) = phases.nodes().children(id) {
            let mut cs: Vec<NodeId> = children.into_iter().collect();
            cs.reverse();
            stack.extend(cs);
        }
    }
    out
}

#[test]
fn look_is_compact_and_sealed_works_in_const() {
    #[cfg(not(debug_assertions))]
    assert_eq!(
        std::mem::size_of::<Look>(),
        16,
        "release Look size must be exactly 16 bytes"
    );
    #[cfg(debug_assertions)]
    assert!(
        std::mem::size_of::<Look>() <= 24,
        "debug Look size {} > 24 (Handle carries debug tag)",
        std::mem::size_of::<Look>()
    );
    assert!(SEALED_CONST_LOOK.is_sealed());
    assert!(!Look::BARE.is_sealed());
    assert_eq!(SEALED_CONST_LOOK.muted(), Mute::NONE);
    assert_eq!(SEALED_CONST_LOOK.chrome(), ChromeBlock::AMBIENT);

    let muted = SEALED_CONST_LOOK.mute(Mute::EFFECTS).mute(Mute::MOTION);
    assert_eq!(muted.muted(), Mute::EFFECTS | Mute::MOTION);
    assert_ne!(muted, SEALED_CONST_LOOK);
    assert_eq!(SEALED_CONST_LOOK, Look::sealed(&SEALED_FEEL));
    assert_ne!(SEALED_CONST_LOOK, Look::sealed(&ALT_FEEL));

    // Scope mutators cleanly reject sealed looks as no-ops.
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let (themes, alt) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        (themes, alt)
    };
    assert!(!themes.set_scope_feel(&mut unrooted.lease(), SEALED_CONST_LOOK, Some(alt)));
    assert!(!themes.remove_scope(&mut unrooted.lease(), SEALED_CONST_LOOK));
}

#[test]
#[should_panic(expected = "cap")]
fn sealed_over_cap_feel_panics() {
    let _ = Look::sealed(&OVER_FEEL);
}

#[test]
#[should_panic(expected = "cap")]
fn button_recipe_over_cap_panics() {
    let _ = Button::new(()).recipe(&OVER_KEY);
}

#[test]
#[should_panic(expected = "no theme")]
fn button_pinned_recipe_under_bare_look_panics() {
    #[derive(PartialEq)]
    struct BarePinned;

    impl Component for BarePinned {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Button::new(()).recipe(&INST_KEY_A));
        }
    }

    let mut phases = Phases::new(Config::default(), || {}, Root::new(BarePinned));
    phases.set_viewport(200, 100, 1.0);
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
}

#[derive(PartialEq)]
struct SealedAndLiveScreen {
    scope: Look,
    scroll_live: StateId<ScrollState>,
    scroll_sealed: StateId<ScrollState>,
    field_sealed: StateId<FieldState>,
    style: StyleId,
}

impl Component for SealedAndLiveScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(8.0).show(|ui| {
            // Sealed subtree placed first so live layout growth below never
            // shifts its (x, y) coordinates. Exercises every themed widget family.
            ui.look(SEALED_CONST_LOOK, |ui| {
                ui.surface(Elevation::Raised).show(|ui| {
                    ui.column().gap(4.0).show(|ui| {
                        ui.add(Button::new(()));
                        ui.add(Divider::horizontal());
                        ui.add(Label::text("Sealed", self.style));
                        ui.add(TextField::new(self.field_sealed, self.style).width(120.0));
                    });
                });
                ui.sized(SizedBox::fixed(Size::new(120.0, 60.0)))
                    .show(|ui| {
                        ui.scroll(self.scroll_sealed).scrollbar(true).show(|ui| {
                            ui.sized(SizedBox::fixed(Size::new(100.0, 200.0)))
                                .show(|_| {});
                        });
                    });
            });
            // Live window-scoped widgets (`scroll_live` above `surf_live` so
            // `surf_live`'s height growth does not shift `ScrollFrame`'s non-root origin).
            ui.sized(SizedBox::fixed(Size::new(120.0, 60.0)))
                .show(|ui| {
                    ui.scroll(self.scroll_live).scrollbar(true).show(|ui| {
                        ui.sized(SizedBox::fixed(Size::new(100.0, 200.0)))
                            .show(|_| {});
                    });
                });
            ui.surface(Elevation::Raised).show(|ui| {
                ui.add(Button::new(()));
            });
            // Separately scoped subtree.
            ui.look(self.scope, |ui| {
                ui.add(Button::new(()));
            });
        });
    }
}

fn focus_node_by_click(phases: &mut Phases, id: NodeId, delta: &mut FrameDelta) {
    let now = Instant::now();
    let stamp = Stamp {
        os: now,
        received: now,
    };
    let mut pending = Pending::new();
    let frect = window_rect(phases, id);
    pending.push(Input::Down {
        at: kui_core::input::Point::new(0.5 * (frect[0] + frect[2]), 0.5 * (frect[1] + frect[3])),
        button: PointerButton::Primary,
        modifiers: Modifiers::NONE,
        stamp,
    });
    phases.dispatch(&mut pending, now);
    assert_eq!(
        phases.focused(),
        Some(id),
        "positive control: pointer down hit and focused the sealed TextField"
    );
    phases.frame(false, delta);
    delta.reset();
}

fn assert_pure_window_zero_visits_on_feel_switch<C: Component>(
    component: C,
    label: &str,
    delta: &mut FrameDelta,
) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 200, 1.0);
    let (themes, alt) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        (themes, alt)
    };
    let mut phases = unrooted.root(themes.root(component));
    phases.frame(true, delta);
    delta.reset();
    assert!(themes.set_feel(&mut phases.lease(), alt));
    let before = phases.visits();
    phases.frame(false, delta);
    let zero = phases.visits().since(before);
    delta.reset();
    assert_eq!(
        [
            zero.lane(BUILD),
            zero.lane(MEASURE),
            zero.lane(PLACE),
            zero.lane(PAINT),
            zero.lane(PROPS),
        ],
        [0, 0, 0, 0, 0],
        "{label} must receive 0 visits in every lane on window feel switch: {zero:?}"
    );
}

#[test]
fn sealed_subtree_receives_zero_visits_on_window_and_scope_feel_switches() {
    let (cfg, style) = text_cfg();
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(400, 500, 1.0);
    let (themes, scope, alt, scroll_live, scroll_sealed, field_sealed) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        let scope = themes.add_scope(&mut lease, None);
        let scroll_live = lease.insert_state(ScrollState::new);
        let scroll_sealed = lease.insert_state(ScrollState::new);
        let field_sealed = lease.insert_state(|cx| FieldState::with_text(cx, "ok"));
        (themes, scope, alt, scroll_live, scroll_sealed, field_sealed)
    };
    let mut phases = unrooted.root(themes.root(SealedAndLiveScreen {
        scope,
        scroll_live,
        scroll_sealed,
        field_sealed,
        style,
    }));

    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();

    let buttons = nodes_of::<ButtonBody<()>>(&phases);
    assert_eq!(buttons.len(), 3, "sealed, live, scoped buttons");
    let (btn_sealed, btn_live, btn_scoped) = (buttons[0], buttons[1], buttons[2]);
    let surfaces = nodes_of::<SurfaceBody>(&phases);
    assert_eq!(surfaces.len(), 2, "sealed and live surfaces");
    let (surf_sealed, surf_live) = (surfaces[0], surfaces[1]);
    let bars = nodes_of::<ScrollBarBody>(&phases);
    assert_eq!(bars.len(), 2, "sealed and live scrollbars");
    let fields = nodes_of::<TextFieldBody<StateId<FieldState>>>(&phases);
    assert_eq!(fields.len(), 1);

    // Sealed widgets took SEALED_FEEL's geometry & recipes on initial frame.
    let sealed_btn_rect = phases.rect(btn_sealed).expect("sealed btn rect");
    assert_eq!((sealed_btn_rect[2], sealed_btn_rect[3]), (54.0, 38.0));
    let sealed_btn_quads_before = quads_for(&phases, btn_sealed);
    assert_eq!(
        sealed_btn_quads_before.last().expect("face").radii_f32(),
        [3.0; 4]
    );
    let sealed_surf_quads_before = quads_for(&phases, surf_sealed);
    assert_eq!(
        sealed_surf_quads_before.last().expect("face").radii_f32(),
        [5.0; 4]
    );
    let sealed_bar_quads_before = quads_for(&phases, bars[0]);
    let bar_w = sealed_bar_quads_before[0].rect[2] - sealed_bar_quads_before[0].rect[0];
    assert!(
        (bar_w - 10.0).abs() < 1e-3,
        "sealed scrollbar uses SEALED_FEEL thickness 10.0 (got {bar_w})"
    );

    // Interaction on a sealed TextField focuses it and exercises `feel_untracked` (`bay_insets`).
    focus_node_by_click(&mut phases, fields[0], &mut delta);

    // Switch window feel to ALT_FEEL: live & scoped re-paint (3 Paint), sealed gets ZERO visits.
    assert!(themes.set_feel(&mut phases.lease(), alt));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(before);
    delta.reset();

    assert_eq!(
        quads_for(&phases, btn_live)
            .last()
            .expect("face")
            .radii_f32(),
        [6.0; 4]
    );
    assert_eq!(
        quads_for(&phases, btn_scoped)
            .last()
            .expect("face")
            .radii_f32(),
        [6.0; 4]
    );
    assert_eq!(
        quads_for(&phases, surf_live)
            .last()
            .expect("face")
            .radii_f32(),
        [7.0; 4]
    );
    assert_eq!(
        visits.lane(PAINT),
        3,
        "only live surface, live button, and scoped button paint (0 sealed): {visits:?}"
    );
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(PROPS), 0);
    assert_eq!(
        phases.rect(btn_sealed).expect("sealed btn rect"),
        sealed_btn_rect
    );
    assert_eq!(quads_for(&phases, btn_sealed), sealed_btn_quads_before);
    assert_eq!(quads_for(&phases, surf_sealed), sealed_surf_quads_before);
    assert_eq!(quads_for(&phases, bars[0]), sealed_bar_quads_before);

    // Scoped feel switch on `scope`: marks ONLY btn_scoped (1 Paint), 0 sealed visits.
    assert!(themes.set_scope_feel(&mut phases.lease(), scope, Some(FeelId::INSTALLED)));
    let before = phases.visits();
    phases.frame(false, &mut delta);
    let visits = phases.visits().since(before);
    delta.reset();
    assert_eq!(
        visits.lane(PAINT),
        1,
        "only scoped button paints: {visits:?}"
    );
    assert_eq!(visits.lane(BUILD), 0);
    assert_eq!(visits.lane(PROPS), 0);
    assert_eq!(quads_for(&phases, btn_sealed), sealed_btn_quads_before);

    // Pure-sealed window control: switching window feel visits literally ZERO nodes in every lane.
    #[derive(PartialEq)]
    struct OnlySealed;
    impl Component for OnlySealed {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.look(SEALED_CONST_LOOK, |ui| {
                ui.surface(Elevation::Raised).show(|ui| {
                    ui.add(Button::new(()));
                });
            });
        }
    }
    assert_pure_window_zero_visits_on_feel_switch(OnlySealed, "pure-sealed subtree", &mut delta);
}

state! {
    struct PinModel {
        pin: Local<Option<u8>>,
    }
}

#[derive(PartialEq)]
struct PinScreen {
    st: StateId<PinModel>,
}

impl Component for PinScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let pin = *ui.read(&ui.state(self.st).pin);
        let apply_pin = |btn: Button<()>| match pin {
            Some(0) => btn.recipe(&INST_KEY_A),
            Some(_) => btn.recipe(&INST_KEY_B),
            None => btn,
        };
        ui.column().gap(6.0).show(|ui| {
            // 0: per-instance pinned button in ambient scope (instance > app)
            ui.add(apply_pin(Button::new(())));
            // 1: subtree-sealed button (subtree > app)
            // 2: per-instance pinned button inside sealed subtree (instance > subtree > app)
            ui.look(SEALED_CONST_LOOK, |ui| {
                ui.add(Button::new(()));
                ui.add(apply_pin(Button::new(())));
            });
            // 3: ambient button placed last so its layout growth under ALT_FEEL
            // never shifts the pinned/sealed siblings above it.
            ui.add(Button::new(()));
        });
    }
}

fn make_pin_window(
    pin: Option<u8>,
    use_alt: bool,
) -> (Phases, kui_widgets::Themes, FeelId, StateId<PinModel>) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(300, 300, 1.0);
    let (themes, alt, st) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let alt = themes.add_feel(&mut lease, &ALT_FEEL);
        if use_alt {
            assert!(themes.set_feel(&mut lease, alt));
        }
        let st = lease.insert_state(|cx| PinModel { pin: cx.local(pin) });
        (themes, alt, st)
    };
    let mut phases = unrooted.root(themes.root(PinScreen { st }));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    (phases, themes, alt, st)
}

#[test]
fn button_recipe_overrides_app_and_subtree_feel_with_zero_switch_visits() {
    let (mut live, themes, alt, st) = make_pin_window(Some(0), false);
    let btns = nodes_of::<ButtonBody<()>>(&live);
    assert_eq!(btns.len(), 4);

    // Check inheritance chain step 1 (instance > subtree > app):
    assert_eq!(
        quads_for(&live, btns[3]).last().unwrap().radii_f32(),
        [10.0; 4],
        "app feel"
    );
    assert_eq!(
        quads_for(&live, btns[0]).last().unwrap().radii_f32(),
        [1.5; 4],
        "instance > app"
    );
    let r0 = live.rect(btns[0]).unwrap();
    assert_eq!(
        (r0[2], r0[3]),
        (72.0, 42.0),
        "instance layout overrides app"
    );
    assert_eq!(
        quads_for(&live, btns[1]).last().unwrap().radii_f32(),
        [3.0; 4],
        "subtree > app"
    );
    assert_eq!(
        quads_for(&live, btns[2]).last().unwrap().radii_f32(),
        [1.5; 4],
        "instance > subtree"
    );
    let r2 = live.rect(btns[2]).unwrap();
    assert_eq!(
        (r2[2], r2[3]),
        (72.0, 42.0),
        "instance layout overrides sealed subtree"
    );

    // Switch window feel to ALT_FEEL: ONLY btns[3] paints; btns[0..3] get ZERO visits.
    let mut delta = FrameDelta::with_capacity(DELTA);
    let before_pinned_quads = quads_for(&live, btns[0]);
    assert!(themes.set_feel(&mut live.lease(), alt));
    let before = live.visits();
    live.frame(false, &mut delta);
    let visits = live.visits().since(before);
    delta.reset();
    assert_eq!(
        visits.lane(PAINT),
        1,
        "only unpinned ambient button paints: {visits:?}"
    );
    assert_eq!(
        quads_for(&live, btns[3]).last().unwrap().radii_f32(),
        [6.0; 4]
    );
    assert_eq!(quads_for(&live, btns[0]), before_pinned_quads);

    // Pure-pinned window control: 0 visits in EVERY lane on window feel switch.
    #[derive(PartialEq)]
    struct OnlyPinned;
    impl Component for OnlyPinned {
        fn view(&self, ui: &mut Ui<'_>) {
            ui.add(Button::new(()).recipe(&INST_KEY_A));
        }
    }
    assert_pure_window_zero_visits_on_feel_switch(OnlyPinned, "pinned button alone", &mut delta);

    // Dynamic swap of pinned recipe (`Some(0)` -> `Some(1)` -> `None`) matches fresh window.
    for next_pin in [Some(1), None, Some(0)] {
        live.lease()
            .update(st, |m, marks| m.pin.set(marks, next_pin));
        live.frame(false, &mut delta);
        delta.reset();
        let (fresh, _, _, _) = make_pin_window(next_pin, true);
        let fresh_btns = nodes_of::<ButtonBody<()>>(&fresh);
        for i in 0..4 {
            assert_eq!(
                live.rect(btns[i]),
                fresh.rect(fresh_btns[i]),
                "pin={next_pin:?} btn {i}"
            );
            assert_eq!(
                quads_for(&live, btns[i]),
                quads_for(&fresh, fresh_btns[i]),
                "pin={next_pin:?} button {i} quads match fresh"
            );
        }
    }
}

#[derive(PartialEq)]
struct PairScreen {
    pair_block: ChromeBlock,
    pinned_block: ChromeBlock,
}

impl Component for PairScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let base = ui.current_look();
        ui.column().gap(4.0).show(|ui| {
            ui.add(Button::new(()));
            ui.look(base.with_chrome(self.pair_block), |ui| {
                ui.add(Button::new(()));
            });
            ui.look(base.with_chrome(self.pinned_block), |ui| {
                ui.add(Button::new(()));
            });
        });
    }
}

const DARK_2_SCHEME: Scheme = probe::SCHEME
    .derive("dark2")
    .with(Token::Bg, Srgb::hex(0x1c_20_26));
const LIGHT_1_SCHEME: Scheme = light_scheme("light1", 0xf2_f4_f7);
const LIGHT_2_SCHEME: Scheme = light_scheme("light2", 0xe5_e8_ed);
const PAIR_DARK_SCHEME: Scheme = probe::SCHEME
    .derive("pair-dark")
    .with(Token::Bg, Srgb::hex(0x0d_0f_14));
const PAIR_LIGHT_SCHEME: Scheme = light_scheme("pair-light", 0xfb_fc_fe);
const PINNED_DARK_SCHEME: Scheme = probe::SCHEME
    .derive("pinned-dark")
    .with(Token::Bg, Srgb::hex(0x08_09_0b));

fn apply_palette(palette: &mut [PaletteEntry], delta: &FrameDelta) {
    for w in delta.palette_writes() {
        let entries = delta.palette_entries(w);
        let first = w.first as usize;
        palette[first..first + entries.len()].copy_from_slice(entries);
    }
}

fn block_slice(palette: &[PaletteEntry], block: ChromeBlock) -> &[PaletteEntry] {
    let base = usize::from(block.base());
    &palette[base..base + CHROME_TOKENS]
}

fn touches_block(delta: &FrameDelta, block: ChromeBlock) -> bool {
    let b0 = usize::from(block.base());
    let b1 = b0 + CHROME_TOKENS;
    delta.palette_writes().iter().any(|w| {
        let w0 = w.first as usize;
        let w1 = w0 + w.count as usize;
        w0 < b1 && b0 < w1
    })
}

fn switch_scheme_zero_lanes(
    phases: &mut Phases,
    themes: kui_widgets::Themes,
    scheme: SchemeId,
    palette: &mut [PaletteEntry],
    delta: &mut FrameDelta,
) {
    assert!(themes.set_scheme(&mut phases.lease(), scheme));
    let before = phases.visits();
    phases.frame(false, delta);
    let visits = phases.visits().since(before);
    assert_eq!(visits.nodes_visited(), 0, "scheme switch visits 0 lanes");
    assert!(
        delta.segments().is_empty(),
        "scheme switch writes 0 segments"
    );
    apply_palette(palette, delta);
}

fn assert_unregistered_pair_rejected() {
    let mut unreg_unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let extra_scheme = {
        let mut lease = unreg_unrooted.lease();
        let t = probe::THEME.install(&mut lease);
        let _ = t.add_scheme(&mut lease, DARK_2_SCHEME);
        let _ = t.add_scheme(&mut lease, LIGHT_1_SCHEME);
        t.add_scheme(&mut lease, LIGHT_2_SCHEME)
    };
    let mut fresh_unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let fresh_themes = probe::THEME.install(&mut fresh_unrooted.lease());
    assert!(
        fresh_themes
            .fixed_chrome_pair(
                &mut fresh_unrooted.lease(),
                SchemeId::INSTALLED,
                extra_scheme
            )
            .is_none(),
        "unregistered light scheme id must return None"
    );
    assert!(
        fresh_themes
            .fixed_chrome_pair(
                &mut fresh_unrooted.lease(),
                extra_scheme,
                SchemeId::INSTALLED
            )
            .is_none(),
        "unregistered dark scheme id must return None"
    );
}

struct PairFixture {
    phases: Phases,
    themes: kui_widgets::Themes,
    dark2: SchemeId,
    light1: SchemeId,
    light2: SchemeId,
    pair_block: ChromeBlock,
    pinned_block: ChromeBlock,
    palette: Vec<PaletteEntry>,
    delta: FrameDelta,
}

fn setup_pair_fixture() -> PairFixture {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(300, 300, 1.0);
    let (themes, dark2, light1, light2, pair_block, pinned_block) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let dark2 = themes.add_scheme(&mut lease, DARK_2_SCHEME);
        let light1 = themes.add_scheme(&mut lease, LIGHT_1_SCHEME);
        let light2 = themes.add_scheme(&mut lease, LIGHT_2_SCHEME);
        let pair_dark = themes.add_scheme(&mut lease, PAIR_DARK_SCHEME);
        let pair_light = themes.add_scheme(&mut lease, PAIR_LIGHT_SCHEME);
        let pinned_dark = themes.add_scheme(&mut lease, PINNED_DARK_SCHEME);

        let pair_block = themes
            .fixed_chrome_pair(&mut lease, pair_dark, pair_light)
            .expect("mode-following pair block");
        let pinned_block = themes
            .fixed_chrome(&mut lease, pinned_dark)
            .expect("pinned dark block");
        assert_ne!(pair_block, pinned_block);
        assert_eq!(
            themes.fixed_chrome_pair(&mut lease, pair_dark, pair_light),
            Some(pair_block)
        );
        assert_eq!(
            themes.fixed_chrome_pair(&mut lease, pinned_dark, pinned_dark),
            Some(pinned_block)
        );
        (themes, dark2, light1, light2, pair_block, pinned_block)
    };
    let mut phases = unrooted.root(themes.root(PairScreen {
        pair_block,
        pinned_block,
    }));
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; usize::from(APP_SLOTS)];
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    apply_palette(&mut palette, &delta);
    delta.reset();
    PairFixture {
        phases,
        themes,
        dark2,
        light1,
        light2,
        pair_block,
        pinned_block,
        palette,
        delta,
    }
}

#[test]
fn fixed_chrome_pair_flips_only_on_dark_light_polarity_change_with_zero_lanes() {
    assert!(DARK_2_SCHEME.is_dark());
    assert!(!LIGHT_1_SCHEME.is_dark());

    let PairFixture {
        mut phases,
        themes,
        dark2,
        light1,
        light2,
        pair_block,
        pinned_block,
        mut palette,
        mut delta,
    } = setup_pair_fixture();

    // Initially dark: pair holds PAIR_DARK, pinned holds PINNED_DARK.
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_DARK_SCHEME.entries()
    );
    assert_eq!(
        block_slice(&palette, pinned_block),
        PINNED_DARK_SCHEME.entries()
    );

    // 1. dark1 -> dark2 (polarity unchanged): pair block NOT rewritten, 0 lanes.
    switch_scheme_zero_lanes(&mut phases, themes, dark2, &mut palette, &mut delta);
    assert!(
        !touches_block(&delta, pair_block),
        "dark1 -> dark2 must NOT rewrite pair"
    );
    assert!(!touches_block(&delta, pinned_block));
    delta.reset();
    assert_eq!(
        block_slice(&palette, ChromeBlock::AMBIENT),
        DARK_2_SCHEME.entries()
    );
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_DARK_SCHEME.entries()
    );

    // 2. dark2 -> light1 (polarity flips true -> false): pair flips to PAIR_LIGHT.
    switch_scheme_zero_lanes(&mut phases, themes, light1, &mut palette, &mut delta);
    assert!(
        touches_block(&delta, pair_block),
        "dark -> light must rewrite pair"
    );
    assert!(
        !touches_block(&delta, pinned_block),
        "pinned fixed_chrome never rewrites"
    );
    delta.reset();
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_LIGHT_SCHEME.entries()
    );
    assert_eq!(
        block_slice(&palette, pinned_block),
        PINNED_DARK_SCHEME.entries()
    );

    // 3. light1 -> light2 (polarity stays false): pair block NOT rewritten.
    switch_scheme_zero_lanes(&mut phases, themes, light2, &mut palette, &mut delta);
    assert!(
        !touches_block(&delta, pair_block),
        "light1 -> light2 must NOT rewrite pair"
    );
    delta.reset();
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_LIGHT_SCHEME.entries()
    );

    // 4. Registering a new pair while light initializes directly to its light scheme.
    let late_pair_block = themes
        .fixed_chrome_pair(&mut phases.lease(), dark2, light1)
        .expect("second pair block");
    phases.frame(false, &mut delta);
    apply_palette(&mut palette, &delta);
    delta.reset();
    assert_eq!(
        block_slice(&palette, late_pair_block),
        LIGHT_1_SCHEME.entries()
    );

    // 5. light2 -> dark1 (polarity flips false -> true): both pairs flip back to dark.
    switch_scheme_zero_lanes(
        &mut phases,
        themes,
        SchemeId::INSTALLED,
        &mut palette,
        &mut delta,
    );
    assert!(touches_block(&delta, pair_block));
    assert!(touches_block(&delta, late_pair_block));
    delta.reset();
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_DARK_SCHEME.entries()
    );
    assert_eq!(
        block_slice(&palette, late_pair_block),
        DARK_2_SCHEME.entries()
    );
    assert_eq!(
        block_slice(&palette, pinned_block),
        PINNED_DARK_SCHEME.entries()
    );

    assert_unregistered_pair_rejected();
}

#[derive(Clone, Copy, PartialEq)]
struct MuteProbe(u8);

struct MuteProbeBody {
    seen_look: Look,
}

impl Widget for MuteProbe {
    type Body = MuteProbeBody;

    fn spec(&self) -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE.records(KindId::Quad, 1),
            ..MountSpec::new(NodeKind::of(CatalogId::TEST, 200)).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> MuteProbeBody {
        MuteProbeBody {
            seen_look: Look::BARE,
        }
    }
}

impl Body for MuteProbeBody {
    fn measure(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut kui_core::phase::MeasureCx<'_>,
    ) -> Size {
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut kui_core::phase::PaintCx<'_>) {
        self.seen_look = rd.props::<Themed<MuteProbe>>().look;
    }
}

state! {
    struct MuteModel {
        outer_mute: Local<Mute>,
        seal_inner: Local<bool>,
        unmute_inner: Local<bool>,
    }
}

#[derive(PartialEq)]
struct MuteScreen(StateId<MuteModel>);

impl Component for MuteScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let m = ui.state(self.0);
        let outer_mute = *ui.read(&m.outer_mute);
        let seal_inner = *ui.read(&m.seal_inner);
        let unmute_inner = *ui.read(&m.unmute_inner);
        ui.column().show(|ui| {
            // 0: outer unmuted
            ui.add(MuteProbe(0));
            // 1 & 2: cumulative mute via ui.look + ui.mute; ui.look preserves enclosing
            // mutes on plain SEALED_CONST_LOOK unless .unmuted() opts out (WT-seal R5).
            ui.look(ui.current_look().mute(outer_mute), |ui| {
                ui.add(MuteProbe(1));
                ui.mute(Mute::AMBIENT, |ui| {
                    let look = match (seal_inner, unmute_inner) {
                        (true, false) => SEALED_CONST_LOOK,
                        (true, true) => SEALED_CONST_LOOK.unmuted().mute(Mute::MOTION),
                        (false, true) => ui.current_look().unmuted(),
                        (false, false) => ui.current_look(),
                    };
                    ui.look(look, |ui| {
                        ui.add(MuteProbe(2));
                    });
                });
            });
            // 3: sibling after closure returns to outer look (Mute::NONE)
            ui.add(MuteProbe(3));
        });
    }
}

fn make_mute_window(
    outer_mute: Mute,
    seal_inner: bool,
    unmute_inner: bool,
) -> (Phases, StateId<MuteModel>) {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 200, 1.0);
    let (themes, st) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let st = lease.insert_state(|cx| MuteModel {
            outer_mute: cx.local(outer_mute),
            seal_inner: cx.local(seal_inner),
            unmute_inner: cx.local(unmute_inner),
        });
        (themes, st)
    };
    let mut phases = unrooted.root(themes.root(MuteScreen(st)));
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    (phases, st)
}

fn read_mutes(phases: &Phases) -> Vec<(Mute, bool)> {
    nodes_of::<MuteProbeBody>(phases)
        .into_iter()
        .map(|id| {
            let look = phases.body::<MuteProbeBody>(id).unwrap().seen_look;
            (look.muted(), look.is_sealed())
        })
        .collect()
}

#[test]
fn mute_flags_accumulate_propagate_through_themed_and_match_fresh() {
    // Bit algebra checks.
    assert!(Mute::NONE.is_empty());
    assert_eq!(Mute::NONE.bits(), 0);
    assert!(!Mute::EFFECTS.is_empty());
    assert_eq!(Mute::EFFECTS | Mute::AMBIENT | Mute::MOTION, Mute::ALL);
    let mut m = Mute::EFFECTS;
    m |= Mute::MOTION;
    assert!(m.contains(Mute::EFFECTS));
    assert!(m.contains(Mute::MOTION));
    assert!(!m.contains(Mute::AMBIENT));
    assert!(m.intersects(Mute::ALL));
    assert!(!m.intersects(Mute::AMBIENT));

    let (mut live, st) = make_mute_window(Mute::EFFECTS, false, false);
    assert_eq!(
        read_mutes(&live),
        vec![
            (Mute::NONE, false),
            (Mute::EFFECTS, false),
            (Mute::EFFECTS | Mute::AMBIENT, false),
            (Mute::NONE, false),
        ]
    );

    // Mutate incrementally through mute + seal + unmuted combinations and compare against fresh.
    let mut delta = FrameDelta::with_capacity(DELTA);
    for (outer_mute, seal_inner, unmute_inner, expected_inner_mute) in [
        (
            Mute::EFFECTS | Mute::MOTION,
            true,
            false,
            Mute::EFFECTS | Mute::AMBIENT | Mute::MOTION,
        ),
        (Mute::EFFECTS, true, true, Mute::MOTION),
        (Mute::EFFECTS, false, true, Mute::NONE),
        (Mute::NONE, true, false, Mute::AMBIENT),
        (Mute::ALL, false, false, Mute::ALL),
        (Mute::MOTION, false, false, Mute::MOTION | Mute::AMBIENT),
    ] {
        live.lease().update(st, |m, marks| {
            m.outer_mute.set(marks, outer_mute);
            m.seal_inner.set(marks, seal_inner);
            m.unmute_inner.set(marks, unmute_inner);
        });
        live.frame(false, &mut delta);
        delta.reset();
        let got = read_mutes(&live);
        assert_eq!(
            got[2],
            (expected_inner_mute, seal_inner),
            "inner mute mismatch for outer={outer_mute:?}, seal={seal_inner}, unmute={unmute_inner}"
        );
        let (fresh, _) = make_mute_window(outer_mute, seal_inner, unmute_inner);
        assert_eq!(
            got,
            read_mutes(&fresh),
            "incremental == fresh for outer_mute={outer_mute:?}, seal_inner={seal_inner}, unmute={unmute_inner}"
        );
    }

    // Verify `Look::with_scope_of` preserves blocks and mute bits across source swaps.
    let base = Look::BARE.mute(Mute::EFFECTS);
    let sealed_with_mute = base.with_scope_of(SEALED_CONST_LOOK);
    assert!(sealed_with_mute.is_sealed());
    assert_eq!(sealed_with_mute.muted(), Mute::EFFECTS);
}

/// Fixed chrome pairs fill the room from the first one's block to
/// `APP_SLOTS`, nine of them (115 + 9 x 97 = 988 <= 1,024 < 1,085), then
/// are refused; a pair asked for again gives its block, full or not.
#[test]
fn fixed_chrome_pair_respects_slot_capacity_and_deduplicates() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    let mut lease = unrooted.lease();
    let themes = probe::THEME.install(&mut lease);
    let d1 = themes.add_scheme(&mut lease, DARK_2_SCHEME);
    let d2 = themes.add_scheme(&mut lease, PAIR_DARK_SCHEME);
    let d3 = themes.add_scheme(&mut lease, PINNED_DARK_SCHEME);
    let d4 = themes.add_scheme(
        &mut lease,
        probe::SCHEME
            .derive("dark4")
            .with(Token::Bg, Srgb::hex(0x0c_0e_12)),
    );
    let d5 = themes.add_scheme(
        &mut lease,
        probe::SCHEME
            .derive("dark5")
            .with(Token::Bg, Srgb::hex(0x09_0b_0e)),
    );
    let l1 = themes.add_scheme(&mut lease, LIGHT_1_SCHEME);
    let l2 = themes.add_scheme(&mut lease, LIGHT_2_SCHEME);
    let l3 = themes.add_scheme(&mut lease, PAIR_LIGHT_SCHEME);
    let pairs: Vec<_> = [d1, d2, d3, d4, d5]
        .into_iter()
        .flat_map(|dark| [l1, l2, l3].map(|light| (dark, light)))
        .collect();

    let first = themes
        .fixed_chrome_pair(&mut lease, pairs[0].0, pairs[0].1)
        .expect("pair 1");
    let fit = (usize::from(APP_SLOTS) - usize::from(first.base())) / CHROME_TOKENS;
    assert_eq!(fit, 9, "nine chrome blocks fit below APP_SLOTS");
    let mut made = vec![first];
    for (k, &(dark, light)) in pairs.iter().enumerate().take(fit).skip(1) {
        let block = themes.fixed_chrome_pair(&mut lease, dark, light);
        made.push(block.unwrap_or_else(|| panic!("pair {}", k + 1)));
    }
    let (dark, light) = pairs[fit];
    assert!(
        themes.fixed_chrome_pair(&mut lease, dark, light).is_none(),
        "pair {} exceeds APP_SLOTS",
        fit + 1
    );
    // Existing pairs still deduplicate to their allocated blocks even when full.
    for (k, &(dark, light)) in pairs.iter().take(fit).enumerate() {
        assert_eq!(
            themes.fixed_chrome_pair(&mut lease, dark, light),
            Some(made[k]),
            "pair {}",
            k + 1
        );
    }
}

#[test]
fn palette_switch_leaves_chrome_pair_untouched() {
    let PairFixture {
        mut phases,
        themes,
        pair_block,
        pinned_block,
        mut palette,
        mut delta,
        ..
    } = setup_pair_fixture();

    let alt_pal = probe::PALETTE
        .derive("alt-pal")
        .with(Token::Accent, Srgb::hex(0x00_aa_88));
    let alt_id = themes.add_palette(&mut phases.lease(), alt_pal);
    let before = phases.visits();
    assert!(themes.set_palette(&mut phases.lease(), alt_id));
    assert!(phases.frame(false, &mut delta).shown);
    assert_eq!(phases.visits().since(before), Visits::default());
    assert!(
        !touches_block(&delta, pair_block),
        "palette switch must leave chrome pair untouched"
    );
    assert!(
        !touches_block(&delta, pinned_block),
        "palette switch must leave pinned chrome untouched"
    );
    apply_palette(&mut palette, &delta);
    assert_eq!(
        block_slice(&palette, pair_block),
        PAIR_DARK_SCHEME.entries()
    );
}

fn accent_slice(
    palette: &[PaletteEntry],
    block: kui_widgets::theme::AccentBlock,
) -> &[PaletteEntry] {
    let base = usize::from(block.base());
    &palette[base..base + kui_widgets::theme::ACCENT_TOKENS]
}

fn touches_accent(delta: &FrameDelta, block: kui_widgets::theme::AccentBlock) -> bool {
    let base = u32::from(block.base());
    let end = base + kui_widgets::theme::ACCENT_TOKENS as u32;
    delta.palette_writes().iter().any(|w| {
        let w_end = w.first + delta.palette_entries(w).len() as u32;
        w.first < end && w_end > base
    })
}

#[test]
fn fixed_accent_pair_follows_mode_polarity_and_palette_with_zero_lanes() {
    let alt_pal = probe::PALETTE
        .derive("emerald-accent")
        .with_dark(Token::Accent, Srgb::hex(0x22_cc_77))
        .with_light(Token::Accent, Srgb::hex(0x0a_77_44));
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(240, 240, 1.0);
    let (themes, dark2, light1, light2, alt_id, follow_acc, pinned_acc, window_under_acc) = {
        let mut lease = unrooted.lease();
        let themes = probe::THEME.install(&mut lease);
        let dark2 = themes.add_scheme(&mut lease, DARK_2_SCHEME);
        let light1 = themes.add_scheme(&mut lease, LIGHT_1_SCHEME);
        let light2 = themes.add_scheme(&mut lease, LIGHT_2_SCHEME);
        let pair_dark = themes.add_scheme(&mut lease, PAIR_DARK_SCHEME);
        let pair_light = themes.add_scheme(&mut lease, PAIR_LIGHT_SCHEME);
        let alt_id = themes.add_palette(&mut lease, alt_pal);

        // Allocate `window_under_acc` first (adjacent to ambient slots) so
        // same-polarity `dark1 -> dark2` writes stay below `follow_acc`/`pinned_acc`
        // even after FrameDelta coalesces its palette bounding range.
        let window_under_acc = themes
            .fixed_accent(&mut lease, Some(alt_id), None)
            .expect("fixed accent solved under window scheme");
        let follow_acc = themes
            .fixed_accent_pair(&mut lease, None, pair_dark, pair_light)
            .expect("mode-following window-palette accent pair");
        let pinned_acc = themes
            .fixed_accent_pair(&mut lease, Some(alt_id), pair_dark, pair_light)
            .expect("mode-following pinned-palette accent pair");
        assert_eq!(
            themes.fixed_accent_pair(&mut lease, None, pair_dark, pair_light),
            Some(follow_acc)
        );
        // Degenerate dark == light delegates to fixed_accent.
        assert_eq!(
            themes.fixed_accent_pair(&mut lease, Some(alt_id), pair_dark, pair_dark),
            themes.fixed_accent(&mut lease, Some(alt_id), Some(pair_dark))
        );
        (
            themes,
            dark2,
            light1,
            light2,
            alt_id,
            follow_acc,
            pinned_acc,
            window_under_acc,
        )
    };
    let mut phases = unrooted.root(themes.root(PairScreen {
        pair_block: ChromeBlock::AMBIENT,
        pinned_block: ChromeBlock::AMBIENT,
    }));
    let mut palette = vec![PaletteEntry { rgba: [0.0; 4] }; usize::from(APP_SLOTS)];
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    apply_palette(&mut palette, &delta);
    delta.reset();

    assert_eq!(
        accent_slice(&palette, follow_acc),
        probe::PALETTE.entries(&PAIR_DARK_SCHEME)
    );
    assert_eq!(
        accent_slice(&palette, pinned_acc),
        alt_pal.entries(&PAIR_DARK_SCHEME)
    );
    assert_eq!(
        accent_slice(&palette, window_under_acc),
        alt_pal.entries(&probe::SCHEME)
    );

    // 1. dark1 -> dark2: polarity unchanged, neither accent pair rewritten;
    //    window_under_acc follows DARK_2_SCHEME.
    switch_scheme_zero_lanes(&mut phases, themes, dark2, &mut palette, &mut delta);
    assert!(!touches_accent(&delta, follow_acc));
    assert!(!touches_accent(&delta, pinned_acc));
    assert!(touches_accent(&delta, window_under_acc));
    delta.reset();
    assert_eq!(
        accent_slice(&palette, window_under_acc),
        alt_pal.entries(&DARK_2_SCHEME)
    );

    // 2. dark2 -> light1: polarity flips, BOTH accent pairs solve under PAIR_LIGHT_SCHEME
    //    and window_under_acc flips to alt_pal's light row under LIGHT_1_SCHEME.
    switch_scheme_zero_lanes(&mut phases, themes, light1, &mut palette, &mut delta);
    assert!(touches_accent(&delta, follow_acc));
    assert!(touches_accent(&delta, pinned_acc));
    assert!(touches_accent(&delta, window_under_acc));
    delta.reset();
    assert_eq!(
        accent_slice(&palette, follow_acc),
        probe::PALETTE.entries(&PAIR_LIGHT_SCHEME)
    );
    assert_eq!(
        accent_slice(&palette, pinned_acc),
        alt_pal.entries(&PAIR_LIGHT_SCHEME)
    );
    assert_eq!(
        accent_slice(&palette, window_under_acc),
        alt_pal.entries(&LIGHT_1_SCHEME)
    );

    // 3. light1 -> light2: polarity unchanged, neither accent pair rewritten.
    switch_scheme_zero_lanes(&mut phases, themes, light2, &mut palette, &mut delta);
    assert!(!touches_accent(&delta, follow_acc));
    assert!(!touches_accent(&delta, pinned_acc));
    delta.reset();

    // 4. Palette switch while light: follow_acc rewrites to alt_pal under PAIR_LIGHT_SCHEME,
    //    pinned_acc stays untouched, 0 lanes run.
    let before = phases.visits();
    assert!(themes.set_palette(&mut phases.lease(), alt_id));
    assert!(phases.frame(false, &mut delta).shown);
    assert_eq!(phases.visits().since(before), Visits::default());
    assert!(touches_accent(&delta, follow_acc));
    assert!(!touches_accent(&delta, pinned_acc));
    apply_palette(&mut palette, &delta);
    assert_eq!(
        accent_slice(&palette, follow_acc),
        alt_pal.entries(&PAIR_LIGHT_SCHEME)
    );
}

#[test]
fn mixed_sealed_pinned_and_live_sequence_matches_fresh_records() {
    state! {
        struct MixedModel {
            muted: Local<Mute>,
        }
    }
    #[derive(PartialEq)]
    struct MixedScreen {
        st: StateId<MixedModel>,
        sealed_look: Look,
    }
    impl Component for MixedScreen {
        fn view(&self, ui: &mut Ui<'_>) {
            let muted = *ui.read(&ui.state(self.st).muted);
            ui.mute(muted, |ui| {
                ui.column().gap(6.0).show(|ui| {
                    ui.add(Button::new(()));
                    ui.add(Button::new(()).recipe(&INST_KEY_A));
                    ui.look(self.sealed_look, |ui| {
                        ui.add(Button::new(()));
                        ui.add(Button::new(()).primary());
                    });
                });
            });
        }
    }

    let snapshot = |phases: &mut Phases| {
        let mut d = FrameDelta::with_capacity(DELTA);
        phases.frame(true, &mut d);
        let segs: Vec<(u32, Vec<u8>)> = d
            .segments()
            .iter()
            .map(|s| {
                let bytes = d
                    .runs_of(s)
                    .iter()
                    .flat_map(|r| d.run_bytes(r).to_vec())
                    .collect();
                (s.id.index(), bytes)
            })
            .collect();
        let pal: Vec<(u32, Vec<PaletteEntry>)> = d
            .palette_writes()
            .iter()
            .map(|w| (w.first, d.palette_entries(w).to_vec()))
            .collect();
        (segs, pal)
    };

    let build = |use_alt_feel: bool, use_light: bool, muted: Mute| {
        let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
        unrooted.set_viewport(240, 240, 1.0);
        let (themes, alt_feel, light_id, st, sealed_look) = {
            let mut lease = unrooted.lease();
            let base_scheme = if use_light {
                LIGHT_1_SCHEME
            } else {
                probe::SCHEME
            };
            let base_feel: &'static Feel = if use_alt_feel {
                &ALT_FEEL
            } else {
                &probe::FEEL
            };
            let themes =
                kui_widgets::Theme::new(base_scheme, probe::PALETTE, base_feel).install(&mut lease);
            let alt_feel = themes.add_feel(&mut lease, &ALT_FEEL);
            let light_id = themes.add_scheme(&mut lease, LIGHT_1_SCHEME);
            let pair_d = themes.add_scheme(&mut lease, PAIR_DARK_SCHEME);
            let pair_l = themes.add_scheme(&mut lease, PAIR_LIGHT_SCHEME);
            let pair_chrome = themes
                .fixed_chrome_pair(&mut lease, pair_d, pair_l)
                .expect("pair chrome");
            let pair_accent = themes
                .fixed_accent_pair(&mut lease, None, pair_d, pair_l)
                .expect("pair accent");
            let sealed_look = SEALED_CONST_LOOK
                .with_chrome(pair_chrome)
                .with_accent(pair_accent);
            let st = lease.insert_state(|cx| MixedModel {
                muted: cx.local(muted),
            });
            (themes, alt_feel, light_id, st, sealed_look)
        };
        let mut phases = unrooted.root(themes.root(MixedScreen { st, sealed_look }));
        let mut delta = FrameDelta::with_capacity(DELTA);
        phases.frame(true, &mut delta);
        (phases, themes, alt_feel, light_id, st)
    };

    let (mut inc, themes, alt_feel, light_id, st) = build(false, false, Mute::NONE);
    let mut delta = FrameDelta::with_capacity(DELTA);

    // Step 1: feel switch + polarity flip + mute toggle incrementally.
    assert!(themes.set_feel(&mut inc.lease(), alt_feel));
    assert!(themes.set_scheme(&mut inc.lease(), light_id));
    inc.lease()
        .update(st, |m, marks| m.muted.set(marks, Mute::EFFECTS));
    inc.frame(false, &mut delta);
    delta.reset();

    let (mut fresh, _, _, _, _) = build(true, true, Mute::EFFECTS);
    assert_eq!(
        snapshot(&mut inc),
        snapshot(&mut fresh),
        "mixed sealed/pinned/live incremental != fresh after feel+polarity+mute"
    );
}

#[test]
fn root_with_look_and_set_look_strip_unmuted_flag() {
    #[derive(PartialEq)]
    struct Dummy;
    impl Component for Dummy {
        fn view(&self, _ui: &mut Ui<'_>) {}
    }

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(120, 120, 1.0);
    let themes = probe::THEME.install(&mut unrooted.lease());
    let base = themes.look();

    // `Look::unmuted()` carries the private `CLEAR_OUTER` flag so it differs
    // from `base` before binding, yet `Root::with_look` must strip it.
    assert_ne!(base.unmuted(), base);
    let root_unmuted = Root::with_look(Dummy, base.unmuted());
    assert_eq!(root_unmuted.look(), base);
    let root_unmuted_effects = Root::with_look(Dummy, base.unmuted().mute(Mute::EFFECTS));
    assert_eq!(root_unmuted_effects.look(), base.mute(Mute::EFFECTS));

    // `Root::set_look` strips the flag too: passing `base.unmuted()` when the
    // root already holds `base` must not dirty Build, and passing
    // `base.unmuted().mute(Mute::MOTION)` binds the normalized look.
    let mut phases = unrooted.root(root_unmuted);
    let mut delta = FrameDelta::with_capacity(DELTA);
    phases.frame(true, &mut delta);
    delta.reset();

    let before = phases.visits();
    assert!(Root::<Dummy>::set_look(&mut phases.lease(), base.unmuted()));
    phases.frame(false, &mut delta);
    assert_eq!(
        phases.visits().since(before).lane(BUILD),
        0,
        "set_look(base.unmuted()) must compare equal to base after stripping CLEAR_OUTER"
    );
    assert_eq!(
        phases.body::<Root<Dummy>>(phases.root()).unwrap().look(),
        base
    );

    assert!(Root::<Dummy>::set_look(
        &mut phases.lease(),
        base.unmuted().mute(Mute::MOTION)
    ));
    assert_eq!(
        phases.body::<Root<Dummy>>(phases.root()).unwrap().look(),
        base.mute(Mute::MOTION)
    );
}
