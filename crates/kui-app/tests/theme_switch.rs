//! Headless verification of the F-397 1,000-key feel-switch proof in
//! `kui-app`'s real window loop (`Harness`, no native window).
//!
//! Proves offscreen what `examples/theme_switch.rs` measures on screen:
//! - Switching feel on the 1,000-key board repaints exactly 1,000 keys with
//!   0 Build/Measure visits, changes the rendered pixels on the retained
//!   target, and restores identical pixels when switched back.
//! - Between switches, the window is idle and builds/presents nothing.
//! - Once warm, steady switches allocate 0 in app/core/widgets and in the
//!   renderer's own work (positive control: a planted allocation is counted).
//! - Under `metrics`, `CoreWindow::set_frame_probe` runs on the build thread
//!   with zero allocations, and `CoreWindow::attach_timings` round-trips.

use kui_app::testing::{Env, Harness};
use kui_core::layout::Flex;
use kui_core::paint::CornerRadii;
use kui_core::phase::{Config, PAINT, Rd, lane};
use kui_counters::alloc::{Counting, Snapshot};
use kui_render::regions::AllocRegion;
use kui_widgets::feel::Recipe;
use kui_widgets::{
    Button, Component, Feel, FeelId, Finish, Look, Palette, Part, Root, Scheme, Theme, Ui,
};

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

const KEYS: usize = 1_000;
const ROW: usize = 40;
const PRIMARY_EVERY: usize = 10;

static SWITCH_KEY: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
};
static SWITCH_DOME: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*Feel::RUBBER.recipe(Part::Key, Finish::Primary)
};
static SWITCH_RING: Recipe = Recipe {
    radius: CornerRadii::all(6.0),
    ..*Feel::RUBBER.recipe(Part::FocusRing, Finish::Neutral)
};
static SWITCH: Feel = Feel::RUBBER
    .derive("headless switch")
    .part(Part::Key, &SWITCH_KEY)
    .with(Part::Key, Finish::Primary, &SWITCH_DOME)
    .part(Part::FocusRing, &SWITCH_RING);

#[derive(PartialEq)]
struct Board;

impl Component for Board {
    fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
        // `Harness::with_config` settles its initial frame before `harness.edit`
        // can install the theme and call `Root::set_look`.
        if ui.current_look() == Look::BARE {
            return;
        }
        ui.column(Flex::column().gap(4.0), |ui| {
            for row in 0..KEYS / ROW {
                ui.key(row as u64).row(Flex::row().gap(4.0), |ui| {
                    for i in row * ROW..(row + 1) * ROW {
                        let finish = if i % PRIMARY_EVERY == 0 {
                            Finish::Primary
                        } else {
                            Finish::Neutral
                        };
                        ui.key(i as u64).add(Button::new(()).finish(finish));
                    }
                });
            }
        });
    }
}

fn board_config() -> Config {
    Config {
        nodes: 2 * KEYS,
        rows: 64,
        ..Config::default()
    }
}

/// The 1,000-key board through `Harness` with pixels: switching feel repaints
/// exactly 1,000 keys and changes glass pixels, switching back restores exact
/// pixels, idle refreshes draw nothing, and warm switches allocate nothing.
#[test]
fn a_1000_key_feel_switch_paints_1000_idles_quietly_and_allocates_nothing() {
    let before_ctrl = Snapshot::now();
    drop(std::hint::black_box(Box::new(0_u64)));
    assert_eq!(
        Snapshot::now().since(before_ctrl).allocs(),
        1,
        "positive control: planted allocation must be counted"
    );

    let env = Env::PANEL.with_pixels();
    let mut harness = Harness::with_config(env, board_config(), Root::new(Board));
    let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
    let (themes, switch_feel) = harness.edit(|lease| {
        let themes = theme.install(lease);
        assert!(Root::<Board>::set_look(lease, themes.look()));
        let switch_feel = themes.add_feel(lease, &SWITCH);
        (themes, switch_feel)
    });
    harness.steps(8);
    let rubber_pixels = harness.pixels();

    // Switch to SWITCH: pixels must differ (positive control).
    harness.edit(|lease| assert!(themes.set_feel(lease, switch_feel)));
    let step = harness.step();
    assert_eq!(step.frames, 1, "feel switch presents one frame");
    assert_eq!(step.visits.lane(PAINT), KEYS as u64, "every key painted");
    assert_eq!(
        step.visits.nodes_visited(),
        KEYS as u64,
        "no other lane runs on a feel switch"
    );
    let switch_pixels = harness.pixels();
    assert_ne!(
        rubber_pixels, switch_pixels,
        "positive control: switching feel must change rendered pixels"
    );

    // Switch back to RUBBER: pixels return identically.
    harness.edit(|lease| assert!(themes.set_feel(lease, FeelId::INSTALLED)));
    let step = harness.step();
    assert_eq!(step.frames, 1);
    assert_eq!(step.visits.lane(PAINT), KEYS as u64);
    assert_eq!(
        harness.pixels(),
        rubber_pixels,
        "switch back restores exact pixels"
    );

    // Idle floor between switches: 32 refreshes build and present nothing.
    harness.assert_idle(32);

    // Warm-up + steady zero-allocation floor (app + renderer own work = 0).
    let mut flipped = false;
    let counts = harness.assert_no_allocs(12, |h| {
        flipped = !flipped;
        let target = if flipped {
            switch_feel
        } else {
            FeelId::INSTALLED
        };
        let changed = h.edit(|lease| themes.set_feel(lease, target));
        assert!(changed, "every switch alternates feel");
    });
    assert_eq!(counts.region(AllocRegion::None as usize).allocs, 0);
    assert_eq!(counts.region(AllocRegion::Own as usize).allocs, 0);

    // Idle again after the steady burst.
    harness.assert_idle(16);
}

#[cfg(feature = "metrics")]
#[test]
fn frame_probe_runs_around_each_build_and_attach_timings_creates_a_ring() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    use kui_app::FrameProbe;
    use kui_core::cells::Latest;

    let env = Env::PANEL;
    let mut harness = Harness::with_config(env, board_config(), Root::new(Board));
    let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
    let (themes, switch_feel) = harness.edit(|lease| {
        let themes = theme.install(lease);
        assert!(Root::<Board>::set_look(lease, themes.look()));
        let switch_feel = themes.add_feel(lease, &SWITCH);
        (themes, switch_feel)
    });
    harness.steps(8);

    // Verify `attach_timings` produces a live ring (separate from the harness's own hub).
    let attached = harness.core_mut().attach_timings(32);
    assert_eq!(attached.ring().total_committed(), 0);

    let (wake_cell, mut trigger) = Latest::new(harness.core().changes(), 0_u64);
    kui_core::state! {
        struct Keep {
            _cell: Latest<u64>,
        }
    }
    harness.edit(|lease| {
        lease.insert_state(|_| Keep { _cell: wake_cell });
    });
    harness.steps(4);

    let pending = Arc::new(AtomicU64::new(0));
    let last_paint = Arc::new(AtomicU64::new(0));
    let last_frame = Arc::new(AtomicU64::new(0));
    let last_allocs = Arc::new(AtomicU64::new(u64::MAX));

    let b_pending = Arc::clone(&pending);
    let a_paint = Arc::clone(&last_paint);
    let a_frame = Arc::clone(&last_frame);
    let a_allocs = Arc::clone(&last_allocs);
    let start_paint = Arc::new(AtomicU64::new(0));
    let start_allocs = Arc::new(AtomicU64::new(0));
    let b_start_paint = Arc::clone(&start_paint);
    let b_start_allocs = Arc::clone(&start_allocs);
    let mut applied = 0_u64;

    harness.core_mut().set_frame_probe(FrameProbe {
        before: Box::new(move |lease, _frame_id, visits| {
            let seq = b_pending.load(Ordering::Acquire);
            if seq > applied {
                applied = seq;
                let before = Snapshot::now();
                let feel = if seq % 2 == 1 {
                    switch_feel
                } else {
                    FeelId::INSTALLED
                };
                assert!(themes.set_feel(lease, feel));
                b_start_paint.store(visits.lane(PAINT), Ordering::Relaxed);
                b_start_allocs.store(
                    before.region(AllocRegion::None as usize).allocs
                        + before.region(AllocRegion::Own as usize).allocs,
                    Ordering::Relaxed,
                );
            }
        }),
        after: Box::new(move |frame_id, visits, presented| {
            assert!(presented, "feel switch must present");
            let after = Snapshot::now();
            let used = (after.region(AllocRegion::None as usize).allocs
                + after.region(AllocRegion::Own as usize).allocs)
                .saturating_sub(start_allocs.load(Ordering::Relaxed));
            a_paint.store(
                visits
                    .lane(PAINT)
                    .saturating_sub(start_paint.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
            a_frame.store(frame_id, Ordering::Relaxed);
            a_allocs.store(used, Ordering::Relaxed);
        }),
    });

    // Warm up through the probe, then verify a steady switch allocates 0.
    for seq in 1..=18_u64 {
        pending.store(seq, Ordering::Release);
        trigger.store(seq);
        let step = harness.step();
        assert_eq!(step.frames, 1, "switch {seq} presented");
        assert_eq!(last_paint.load(Ordering::Relaxed), KEYS as u64);
        assert!(last_frame.load(Ordering::Relaxed) > 0);
    }
    assert_eq!(
        last_allocs.load(Ordering::Relaxed),
        0,
        "steady feel switch through FrameProbe allocates 0"
    );
    harness.assert_idle(16);
}
