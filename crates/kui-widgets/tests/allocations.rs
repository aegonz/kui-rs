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
use kui_core::layout::{EdgeInsets, Flex, Size};
use kui_core::phase::{BUILD, Body, Config, MeasureCx, PAINT, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::ab::{BuilderLoad, KEYS, ThemeLoad, ThemeStep};
use kui_widgets::feel::Recipe;
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Component, Feel, FeelId, Finish, Look, Palette, PaletteId, Part, Root, Scheme, SchemeId, Theme,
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
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        ui.row(Flex::row().gap(2.0), |ui| {
            ui.add(Leaf(self.0));
            ui.add(Leaf(self.0 + 1));
        });
    }
}

#[derive(PartialEq)]
struct Screen(Option<StateId<Model>>);

impl Component for Screen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let model = rd.state(self.0.expect("attached"));
        rd.local(&model.tick);
        ui.column(Flex::column().gap(4.0), |ui| {
            ui.padding(EdgeInsets::all(8.0), |ui| {
                ui.row(Flex::row(), |ui| {
                    ui.add(Leaf(1));
                    ui.flex(1).add(Leaf(2));
                });
            });
            ui.flex(1).column(Flex::column(), |ui| {
                for &id in rd.local(&model.ids) {
                    ui.key(id).add(Item(id));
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
    let mut phases = Phases::new(config, || {}, Root::new(Screen(None)));
    phases.set_viewport(800, 800, 2.0);
    let mut lease = phases.lease();
    let st = lease.insert_state(|cx| Model {
        tick: cx.local(0),
        ids: cx.local((0..64).map(|id| id * 10).collect()),
    });
    let root = lease.root();
    lease
        .body_mut::<Root<Screen>>(root)
        .expect("the root")
        .component
        .0 = Some(st);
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
    radius: kui_core::paint::CornerRadii::all(4.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
/// Soft Rubber but its neutral key.
static SQUARE: Feel = Feel::RUBBER
    .derive("square")
    .with(Part::Key, Finish::Neutral, &SQUARE_KEY);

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
    let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
    let keys: Vec<Spec> = (0..5).map(Spec::new).collect();
    let mut w = Window::new(&theme, &keys, &[], 1.0);
    let themes = w.themes();
    let r = {
        let mut lease = w.phases.lease();
        let slate = Scheme::DARK_TITANIUM
            .derive("slate")
            .with(Token::Bg, Srgb::hex(0x20_24_2a));
        let teal = Palette::PERSIMMON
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
