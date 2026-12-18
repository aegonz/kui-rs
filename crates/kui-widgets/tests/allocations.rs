//! A warm Build allocates nothing (w-design §9): a screen of nested
//! containers and a keyed list of components, re-run with everything
//! equal, and re-run after a reorder that looks its keys up in the
//! reconcile's index (warm), counted by `kui-counters`' allocator for this
//! thread. In a debug build that includes the builder's duplicate-site
//! sets. Each measured frame is shown to have run the screen's Build and
//! compared the list.
//!
//! The controls: a planted allocation is counted, the first frame, which
//! mounts everything, allocates, and so does the first reorder, which
//! builds the index cold.
//!
//! A warm theme switch allocates nothing either: each axis's switch and
//! back, and a scope's own feel and back, with the frame after each.
//! Nor do the timing check's `widgets/` frames.

mod common;

use common::{Spec, Window};
use kui_core::cells::Local;
use kui_core::layout::{EdgeInsets, Size};
use kui_core::phase::{BUILD, Body, Config, MeasureCx, PAINT, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::ab::{
    BuilderLoad, BusyBarLoad, DeclaredArm, DeclaredPartPaintLoad, FeelSwitchPartsLoad,
    IconPaintLoad, KEYS, OwnedChurnLoad, RebindLoad, RebindStep, SpinnerLoad, ThemeLoad, ThemeStep,
};
use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
use kui_widgets::feel::{CatalogLook, PartRow, Recipe};
use kui_widgets::menu::ab::MenuHoverLoad;
use kui_widgets::panels;
use kui_widgets::theme::{Scheme, Srgb};
use kui_widgets::{
    Button, Component, Feel, FeelId, Finish, Lay, Look, Mute, PaletteId, Part, Root, SchemeId,
    Themes, Token, Ui, Widget,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Allocations `f` makes on this thread, and its result.
fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

kui_core::state! {
    struct Model {
        tick: Local<u64>,
        ids: Local<Vec<u64>>,
    }
}

#[derive(PartialEq)]
struct Leaf(u64);

struct LeafBody;

impl Body for LeafBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::new(10.0, 10.0))
    }
}

impl Widget for Leaf {
    type Body = LeafBody;

    fn make() -> LeafBody {
        LeafBody
    }
}

/// A list row: a component of two leaves in a row.
#[derive(PartialEq)]
struct Item(u64);

impl Component for Item {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.row().gap(2.0).show(|ui| {
            ui.add(Leaf(self.0));
            ui.add(Leaf(self.0 + 1));
        });
    }
}

#[derive(PartialEq)]
struct Screen(Option<StateId<Model>>);

impl Component for Screen {
    fn view(&self, ui: &mut Ui<'_>) {
        let model = ui.state(self.0.expect("attached"));
        let _ = ui.read(&model.tick);
        let ids = ui.read(&model.ids);
        ui.column().gap(4.0).show(|ui| {
            ui.padding(EdgeInsets::all(8.0)).show(|ui| {
                ui.row().show(|ui| {
                    ui.add(Leaf(1));
                    ui.add(Leaf(2).flex(1));
                });
            });
            ui.column().flex(1).show(|ui| {
                for &id in ids {
                    ui.add(Item(id).key(id));
                }
            });
        });
    }
}

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 4 << 10,
    segments: 8,
    runs: 8,
    edits: 8,
    ids: 8,
};

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

#[test]
fn a_warm_build_allocates_nothing() {
    let config = Config {
        nodes: 1024,
        rows: 64,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(800, 800, 2.0);
    let st = unrooted.lease().insert_state(|cx| Model {
        tick: cx.local(0),
        ids: cx.local((0..64).map(|id| id * 10).collect()),
    });
    let mut phases = unrooted.root(Root::new(Screen(Some(st))));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let mut frame = |phases: &mut Phases| -> (u64, Visits) {
        let before = phases.visits();
        let (allocs, _) = allocations(|| phases.frame(false, &mut delta));
        delta.reset();
        (allocs, phases.visits().since(before))
    };
    let (first, _) = frame(&mut phases);
    assert!(first > 0, "the first frame mounts everything: the control");
    let tick = |phases: &mut Phases| {
        phases
            .lease()
            .update(st, |model, marks| model.tick.edit(marks, |tick| *tick += 1));
    };
    // The last id to the front: neither the first old item nor the one
    // after it, so the reconcile builds its index.
    let rotate = |phases: &mut Phases| {
        phases.lease().update(st, |model, marks| {
            model.ids.edit(marks, |ids| ids.rotate_right(1))
        });
    };
    rotate(&mut phases);
    let builds = phases.index_builds();
    let (cold, _) = frame(&mut phases);
    assert_eq!(phases.index_builds(), builds + 1, "the reorder looks up");
    assert!(cold > 0, "a cold index allocates: the control");
    for _ in 0..4 {
        tick(&mut phases);
        frame(&mut phases);
        rotate(&mut phases);
        frame(&mut phases);
    }
    tick(&mut phases);
    let (allocs, visits) = frame(&mut phases);
    assert_eq!(allocs, 0, "an equal re-run of the screen");
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build ran");
    assert!(visits.compares() >= 64, "the list compared: {visits:?}");
    rotate(&mut phases);
    let builds = phases.index_builds();
    let (allocs, visits) = frame(&mut phases);
    assert_eq!(allocs, 0, "a reorder, the index warm");
    assert_eq!(phases.index_builds(), builds + 1, "the reorder looked up");
    assert_eq!(visits.lane(BUILD), 1, "the screen's Build ran");
    assert!(visits.compares() >= 64, "the list compared: {visits:?}");
}

/// Soft Rubber's neutral key with squarer corners.
static SQUARE_KEY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(4.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
/// Soft Rubber but its neutral key.
static SQUARE: Feel =
    kui_widgets::probe::FEEL
        .derive("square")
        .with(Part::KEY, Finish::Neutral, &SQUARE_KEY);

/// An app catalog: a key the switch's feel styles, and a part that lends
/// KEY's row.
static APP_SPECS: [PartSpec; 2] = [
    PartSpec::new(5, &room::KEY)
        .interactive(Part::FOCUS_RING.id())
        .falls_back_to(Part::KEY.id())
        .named("APP_KEY", PartId::of(kui_core::node::CatalogId::app(0), 0)),
    PartSpec::new(5, &room::COMPACT)
        .falls_back_to(Part::KEY.id())
        .named("APP_LENT", PartId::of(kui_core::node::CatalogId::app(0), 1)),
];
static APP: Catalog = Catalog::new(kui_core::node::CatalogId::app(0), "app", &[], &APP_SPECS);
static APP_ROWS: [Option<PartRow>; 1] = [Some(PartRow::all(&SQUARE_KEY))];
static APP_LOOK: CatalogLook = CatalogLook::new(&APP, &APP_ROWS);
/// [`SQUARE`], styling the app catalog's key too.
static SQUARE_APP: Feel = SQUARE.derive("square app").with_catalog(&APP_LOOK);

/// Five keys.
#[derive(PartialEq)]
struct FiveKeys;

impl Component for FiveKeys {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().show(|ui| {
            for i in 0..5_u64 {
                ui.add(Button::new(()).key(i));
            }
        });
    }
}

/// Switch the window's feel to `to` and run the frame: the Paint visits.
fn flip(phases: &mut Phases, delta: &mut FrameDelta, themes: Themes, to: FeelId) -> u64 {
    assert!(
        themes.set_feel(&mut phases.lease(), to),
        "each flip switches"
    );
    let before = phases.visits();
    phases.frame(false, delta);
    delta.reset();
    phases.visits().since(before).lane(PAINT)
}

/// A feel switch writes the changed cells of every registered catalog
/// (catalog 0, the panels catalog and an app catalog) and allocates
/// nothing once warm, with the frame after each switch.
#[test]
fn feel_switch_zero_alloc() {
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(256, 256, 1.0);
    let (themes, square) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install_with(&mut lease, &[&panels::CATALOG, &APP]);
        let square = themes.add_feel(&mut lease, &SQUARE_APP);
        (themes, square)
    };
    let mut phases = unrooted.root(themes.root(FiveKeys));
    let mut delta = FrameDelta::new();
    phases.frame(true, &mut delta);
    delta.reset();
    for _ in 0..4 {
        flip(&mut phases, &mut delta, themes, square);
        flip(&mut phases, &mut delta, themes, FeelId::INSTALLED);
    }
    let (allocs, painted) = allocations(|| {
        (0..4)
            .map(|_| {
                flip(&mut phases, &mut delta, themes, square)
                    + flip(&mut phases, &mut delta, themes, FeelId::INSTALLED)
            })
            .sum::<u64>()
    });
    assert_eq!(allocs, 0, "warm switches across three catalogs");
    assert_eq!(painted, 4 * 2 * 5, "every key repaints each way");
}

/// What [`switches`] switches between.
#[derive(Clone, Copy)]
struct Registered {
    themes: Themes,
    square: FeelId,
    slate: SchemeId,
    teal: PaletteId,
    scope: Look,
}

/// Each switch and back, each with the frame after it; the Paint visits
/// over the whole.
fn switches(w: &mut Window, r: Registered) -> u64 {
    let Registered {
        themes,
        square,
        slate,
        teal,
        scope,
    } = r;
    let mut painted = 0;
    let mut step = |w: &mut Window, switch: &dyn Fn(&mut kui_core::phase::Lease<'_>) -> bool| {
        assert!(switch(&mut w.phases.lease()), "each step switches");
        painted += w.frame().lane(PAINT);
    };
    step(w, &|lease| themes.set_feel(lease, square));
    step(w, &|lease| themes.set_feel(lease, FeelId::INSTALLED));
    step(w, &|lease| themes.set_scheme(lease, slate));
    step(w, &|lease| themes.set_scheme(lease, SchemeId::INSTALLED));
    step(w, &|lease| themes.set_palette(lease, teal));
    step(w, &|lease| themes.set_palette(lease, PaletteId::INSTALLED));
    step(w, &|lease| {
        themes.set_scope_feel(lease, scope, Some(square))
    });
    step(w, &|lease| themes.set_scope_feel(lease, scope, None));
    painted
}

#[test]
fn a_warm_theme_switch_allocates_nothing() {
    let theme = kui_widgets::probe::THEME;
    let keys: Vec<Spec> = (0..5).map(Spec::new).collect();
    let mut w = Window::new(&theme, &keys, &[], 1.0);
    let themes = w.themes();
    let r = {
        let mut lease = w.phases.lease();
        let slate = kui_widgets::probe::SCHEME
            .derive("slate")
            .with(Token::Bg, Srgb::hex(0x20_24_2a));
        let teal = kui_widgets::probe::PALETTE
            .derive("teal")
            .with(Token::Accent, Srgb::hex(0x00_99_88));
        let ink = themes.fixed_accent(&mut lease, None, Some(SchemeId::INSTALLED));
        assert!(ink.is_some(), "a fixed block the palette switch writes");
        Registered {
            themes,
            square: themes.add_feel(&mut lease, &SQUARE),
            slate: themes.add_scheme(&mut lease, slate),
            teal: themes.add_palette(&mut lease, teal),
            scope: themes.add_scope(&mut lease, None),
        }
    };
    w.set_scoped(Some(r.scope), &[Spec::new(10)]);
    switches(&mut w, r);
    let (allocs, painted) = allocations(|| switches(&mut w, r));
    assert_eq!(allocs, 0, "warm switches and their frames");
    assert_eq!(
        painted,
        6 + 6 + 1 + 1,
        "the window's feel and back (five loose keys and the scope's, each way), the scope's \
         own (its key, each way)"
    );
}

/// The timing check's `widgets/` frames (`kui_widgets::ab`) allocate
/// nothing once warm: each switch frame, and the builder's equal re-run of
/// 10,000 leaves. Each frame asserts its own visit counts, segment writes
/// and palette range (the rows' positive controls), so a frame that did
/// less would stop here too.
#[test]
fn the_widgets_rows_allocate_nothing() {
    for step in [ThemeStep::Feel, ThemeStep::Override, ThemeStep::Scheme] {
        let mut load = ThemeLoad::new(step);
        for _ in 0..8 {
            load.frame();
        }
        let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
        assert_eq!(allocs, 0, "{step:?}");
        assert!(folded > 0 || step == ThemeStep::Scheme, "{step:?} visited");
    }
    let mut load = BuilderLoad::new();
    for _ in 0..8 {
        load.frame();
    }
    let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0, "the builder's equal re-run");
    assert!(folded > 0);
    for arm in [DeclaredArm::Key, DeclaredArm::Styled, DeclaredArm::Lent] {
        let mut load = DeclaredPartPaintLoad::new(arm);
        for _ in 0..8 {
            load.frame();
        }
        let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
        assert_eq!(allocs, 0, "declared_part_paint {arm:?}");
        assert!(folded > 0, "declared_part_paint {arm:?} repainted");
    }
    let mut load = SpinnerLoad::new();
    let (allocs, folded) = allocations(|| (0..240).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0, "two turns of a spinner");
    assert!(folded > 0);
    let mut load = BusyBarLoad::new();
    let (allocs, folded) = allocations(|| (0..240).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0, "240 steps of a busy bar");
    assert!(folded > 0);
    let fonts = kui_text::FontLibrary::builder()
        .system_fonts(kui_text::SystemFonts::None)
        .font_data(kui_text::testing::PLEX_SANS)
        .default_family(kui_text::testing::PLEX_SANS_FAMILY)
        .icon_sets(&[&kui_text::testing::TEST_ICONS])
        .build();
    let mut load = IconPaintLoad::new(std::sync::Arc::new(fonts), kui_text::testing::TEST_ICONS.id);
    for _ in 0..8 {
        load.frame();
    }
    let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
    assert_eq!(
        allocs, 0,
        "icon_paint: each icon drawn again in another icon"
    );
    assert!(folded > 0);
}

/// The perfcheck's `widgets/rebind_1k_buttons` rows (`kui_widgets::ab`)
/// allocate nothing once warm: 1,000 labelled buttons with actions rebound
/// equal, and the control, whose one changed button runs its lanes again.
/// Each frame asserts its own lane counts and segment writes (no button
/// runs a lane in the equal row; the changed one runs Measure, Paint and
/// Props in the control), so both are checked on every frame here and in
/// the bench.
#[test]
fn the_rebind_rows_allocate_nothing() {
    let fonts = std::sync::Arc::new(kui_text::testing::plex_sans());
    for step in [RebindStep::Equal, RebindStep::OneChanged] {
        let mut load = RebindLoad::new(step, std::sync::Arc::clone(&fonts));
        for _ in 0..8 {
            load.frame();
        }
        let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
        assert_eq!(allocs, 0, "{step:?}");
        assert!(folded > 0, "{step:?} visited");
    }
}

/// The `widgets/menu_hover_*` rows (`kui_widgets::menu::ab`) allocate
/// nothing once warm: a pointer step to another row of an open menu, of 40
/// rows shown whole and of 256 cut by the window. Each frame asserts the
/// highlight's Props alone and its one row write, so a frame that did less
/// stops here too.
#[test]
fn a_menu_hover_step_allocates_nothing() {
    let fonts = std::sync::Arc::new(kui_text::testing::plex_sans());
    for count in [40, 256] {
        let mut load = MenuHoverLoad::new(count, std::sync::Arc::clone(&fonts));
        assert!(
            count != 40 || load.shown() == 40,
            "the 40 rows are shown whole: {}",
            load.shown()
        );
        assert!(count != 256 || load.shown() < 256, "the 256 are cut");
        for _ in 0..(2 * load.shown()) {
            load.frame();
        }
        let (allocs, props) = allocations(|| {
            (0..64)
                .map(|_| load.frame().lane(kui_core::phase::PROPS))
                .sum::<u64>()
        });
        assert_eq!(allocs, 0, "{count} rows");
        assert_eq!(props, 64, "{count} rows: one Props a step");
    }
}

/// The perfcheck's `widgets/owned_state_churn_100`: a page whose 100 rows,
/// each with a state of its own, are all replaced in every frame allocates
/// nothing once warm.
#[test]
fn replacing_every_row_and_its_state_allocates_nothing() {
    let mut load = OwnedChurnLoad::new();
    for _ in 0..4 {
        load.frame();
    }
    let (allocs, folded) = allocations(|| (0..32).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0);
    assert!(folded > 0);
}

/// The feel switch's render scene records into the renderer's delta what
/// the board's own frames do: every key, in segment writes.
#[test]
fn a_switch_recorded_for_a_renderer_writes_every_key() {
    let mut load = ThemeLoad::with_viewport(ThemeStep::Feel, 3024, 1964, 2.0);
    let mut full = FrameDelta::new();
    load.replay(&mut full);
    assert!(full.segments().len() >= KEYS, "the replay holds every key");
    let mut delta = FrameDelta::new();
    for _ in 0..4 {
        // A delta not reset keeps one write per segment: each frame's own.
        delta.reset();
        load.frame_into(&mut delta);
        assert_eq!(delta.segments().len(), KEYS);
    }
}

static PINNED_BTN_KEY: Recipe = Recipe {
    radius: kui_widgets::feel::Corners::all(2.0),
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static SEALED_ALLOC_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("sealed alloc")
    .part(Part::KEY, &PINNED_BTN_KEY);

const fn make_light_scheme(name: &'static str, bg: u32) -> Scheme {
    kui_widgets::probe::SCHEME
        .derive(name)
        .with_dark(false)
        .with(Token::Bg, Srgb::hex(bg))
}

kui_core::state! {
    struct SealAllocModel {
        mute: Local<Mute>,
    }
}

#[derive(PartialEq)]
struct SealAllocScreen {
    st: StateId<SealAllocModel>,
    pair_look: Look,
}

impl Component for SealAllocScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let mute = *ui.read(&ui.state(self.st).mute);
        ui.column().gap(4.0).show(|ui| {
            // Ambient button (responds to window feel switches).
            ui.add(Button::new(()));
            // Per-instance pinned recipe button (0 visits on feel switches).
            ui.add(Button::new(()).recipe(&PINNED_BTN_KEY));
            // Sealed + mode-following chrome + dynamic mute subtree.
            ui.look(self.pair_look.mute(mute), |ui| {
                ui.add(Button::new(()));
            });
        });
    }
}

/// Steady-state feel switches with sealed subtrees and pinned button recipes,
/// dark<->light `fixed_chrome_pair` polarity flips, and `Mute` prop toggles
/// allocate zero heap bytes once warm.
#[test]
fn a_warm_sealed_pinned_and_mode_pair_switch_allocates_nothing() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(42_u64))));
    assert_eq!(planted, 1, "positive control: planted Box is counted");

    let config = Config {
        nodes: 128,
        rows: 32,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(config, || {}, |_| {});
    unrooted.set_viewport(400, 400, 1.0);
    let (themes, st, dark2, light1, light2, square, pair_look) = {
        let mut lease = unrooted.lease();
        let themes = kui_widgets::probe::THEME.install(&mut lease);
        let dark2 = themes.add_scheme(
            &mut lease,
            kui_widgets::probe::SCHEME
                .derive("dark2")
                .with(Token::Bg, Srgb::hex(0x1a_1d_22)),
        );
        let light1 = themes.add_scheme(&mut lease, make_light_scheme("light1", 0xf2_f3_f5));
        let light2 = themes.add_scheme(&mut lease, make_light_scheme("light2", 0xe8_ea_ee));
        let pair_dark = themes.add_scheme(
            &mut lease,
            kui_widgets::probe::SCHEME
                .derive("pair-dark")
                .with(Token::Bg, Srgb::hex(0x11_13_17)),
        );
        let pair_light = themes.add_scheme(&mut lease, make_light_scheme("pair-light", 0xfa_fb_fc));
        let pair_block = themes
            .fixed_chrome_pair(&mut lease, pair_dark, pair_light)
            .expect("pair chrome block");
        let square = themes.add_feel(&mut lease, &SQUARE);
        let st = lease.insert_state(|cx| SealAllocModel {
            mute: cx.local(Mute::NONE),
        });
        let pair_look = Look::sealed(&SEALED_ALLOC_FEEL).with_chrome(pair_block);
        (themes, st, dark2, light1, light2, square, pair_look)
    };
    let mut phases = unrooted.root(themes.root(SealAllocScreen { st, pair_look }));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 32 << 10,
        segments: 32,
        runs: 64,
        edits: 32,
        ids: 64,
    });
    phases.frame(true, &mut delta);
    delta.reset();

    let mut cycle = |phases: &mut Phases| -> (u64, usize) {
        let mut painted = 0_u64;
        let mut palette_writes = 0_usize;
        let mut step = |phases: &mut Phases| {
            let before = phases.visits();
            phases.frame(false, &mut delta);
            painted += phases.visits().since(before).lane(PAINT);
            palette_writes += delta.palette_writes().len();
            delta.reset();
        };
        assert!(themes.set_feel(&mut phases.lease(), square));
        step(phases);
        assert!(themes.set_feel(&mut phases.lease(), FeelId::INSTALLED));
        step(phases);
        assert!(themes.set_scheme(&mut phases.lease(), dark2));
        step(phases);
        assert!(themes.set_scheme(&mut phases.lease(), light1));
        step(phases);
        assert!(themes.set_scheme(&mut phases.lease(), light2));
        step(phases);
        assert!(themes.set_scheme(&mut phases.lease(), SchemeId::INSTALLED));
        step(phases);
        phases.lease().update(st, |m, marks| {
            m.mute.set(marks, Mute::EFFECTS | Mute::MOTION)
        });
        step(phases);
        phases
            .lease()
            .update(st, |m, marks| m.mute.set(marks, Mute::NONE));
        step(phases);
        (painted, palette_writes)
    };

    // Warm up caches and buffers.
    let _ = cycle(&mut phases);

    let (allocs, (painted, palette_writes)) = allocations(|| cycle(&mut phases));
    assert_eq!(
        allocs, 0,
        "warm sealed/pinned/mode-pair/mute cycle allocates 0"
    );
    assert_eq!(
        painted, 4,
        "only the ambient button repaints on feel switches (1+1) and the muted button on mute toggles (1+1)"
    );
    assert!(
        palette_writes >= 4,
        "scheme switches published palette writes"
    );
}

static ALLOC_MOTION_KEY: Recipe = Recipe {
    press: kui_widgets::feel::Press {
        scale: 0.982,
        dy: 1.0,
    },
    motion: [
        kui_widgets::feel::Transition::INSTANT,
        kui_widgets::feel::Transition {
            ms: 150,
            curve: kui_widgets::feel::Curve::EaseOut,
            sweep: kui_widgets::feel::Sweep::Scale,
        },
        kui_widgets::feel::Transition::INSTANT,
        kui_widgets::feel::Transition::INSTANT,
        kui_widgets::feel::Transition::INSTANT,
    ],
    ..*kui_widgets::probe::FEEL.recipe(Part::KEY, Finish::Neutral)
};
static ALLOC_MOTION_FEEL: Feel = kui_widgets::probe::FEEL
    .derive("alloc-motion")
    .part(Part::KEY, &ALLOC_MOTION_KEY);

#[derive(PartialEq)]
struct ThousandMotionBoard;

impl Component for ThousandMotionBoard {
    fn view(&self, ui: &mut Ui<'_>) {
        ui.column().gap(2.0).show(|ui| {
            for row in 0..25 {
                ui.row().gap(2.0).key(row).show(|ui| {
                    for col in 0..40 {
                        ui.add(Button::new(()).key(row * 40 + col));
                    }
                });
            }
        });
    }
}

fn first_button_center(phases: &Phases) -> kui_core::input::Point {
    let nodes = phases.nodes();
    let mut stack = vec![phases.root()];
    let mut found = None;
    while let Some(id) = stack.pop() {
        if phases.body::<kui_widgets::ButtonBody<()>>(id).is_some() {
            found = Some(id);
            break;
        }
        let kids: Vec<_> = nodes.children(id).unwrap().iter().collect();
        stack.extend(kids.into_iter().rev());
    }
    let btn0 = found.expect("first button");
    let [_, _, width, height] = phases.rect(btn0).unwrap();
    let (mut origin_x, mut origin_y) = (0.0, 0.0);
    let mut at = Some(btn0);
    while let Some(id) = at {
        let rect = phases.rect(id).unwrap();
        origin_x += rect[0];
        origin_y += rect[1];
        at = nodes.node(id).and_then(|n| n.parent());
    }
    kui_core::input::Point::new(origin_x + 0.5 * width, origin_y + 0.5 * height)
}

/// 1,000 mounted controls with chassis motion rows allocate zero heap bytes
/// at rest, across press -> release -> mid-flight S-anim ticks -> settle, and
/// after settle.
#[test]
fn a_thousand_controls_rest_press_release_and_settle_allocate_nothing() {
    use kui_core::input::{Button as Pointer, Input, Modifiers, Pending, Stamp};
    use std::time::{Duration, Instant};

    let t0 = Instant::now();
    let cfg = Config {
        nodes: 2_048,
        rows: 4_096,
        ..Config::default()
    };
    let mut unrooted = Phases::unrooted(cfg, || {}, |_| {});
    unrooted.set_viewport(2_048, 2_048, 1.0);
    let theme = kui_widgets::Theme::new(
        kui_widgets::probe::SCHEME,
        kui_widgets::probe::PALETTE,
        &ALLOC_MOTION_FEEL,
    );
    let themes = theme.install(&mut unrooted.lease());
    let mut phases = unrooted.root(themes.root(ThousandMotionBoard));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
    let mut pending = Pending::new();
    phases.frame_sampled(true, t0, &mut delta);
    delta.reset();

    let pt = first_button_center(&phases);

    let run_cycle = |phases: &mut Phases,
                     pending: &mut Pending,
                     delta: &mut FrameDelta,
                     start: Instant|
     -> (u64, u64, u64) {
        pending.push(Input::Move {
            at: pt,
            stamp: Stamp::at(start),
        });
        pending.push(Input::Down {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(start),
        });
        phases.dispatch(pending, start);
        phases.frame_sampled(false, start, delta);
        delta.reset();

        let t_rel = start + Duration::from_millis(16);
        pending.push(Input::Up {
            button: Pointer::Primary,
            at: pt,
            modifiers: Modifiers::NONE,
            stamp: Stamp::at(t_rel),
        });
        phases.dispatch(pending, t_rel);
        phases.frame_sampled(false, t_rel, delta);
        delta.reset();

        let mut props_runs = 0_u64;
        let mut mid_paint = 0_u64;
        let mut settle_paint = 0_u64;
        for step in 1..=6_u64 {
            let t = t_rel + Duration::from_millis(step * 25);
            let before = phases.visits();
            phases.frame_sampled(false, t, delta);
            let v = phases.visits().since(before);
            props_runs += v.lane(kui_core::phase::PROPS);
            if step < 6 {
                mid_paint += v.lane(PAINT);
            } else {
                settle_paint += v.lane(PAINT);
            }
            delta.reset();
        }
        (props_runs, mid_paint, settle_paint)
    };

    // Warm up one cycle.
    let _ = run_cycle(
        &mut phases,
        &mut pending,
        &mut delta,
        t0 + Duration::from_millis(16),
    );

    // Measure rest frame + full animated cycle + post-settle idle.
    let t_rest = t0 + Duration::from_millis(500);
    let (rest_allocs, rest_visits) = allocations(|| {
        let before = phases.visits();
        phases.frame_sampled(false, t_rest, &mut delta);
        delta.reset();
        phases.visits().since(before)
    });
    assert_eq!(rest_allocs, 0, "1,000 controls at rest allocate 0");
    assert_eq!(
        rest_visits.nodes_visited(),
        0,
        "1,000 controls at rest visit 0"
    );

    let t_live = t_rest + Duration::from_millis(32);
    let (cycle_allocs, (props_runs, mid_paint, settle_paint)) =
        allocations(|| run_cycle(&mut phases, &mut pending, &mut delta, t_live));
    assert_eq!(
        cycle_allocs, 0,
        "press -> release -> S-anim -> settle allocates 0"
    );
    assert_eq!(props_runs, 6, "all 6 mid-flight/settle Props frames ran");
    assert_eq!(mid_paint, 0, "zero Paint runs during mid-flight scale ease");
    assert_eq!(
        settle_paint, 1,
        "exactly 1 same-frame Paint on settle to return to ungrouped origin_row"
    );
    assert_eq!(phases.active_animations(), 0);
    assert!(!phases.wants_frame());

    let (post_allocs, post_visits) = allocations(|| {
        let before = phases.visits();
        phases.frame_sampled(false, t_live + Duration::from_millis(300), &mut delta);
        delta.reset();
        phases.visits().since(before)
    });
    assert_eq!(post_allocs, 0);
    assert_eq!(post_visits.nodes_visited(), 0);
}

/// MT-D6 §11 test 11: `widgets/feel_switch_parts` switches a scope holding all
/// 26 parts across every finish (plus all 4 positions × 2 axes on positioned
/// parts = 235 tiles) with 0 allocations and exact Paint visits, while a
/// switch to the same feel visits 0 nodes (positive control).
#[test]
fn feel_switch_parts_allocates_nothing_and_same_feel_visits_zero() {
    let mut load = FeelSwitchPartsLoad::new();
    assert_eq!(load.tile_count(), 235);
    for _ in 0..8 {
        load.frame();
    }
    let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0, "warm feel_switch_parts allocates 0");
    assert!(folded > 0, "every switch painted all 235 part tiles");

    let (same_allocs, same_visits) = allocations(|| load.same_feel_frame());
    assert_eq!(same_allocs, 0, "same-feel switch allocates 0");
    assert_eq!(
        same_visits,
        Visits::default(),
        "positive control: switching to the same feel visits 0 nodes"
    );
}

/// `widgets/feel_switch_generic`: the generic set's 10 parts in every
/// finish (50 tiles) switch feel with 0 allocations and a Paint of every
/// tile, and a switch to the same feel visits 0 nodes.
#[test]
fn feel_switch_generic_allocates_nothing_and_same_feel_visits_zero() {
    let mut load = FeelSwitchPartsLoad::generic();
    assert_eq!(load.tile_count(), 50);
    for _ in 0..8 {
        load.frame();
    }
    let (allocs, folded) = allocations(|| (0..8).map(|_| load.frame()).sum::<u64>());
    assert_eq!(allocs, 0, "warm feel_switch_generic allocates 0");
    assert!(folded > 0, "every switch painted all 50 tiles");
    let (same_allocs, same_visits) = allocations(|| load.same_feel_frame());
    assert_eq!((same_allocs, same_visits), (0, Visits::default()));
}

/// A window with the chart shape's colours: a scheme or palette switch,
/// instant or faded, writes the extension block too, and a warm one
/// allocates nothing (the extension resolves into a stack array).
#[test]
fn switches_allocate_nothing_with_colours() {
    let theme = kui_widgets::probe::THEME;
    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(200, 100, 1.0);
    let (themes, slate, teal) = {
        let mut lease = unrooted.lease();
        let themes = theme.install_with(&mut lease, &[&kui_widgets::ab::CHART_SHAPE]);
        let slate = kui_widgets::probe::SCHEME
            .derive("slate")
            .with(Token::Bg, Srgb::hex(0x20_24_2a));
        let teal = kui_widgets::probe::PALETTE
            .derive("teal")
            .with(Token::Accent, Srgb::hex(0x00_99_88));
        (
            themes,
            themes.add_scheme(&mut lease, slate),
            themes.add_palette(&mut lease, teal),
        )
    };
    let mut phases = unrooted.root(themes.root(Item(1)));
    let mut delta = FrameDelta::with_capacity(DELTA);
    let fade = std::time::Duration::from_millis(180);
    let mut round = |phases: &mut Phases| {
        let mut published = 0;
        let mut step =
            |phases: &mut Phases, switch: &dyn Fn(&mut kui_core::phase::Lease<'_>) -> bool| {
                assert!(switch(&mut phases.lease()), "each step switches");
                phases.frame(false, &mut delta);
                published += delta.palette_writes().len();
                delta.reset();
            };
        step(phases, &|lease| themes.set_scheme(lease, slate));
        step(phases, &|lease| {
            themes.set_scheme(lease, SchemeId::INSTALLED)
        });
        step(phases, &|lease| themes.set_palette(lease, teal));
        step(phases, &|lease| {
            themes.set_palette(lease, PaletteId::INSTALLED)
        });
        step(phases, &|lease| {
            themes.switch_scheme_over(lease, slate, fade)
        });
        step(phases, &|lease| {
            themes.switch_scheme_over(lease, SchemeId::INSTALLED, fade)
        });
        step(phases, &|lease| {
            themes.switch_palette_over(lease, teal, fade)
        });
        step(phases, &|lease| {
            themes.switch_palette_over(lease, PaletteId::INSTALLED, fade)
        });
        published
    };
    round(&mut phases);
    let (allocs, published) = allocations(|| round(&mut phases));
    assert_eq!(allocs, 0, "warm switches with catalog colours");
    assert_eq!(published, 8, "each switch's frame publishes the palette");
}
