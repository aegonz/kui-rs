//! Zero-allocation steady-frame & warm-switch tests for W1a-2a (`Spacer`,
//! `Divider`, `Surface`, and `ui.grid`), counted by `kui-counters`' global
//! allocator on this thread.
//!
//! Positive controls: a planted `Box::new(7_u64)` is counted as 1 allocation,
//! and the cold first frame allocates `> 0`.

use std::sync::Arc;

use kui_core::cells::{ByPtr, Local};
use kui_core::layout::{EdgeInsets, Flex, MainSize, Size, SizedBox, Track};
use kui_core::phase::{BUILD, Config, MEASURE, PAINT, PLACE, Phases, Rd, StateId, lane};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_widgets::feel::{Layout, Recipe};
use kui_widgets::theme::Srgb;
use kui_widgets::{
    Button, Component, Divider, Elevation, Feel, FeelId, Finish, GridLayout, Look, Palette,
    PaletteId, Part, Root, Scheme, SchemeId, Spacer, Surface, Theme, Themes, Token, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

const THEME: Theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);

const DELTA: DeltaCapacity = DeltaCapacity {
    arena_bytes: 64 << 10,
    segments: 64,
    runs: 256,
    edits: 64,
    ids: 64,
};

static SHARP_RAISED: Recipe = Recipe {
    radius: kui_core::paint::CornerRadii::all(4.0),
    ..*Feel::RUBBER.recipe(Part::Raised, Finish::Neutral)
};
static SHARP: Feel = Feel::RUBBER
    .derive("alloc sharp")
    .part(Part::Raised, &SHARP_RAISED);

static WIDE_BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(16.0),
    min: Size::ZERO,
};
static WIDE_BAY: Recipe = Recipe {
    layout: &WIDE_BAY_LAYOUT,
    ..*Feel::RUBBER.recipe(Part::Bay, Finish::Neutral)
};
static WIDE: Feel = Feel::RUBBER.derive("alloc wide").part(Part::Bay, &WIDE_BAY);

const SLATE: Scheme = Scheme::DARK_TITANIUM
    .derive("alloc slate")
    .with(Token::Bg, Srgb::hex(0x20_24_2a));
const TEAL: Palette = Palette::PERSIMMON
    .derive("alloc teal")
    .with(Token::Accent, Srgb::hex(0x00_99_88));

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

kui_core::state! {
    struct Model {
        tick: Local<u64>,
        elev: Local<Elevation>,
        spacer_w: Local<f32>,
        div_token: Local<Token>,
        grid_gap: Local<f32>,
        compact_cols: Local<bool>,
        shared_tracks: Local<ByPtr<Arc<[Track]>>>,
        scoped: Local<Look>,
    }
}

const COLS_WIDE: &[Track] = &[Track::Fixed(90.0), Track::Auto, Track::Fraction(1)];
const COLS_COMPACT: &[Track] = &[Track::Fixed(120.0), Track::Fraction(1)];

#[derive(PartialEq)]
struct Screen(Option<StateId<Model>>);

impl Component for Screen {
    fn view(&self, rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        let m = rd.state(self.0.expect("st"));
        let _ = *rd.local(&m.tick);
        let elev = *rd.local(&m.elev);
        let spacer_w = *rd.local(&m.spacer_w);
        let div_token = *rd.local(&m.div_token);
        let grid_gap = *rd.local(&m.grid_gap);
        let compact_cols = *rd.local(&m.compact_cols);
        let shared = rd.local(&m.shared_tracks);
        let scoped = *rd.local(&m.scoped);
        let cols = if compact_cols {
            COLS_COMPACT
        } else {
            COLS_WIDE
        };

        ui.surface(Surface::new(elev), |ui| {
            ui.column(Flex::column().gap(8.0), |ui| {
                ui.grid(GridLayout::new(cols).gap(grid_gap), |ui| {
                    ui.surface(Surface::deck(), |ui| {
                        ui.add(Spacer::width(spacer_w));
                    });
                    ui.surface(Surface::bay(), |ui| {
                        ui.add(Button::new(()));
                    });
                    ui.surface(Surface::raised(), |ui| {
                        ui.add(Button::new(()).primary());
                    });
                });
                ui.add(Divider::horizontal().token(div_token));
                ui.sized(SizedBox::width(240.0), |ui| {
                    ui.row(Flex::row().main_size(MainSize::Max), |ui| {
                        ui.add(Spacer::width(spacer_w));
                        ui.flex(1).add(Spacer::new());
                        ui.add(Divider::vertical().token(div_token));
                    });
                });
                ui.grid(GridLayout::new(shared.share()).gap(4.0), |ui| {
                    ui.add(Spacer::square(12.0));
                    ui.add(Spacer::square(16.0));
                });
                ui.look(scoped, |ui| {
                    ui.surface(Surface::float(), |ui| {
                        ui.add(Button::new(()));
                    });
                });
            });
        });
    }
}

#[test]
fn the_counter_counts_a_planted_allocation() {
    let (planted, ()) = allocations(|| drop(std::hint::black_box(Box::new(7_u64))));
    assert_eq!(planted, 1);
}

struct AllocRig {
    phases: Phases,
    delta: FrameDelta,
    st: StateId<Model>,
    themes: Themes,
    sharp: FeelId,
    wide: FeelId,
    slate: SchemeId,
    teal: PaletteId,
    scope: Look,
}

impl AllocRig {
    fn new() -> Self {
        let mut phases = Phases::new(
            Config {
                nodes: 256,
                rows: 64,
                ..Config::default()
            },
            || {},
            Root::new(Screen(None)),
        );
        phases.set_viewport(400, 400, 2.0);
        let (st, themes, sharp, wide, slate, teal, scope) = {
            let mut lease = phases.lease();
            let themes = THEME.install(&mut lease);
            let sharp = themes.add_feel(&mut lease, &SHARP);
            let wide = themes.add_feel(&mut lease, &WIDE);
            let slate = themes.add_scheme(&mut lease, SLATE);
            let teal = themes.add_palette(&mut lease, TEAL);
            let scope = themes.add_scope(&mut lease, None);
            let st = lease.insert_state(|cx| Model {
                tick: cx.local(0),
                elev: cx.local(Elevation::Raised),
                spacer_w: cx.local(12.0),
                div_token: cx.local(Token::Hairline),
                grid_gap: cx.local(6.0),
                compact_cols: cx.local(false),
                shared_tracks: cx.local(ByPtr::new(Arc::from([
                    Track::Fixed(80.0),
                    Track::Fraction(1),
                ]))),
                scoped: cx.local(scope),
            });
            let root = lease.root();
            lease
                .body_mut::<Root<Screen>>(root)
                .expect("root")
                .component
                .0 = Some(st);
            assert!(Root::<Screen>::set_look(&mut lease, themes.look()));
            (st, themes, sharp, wide, slate, teal, scope)
        };
        let mut rig = Self {
            phases,
            delta: FrameDelta::with_capacity(DELTA),
            st,
            themes,
            sharp,
            wide,
            slate,
            teal,
            scope,
        };
        rig.step();
        rig
    }

    fn step(&mut self) -> Visits {
        let before = self.phases.visits();
        self.phases.frame(false, &mut self.delta);
        self.delta.reset();
        self.phases.visits().since(before)
    }

    fn warm_up(&mut self) {
        for _ in 0..2 {
            self.phases
                .lease()
                .update(self.st, |m, marks| m.tick.edit(marks, |t| *t += 1));
            self.step();
            for elev in [
                Elevation::Deck,
                Elevation::Bay,
                Elevation::Float,
                Elevation::Raised,
            ] {
                self.phases
                    .lease()
                    .update(self.st, |m, marks| m.elev.set(marks, elev));
                self.step();
            }
            for (sw, tok) in [(24.0, Token::Accent), (12.0, Token::Hairline)] {
                self.phases.lease().update(self.st, |m, marks| {
                    m.spacer_w.set(marks, sw);
                    m.div_token.set(marks, tok);
                });
                self.step();
            }
            for width in [360, 400] {
                self.phases.set_viewport(width, 400, 2.0);
                self.step();
            }
            let _ = self.run_all_switches();
        }
    }

    fn run_all_switches(&mut self) -> (u64, u64) {
        let (themes, sharp, wide, slate, teal, scope) = (
            self.themes,
            self.sharp,
            self.wide,
            self.slate,
            self.teal,
            self.scope,
        );
        let mut painted = 0;
        let mut measured = 0;
        let steps: [&dyn Fn(&mut kui_core::phase::Lease<'_>) -> bool; 9] = [
            &|l| themes.set_feel(l, sharp),
            &|l| themes.set_feel(l, wide),
            &|l| themes.set_feel(l, FeelId::INSTALLED),
            &|l| themes.set_scheme(l, slate),
            &|l| themes.set_scheme(l, SchemeId::INSTALLED),
            &|l| themes.set_palette(l, teal),
            &|l| themes.set_palette(l, PaletteId::INSTALLED),
            &|l| themes.set_scope_feel(l, scope, Some(sharp)),
            &|l| themes.set_scope_feel(l, scope, None),
        ];
        for f in steps {
            assert!(f(&mut self.phases.lease()));
            let v = self.step();
            painted += v.lane(PAINT);
            measured += v.lane(MEASURE);
        }
        (painted, measured)
    }
}

#[test]
fn warm_layout_chrome_rebuilds_edits_and_switches_allocate_nothing() {
    let (cold, mut rig) = allocations(AllocRig::new);
    assert!(cold > 0, "positive control: cold mount allocates");
    rig.warm_up();

    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.tick.edit(marks, |t| *t += 1));
        rig.step()
    });
    assert_eq!(allocs, 0, "warm equal rebuild");
    assert_eq!(v.lane(BUILD), 1);

    for elev in [
        Elevation::Deck,
        Elevation::Bay,
        Elevation::Float,
        Elevation::Raised,
    ] {
        let (allocs, v) = allocations(|| {
            rig.phases
                .lease()
                .update(rig.st, |m, marks| m.elev.set(marks, elev));
            rig.step()
        });
        assert_eq!(allocs, 0, "warm elevation switch to {elev:?}");
        assert!(v.lane(PAINT) >= 1, "{elev:?} repainted");
    }

    let (allocs, v) = allocations(|| {
        rig.phases.lease().update(rig.st, |m, marks| {
            m.spacer_w.set(marks, 28.0);
            m.div_token.set(marks, Token::Accent);
        });
        rig.step()
    });
    assert_eq!(allocs, 0, "warm spacer/divider edit");
    assert!(v.lane(MEASURE) >= 1 && v.lane(PAINT) >= 1);

    let (allocs, v) = allocations(|| {
        rig.phases.set_viewport(340, 400, 2.0);
        rig.step()
    });
    assert_eq!(allocs, 0, "warm viewport resize over ui.grid");
    assert!(v.lane(MEASURE) >= 1);

    // W1a-2a R1: changing GridLayout::gap and swapping static column slices
    // within cached capacity update Grid in place with 0 allocations.
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.grid_gap.set(marks, 10.0));
        rig.step()
    });
    assert_eq!(allocs, 0, "warm ui.grid gap change must allocate nothing");
    assert!(v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1);

    for compact in [true, false] {
        let (allocs, v) = allocations(|| {
            rig.phases
                .lease()
                .update(rig.st, |m, marks| m.compact_cols.set(marks, compact));
            rig.step()
        });
        assert_eq!(
            allocs, 0,
            "warm ui.grid static column swap (compact={compact}) must allocate nothing"
        );
        assert!(v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1);
    }

    // Swapping in a freshly allocated equal Arc<[Track]> triggers a rebind/
    // relayout without reallocating Grid's internal buffers (0 allocs inside frame).
    let fresh_equal = ByPtr::new(Arc::from([Track::Fixed(80.0), Track::Fraction(1)]));
    let (allocs, v) = allocations(|| {
        rig.phases
            .lease()
            .update(rig.st, |m, marks| m.shared_tracks.set(marks, fresh_equal));
        rig.step()
    });
    assert_eq!(
        allocs, 0,
        "warm ui.grid equal Arc<[Track]> swap must allocate nothing in Grid"
    );
    assert!(v.lane(MEASURE) >= 1 && v.lane(PLACE) >= 1);

    let (allocs, (painted, measured)) = allocations(|| rig.run_all_switches());
    assert_eq!(allocs, 0, "all warm theme/feel/scope switches");
    assert!(painted >= 4 && measured >= 2, "switches ran expected lanes");

    let stats = rig.phases.paint_stats();
    assert_eq!(stats.over_reserve, 0, "no Paint exceeded its reserve");
    assert_eq!(stats.chunk_moves, 0, "no segment chunk moved");
    assert!(stats.writes > 0, "positive control: segments were written");
}
