//! Headless verification of the F-397 1,000-key feel-switch proof in
//! `kui-app`'s real window loop (`Harness`, no native window).
//!
//! Proves offscreen what `crates/kui-proofs/src/bin/theme_switch.rs` measures on screen:
//! - Switching feel on the shared 1,000-key board repaints exactly 1,000 keys
//!   with 0 Build/Measure/Place/Props visits, changes the rendered pixels on
//!   the retained target, and restores identical pixels when switched back.
//! - Between switches, the window is idle and builds/presents nothing.
//! - Once warm, steady switches allocate 0 in app/core/widgets and in the
//!   renderer's own work (positive control: a planted allocation is counted).
//! - Under `metrics`, `CoreWindow::attach_timings` wired through
//!   `Harness::with_setup` receives real committed `FrameTimings` records, and
//!   `CoreWindow::set_frame_probe` (`before`, `after`, and `presented`) runs
//!   on the UI thread with zero full-frame and zero inter-switch settle
//!   allocations.

#[allow(dead_code)]
#[path = "../../kui-proofs/src/board.rs"]
mod board;

use board::{Board, KEYS, SWITCH, board_config};
use kui_app::testing::{Env, Harness};
use kui_core::phase::PAINT;
use kui_counters::alloc::{Counting, Snapshot};
use kui_render::regions::AllocRegion;
use kui_widgets::{Feel, FeelId, Palette, Root, Scheme, Theme};

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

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
#[derive(Default)]
struct ProbeCounters {
    pending: std::sync::atomic::AtomicU64,
    last_paint: std::sync::atomic::AtomicU64,
    last_frame: std::sync::atomic::AtomicU64,
    last_target: std::sync::atomic::AtomicU64,
    last_presented_frame: std::sync::atomic::AtomicU64,
    last_replanned: std::sync::atomic::AtomicBool,
    last_frame_allocs: std::sync::atomic::AtomicU64,
    last_settle_allocs: std::sync::atomic::AtomicU64,
    start_paint: std::sync::atomic::AtomicU64,
    start_allocs: std::sync::atomic::AtomicU64,
    prev_present_allocs: std::sync::atomic::AtomicU64,
    prev_present_valid: std::sync::atomic::AtomicBool,
}

#[cfg(feature = "metrics")]
fn build_test_probe(
    themes: kui_widgets::Themes,
    switch_feel: FeelId,
    counters: &std::sync::Arc<ProbeCounters>,
) -> kui_app::FrameProbe {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    let before_c = Arc::clone(counters);
    let after_c = Arc::clone(counters);
    let present_c = Arc::clone(counters);
    let mut applied = 0_u64;

    kui_app::FrameProbe {
        before: Box::new(move |lease, _frame_id, initial_target_ns, visits| {
            let seq = before_c.pending.load(Ordering::Acquire);
            if seq > applied {
                applied = seq;
                let before = Snapshot::now();
                let cur = before.region(AllocRegion::None as usize).allocs
                    + before.region(AllocRegion::Own as usize).allocs;
                if before_c.prev_present_valid.load(Ordering::Relaxed) {
                    before_c.last_settle_allocs.store(
                        cur.saturating_sub(before_c.prev_present_allocs.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                }
                let feel = if seq % 2 == 1 {
                    switch_feel
                } else {
                    FeelId::INSTALLED
                };
                assert!(themes.set_feel(lease, feel));
                before_c
                    .last_target
                    .store(initial_target_ns, Ordering::Relaxed);
                before_c
                    .start_paint
                    .store(visits.lane(PAINT), Ordering::Relaxed);
                before_c.start_allocs.store(cur, Ordering::Relaxed);
            }
        }),
        after: Box::new(move |frame_id, visits, presented| {
            assert!(presented, "feel switch must present");
            after_c.last_paint.store(
                visits
                    .lane(PAINT)
                    .saturating_sub(after_c.start_paint.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
            after_c.last_frame.store(frame_id, Ordering::Relaxed);
        }),
        presented: Some(Box::new(move |frame_id, replanned| {
            let after = Snapshot::now();
            let cur = after.region(AllocRegion::None as usize).allocs
                + after.region(AllocRegion::Own as usize).allocs;
            present_c.last_frame_allocs.store(
                cur.saturating_sub(present_c.start_allocs.load(Ordering::Relaxed)),
                Ordering::Relaxed,
            );
            present_c.prev_present_allocs.store(cur, Ordering::Relaxed);
            present_c.prev_present_valid.store(true, Ordering::Relaxed);
            present_c
                .last_presented_frame
                .store(frame_id, Ordering::Relaxed);
            present_c.last_replanned.store(replanned, Ordering::Relaxed);
        })),
    }
}

#[cfg(feature = "metrics")]
#[test]
fn frame_probe_and_attach_timings_record_commits_and_zero_full_frame_allocs() {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    use kui_app::WindowTimings;
    use kui_core::cells::Latest;
    use kui_frame::timings::FrameOutcome;

    let env = Env::PANEL;
    let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
    let mut attached: Option<Arc<WindowTimings>> = None;
    let mut harness = Harness::with_setup(env, board_config(), Root::new(Board), |core| {
        attached = Some(core.attach_timings(64));
    });
    let attached = attached.expect("setup attached a timings hub");
    assert!(
        Arc::ptr_eq(&attached, harness.timings()),
        "Harness::with_setup forwards the attached hub to the loop"
    );
    assert!(
        attached.ring().total_committed() >= 1,
        "initial settled frame commits to the attached hub"
    );

    let (themes, switch_feel) = harness.edit(|lease| {
        let themes = theme.install(lease);
        assert!(Root::<Board>::set_look(lease, themes.look()));
        let switch_feel = themes.add_feel(lease, &SWITCH);
        (themes, switch_feel)
    });
    harness.steps(8);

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

    let counters = Arc::new(ProbeCounters::default());
    counters.last_replanned.store(true, Ordering::Relaxed);
    counters
        .last_frame_allocs
        .store(u64::MAX, Ordering::Relaxed);
    counters
        .last_settle_allocs
        .store(u64::MAX, Ordering::Relaxed);
    harness
        .core_mut()
        .set_frame_probe(build_test_probe(themes, switch_feel, &counters));

    let committed_before = attached.ring().total_committed();
    // Warm up through the probe, then verify full-frame + settle allocs are 0.
    for seq in 1..=18_u64 {
        counters.pending.store(seq, Ordering::Release);
        trigger.store(seq);
        let step = harness.step();
        assert_eq!(step.frames, 1, "switch {seq} presented");
        assert_eq!(counters.last_paint.load(Ordering::Relaxed), KEYS as u64);
        let frame_id = counters.last_frame.load(Ordering::Relaxed);
        assert!(frame_id > 0);
        assert_eq!(
            counters.last_presented_frame.load(Ordering::Relaxed),
            frame_id,
            "FrameProbe::presented ran for the same frame"
        );
        assert!(!counters.last_replanned.load(Ordering::Relaxed));
        assert!(
            counters.last_target.load(Ordering::Relaxed) > 0,
            "initial target refresh stamp was delivered to before hook"
        );
    }
    assert_eq!(
        attached.ring().total_committed() - committed_before,
        18,
        "every switch frame committed to the attached WindowTimings ring"
    );
    let mut records = Vec::new();
    attached.ring().latest(4, &mut records);
    let newest = records.last().expect("at least one committed record");
    assert_eq!(newest.frame_id, counters.last_frame.load(Ordering::Relaxed));
    assert_eq!(newest.outcome, FrameOutcome::Submitted);
    assert!(newest.ui_ns().is_some());

    assert_eq!(
        counters.last_frame_allocs.load(Ordering::Relaxed),
        0,
        "steady full switch frame (before -> presented_call) allocates 0"
    );
    assert_eq!(
        counters.last_settle_allocs.load(Ordering::Relaxed),
        0,
        "inter-switch settle (commit_frame + amend_presented + wake) allocates 0"
    );
    assert_eq!(harness.core().counts().replans(), 0);
    harness.assert_idle(16);
}
