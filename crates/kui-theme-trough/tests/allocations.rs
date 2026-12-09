//! Steady-frame zero-allocation proof for `kui-theme-trough`: warm idle frames
//! and warm switches across Ceramic Field / Machined Dark / Dark Titanium,
//! dual-row accent palettes, and CNC Trough <-> Soft Rubber allocate 0 bytes on
//! the frame thread.

use std::hint::black_box;

use kui_core::layout::{EdgeInsets, Size, SizedBox};
use kui_core::phase::{BUILD, Config, PAINT, Phases};
use kui_core::visits::Visits;
use kui_counters::alloc::{Counting, Snapshot};
use kui_records::{DeltaCapacity, FrameDelta};
use kui_theme_rubber::{DARK_TITANIUM, RUBBER};
use kui_theme_trough::{CLOUD, CYAN, GLACIER, MACHINED_DARK, PLUM, THEME_LIGHT};
use kui_widgets::{Button, Component, Elevation, FeelId, Finish, PaletteId, SchemeId, Ui};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

fn allocations<R>(f: impl FnOnce() -> R) -> (u64, R) {
    let before = Snapshot::now();
    let out = f();
    (Snapshot::now().since(before).allocs(), out)
}

#[derive(PartialEq)]
struct SteadyScreen;

impl Component for SteadyScreen {
    fn view(&self, ui: &mut Ui<'_>) {
        let fixed = SizedBox::fixed(Size::new(96.0, 36.0));
        ui.padding(EdgeInsets::all(12.0)).show(|ui| {
            ui.column().gap(8.0).show(|ui| {
                for (i, finish) in Finish::ALL.into_iter().enumerate() {
                    ui.sized(fixed).key(i as u64).show(|ui| {
                        ui.add(Button::new(()).finish(finish));
                    });
                }
                ui.surface(Elevation::Sunken).show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(64.0, 24.0)))
                        .show(|_| {});
                });
                ui.surface(Elevation::Raised).show(|ui| {
                    ui.sized(SizedBox::fixed(Size::new(64.0, 24.0)))
                        .show(|_| {});
                });
            });
        });
    }
}

#[test]
fn warm_trough_frames_and_theme_switches_allocate_nothing() {
    // Positive control: the global allocator counter observes a real allocation.
    let (planted, boxed) = allocations(|| Box::new(black_box(42_u64)));
    assert!(
        planted >= 1,
        "control: allocator counter must observe Box::new"
    );
    drop(boxed);

    let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
    unrooted.set_viewport(320, 480, 1.0);
    let themes = THEME_LIGHT.install(&mut unrooted.lease());
    let machined = themes.add_scheme(&mut unrooted.lease(), MACHINED_DARK);
    let titanium = themes.add_scheme(&mut unrooted.lease(), DARK_TITANIUM);
    let glacier = themes.add_palette(&mut unrooted.lease(), GLACIER);
    let plum = themes.add_palette(&mut unrooted.lease(), PLUM);
    let cloud = themes.add_palette(&mut unrooted.lease(), CLOUD);
    let cyan = themes.add_palette(&mut unrooted.lease(), CYAN);
    let rubber = themes.add_feel(&mut unrooted.lease(), &RUBBER);

    let mut phases = unrooted.root(themes.root(SteadyScreen));
    let mut delta = FrameDelta::with_capacity(DeltaCapacity {
        arena_bytes: 64 << 10,
        segments: 64,
        runs: 256,
        edits: 64,
        ids: 64,
    });

    // Cold frame + warm-up pass of every switch path so scratch buffers settle.
    let _ = phases.frame(true, &mut delta);
    delta.reset();
    let _ = themes.set_scheme(&mut phases.lease(), machined);
    let _ = phases.frame(false, &mut delta);
    delta.reset();
    let _ = themes.set_scheme(&mut phases.lease(), SchemeId::INSTALLED);
    let _ = phases.frame(false, &mut delta);
    delta.reset();
    let _ = themes.set_feel(&mut phases.lease(), rubber);
    let _ = phases.frame(false, &mut delta);
    delta.reset();
    let _ = themes.set_feel(&mut phases.lease(), FeelId::INSTALLED);
    let _ = phases.frame(false, &mut delta);
    delta.reset();

    // 1. Steady idle frame: 0 allocs, not shown.
    let (idle_allocs, idle_frame) = allocations(|| phases.frame(false, &mut delta));
    assert_eq!(idle_allocs, 0, "steady idle frame allocated {idle_allocs}");
    assert!(!idle_frame.shown);
    delta.reset();

    // 2. Warm scheme switches (CERAMIC_FIELD -> MACHINED_DARK -> DARK_TITANIUM -> CERAMIC_FIELD
    //    -> DARK_TITANIUM -> CERAMIC_FIELD): 0 allocs, 0 lanes run.
    //    MACHINED_DARK and DARK_TITANIUM share byte-identical chrome palette entries, so
    //    switching directly between them skips the redundant incremental palette upload
    //    (`!frame.shown`), while switching across light <-> dark emits (`frame.shown`).
    for (scheme, expect_shown) in [
        (machined, true),
        (titanium, false),
        (SchemeId::INSTALLED, true),
        (titanium, true),
        (SchemeId::INSTALLED, true),
    ] {
        let before = phases.visits();
        let (allocs, frame) = allocations(|| {
            assert!(themes.set_scheme(&mut phases.lease(), scheme));
            phases.frame(false, &mut delta)
        });
        assert_eq!(allocs, 0, "warm scheme switch allocated {allocs}");
        assert_eq!(frame.shown, expect_shown);
        assert_eq!(phases.visits().since(before), Visits::default());
        delta.reset();
    }

    // 3. Warm palette switches across all dual-row palettes: 0 allocs, 0 lanes run.
    for pal in [glacier, plum, cloud, cyan, PaletteId::INSTALLED] {
        let before = phases.visits();
        let (allocs, frame) = allocations(|| {
            assert!(themes.set_palette(&mut phases.lease(), pal));
            phases.frame(false, &mut delta)
        });
        assert_eq!(allocs, 0, "warm palette switch allocated {allocs}");
        assert!(frame.shown);
        assert_eq!(phases.visits().since(before), Visits::default());
        delta.reset();
    }

    // 4. Warm feel switches (TROUGH <-> RUBBER): 0 allocs, exact Paint visits (0 Build).
    let expected_paints = u64::try_from(Finish::ALL.len() + 2).expect("small count");
    for feel in [rubber, FeelId::INSTALLED, rubber, FeelId::INSTALLED] {
        let before = phases.visits();
        let (allocs, frame) = allocations(|| {
            assert!(themes.set_feel(&mut phases.lease(), feel));
            phases.frame(false, &mut delta)
        });
        assert_eq!(allocs, 0, "warm feel switch allocated {allocs}");
        assert!(frame.shown);
        let step = phases.visits().since(before);
        assert_eq!(step.lane(BUILD), 0);
        assert_eq!(step.lane(PAINT), expected_paints);
        delta.reset();
    }
}
