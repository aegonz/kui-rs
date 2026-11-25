//! A 1,000-key board switching feel on screen (ADR-055, WT1c / F-397 window
//! proof).
//!
//! Launch on a quiet machine through the owner-priority wrapper:
//!
//! ```text
//! tools/at-owner-priority.sh \
//!   cargo run -p kui-app --release --features metrics --example theme_switch
//! ```
//!
//! It drives itself and needs no one at the screen: it opens one window
//! holding 1,000 `Button` keys (25 rows of 40, one in ten `Finish::Primary`,
//! under `Scheme::DARK_TITANIUM`, `Palette::PERSIMMON` and `Feel::RUBBER`),
//! waits for the initial frame to present, runs 16 warm-up feel switches
//! (`Rubber` ↔ `SWITCH`, squarer corners in the same layout statics), then
//! runs 40 measured switches separated by idle gaps, waits a 2 s quiet idle
//! tail, prints `judge()` results, and closes its own window.
//!
//! ## Pre-registered bars (ADR-055 §5, `evidence/wt1c/window/PLAN.md`)
//!
//! Every bar below is judged across all 40 measured switches:
//! - **One-period switch & zero missed refreshes:** every measured switch
//!   frame's UI produce span (`ProduceStart -> Published`) and full build +
//!   present span (`ProduceStart -> PresentCalled`) is at most one native
//!   display period (`native_period_ns`), its exact drawable presentation time
//!   hits its planned refresh (`presented_ns <= link_target + native_period_ns / 2`),
//!   and `presented_ns - req_ns <= native_period_ns` (built and presented
//!   within one display period of its aligned request).
//! - **Idle draws nothing:** across every inter-switch idle gap and the 2 s
//!   idle tail after the final switch, `0` frames are built and `0` frames
//!   are presented.
//! - **Zero steady-frame allocations:** measured on the UI thread across
//!   `Themes::set_feel` + `Phases::frame` + `WindowRenderer::apply` +
//!   `WindowRenderer::render` via `kui_counters::alloc::Counting` tagged with
//!   `kui_render::regions::current_index`: every measured switch allocates `0`
//!   in `AllocRegion::None` (app/core/widgets) and `0` in `AllocRegion::Own`
//!   (renderer own work). (`AllocRegion::Wgpu` is printed for transparency,
//!   matching `kui_app::testing::floors`.)
//! - **Positive control (1,000-key repaint):** every measured switch ran
//!   `Paint` on exactly 1,000 nodes, `0` nodes in every other lane, and
//!   presented.
//!
//! ## INVALID rules (exit 2 — run does not count)
//!
//! The run does not count when:
//! - the counting allocator positive control fails (a planted `Box` is not
//!   counted);
//! - the window fails to present its initial frame within 5 s or reports a
//!   zero `native_period_ns` (not visible or display period unreadable);
//! - any switch times out (> 2 s without building and presenting — e.g. the
//!   window became occluded);
//! - any measured switch frame has `outcome != FrameOutcome::Submitted`,
//!   `link_target == 0`, or `presented_source != PresentedSource::DrawablePresentedTime`;
//! - the driver thread's sleep ran more than 50 ms behind schedule (machine
//!   not quiet or App Nap);
//! - fewer than 40 measured switches completed.
//!
//! Exit status: `0` on PASS, `1` on FAIL, `2` on INVALID or if the window
//! failed to open.

use std::time::Duration;

use kui_counters::alloc::Counting;
use kui_frame::timings::{FrameOutcome, PresentedSource};

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

/// The keys on the board: 25 rows of 40, matching `kui_widgets::ab::KEYS`.
const KEYS: usize = 1_000;
/// Warm-up switches before measurement starts (matching `ALLOC_WARM_UP`).
const WARM_UP: usize = 16;
/// Measured feel switches (20 pairs of Rubber -> Switch -> Rubber).
const MEASURED: usize = 40;
/// Maximum driver sleep lateness before a run is judged INVALID (quiet rule).
const MAX_LATE: Duration = Duration::from_millis(50);

/// Exit statuses (mirroring `covered_feed`).
const PASS: u8 = 0;
const FAIL: u8 = 1;
const INVALID: u8 = 2;

/// One measured switch frame's timing, visits, and UI-thread allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SwitchSample {
    index: usize,
    frame_id: u64,
    req_ns: u64,
    ui_ns: u64,
    build_to_present_ns: u64,
    link_target: u64,
    presented_ns: u64,
    presented_source: PresentedSource,
    outcome: FrameOutcome,
    native_period_ns: u64,
    paint_visits: u64,
    other_visits: u64,
    changed: bool,
    presented: bool,
    app_allocs: u64,
    own_allocs: u64,
    wgpu_allocs: u64,
}

/// Complete run outcome judged against the pre-registered bars.
#[derive(Debug, Default)]
struct Outcome {
    alloc_control_ok: bool,
    visible: bool,
    native_period_ns: u64,
    timed_out: u64,
    max_late: Duration,
    idle_builds: u64,
    idle_frames: u64,
    tail_builds: u64,
    tail_frames: u64,
    samples: Vec<SwitchSample>,
}

const fn verdict(pass: bool) -> &'static str {
    if pass { "PASS" } else { "FAIL" }
}

fn ns_to_ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// Check INVALID rules on `outcome`; prints each violation and returns whether
/// the run counts.
fn check_valid(outcome: &Outcome) -> bool {
    let mut valid = true;
    if !outcome.alloc_control_ok {
        println!("INVALID: counting allocator positive control failed");
        valid = false;
    }
    if !outcome.visible || outcome.native_period_ns == 0 {
        println!(
            "INVALID: window was not visible or reported native_period_ns={}",
            outcome.native_period_ns
        );
        valid = false;
    }
    if outcome.timed_out > 0 {
        println!("INVALID: {} switches timed out", outcome.timed_out);
        valid = false;
    }
    if outcome.max_late > MAX_LATE {
        println!(
            "INVALID: driver schedule ran {:.1} ms late (max {} ms)",
            outcome.max_late.as_secs_f64() * 1e3,
            MAX_LATE.as_millis()
        );
        valid = false;
    }
    if outcome.samples.len() != MEASURED {
        println!(
            "INVALID: collected {} of {MEASURED} measured switches",
            outcome.samples.len()
        );
        valid = false;
    }
    let bad_timing = outcome
        .samples
        .iter()
        .filter(|s| {
            s.outcome != FrameOutcome::Submitted
                || s.link_target == 0
                || s.presented_source != PresentedSource::DrawablePresentedTime
                || s.native_period_ns == 0
        })
        .count();
    if bad_timing > 0 {
        println!(
            "INVALID: {bad_timing} measured switches lacked exact drawable presentation timing"
        );
        valid = false;
    }
    valid
}

/// Judge `outcome` against the pre-registered bars and print a summary.
/// Returns `PASS` (0), `FAIL` (1), or `INVALID` (2).
fn judge(outcome: &Outcome) -> u8 {
    let valid = check_valid(outcome);

    let mut max_ui_ns = 0_u64;
    let mut max_b2p_ns = 0_u64;
    let mut max_req_to_glass_ns = 0_u64;
    let mut missed_refreshes = 0_usize;
    let mut over_period = 0_usize;
    let mut total_app_allocs = 0_u64;
    let mut total_own_allocs = 0_u64;
    let mut total_wgpu_allocs = 0_u64;
    let mut bad_control = 0_usize;

    for s in &outcome.samples {
        let period = s.native_period_ns.max(1);
        let req_to_glass = s.presented_ns.saturating_sub(s.req_ns);
        max_ui_ns = max_ui_ns.max(s.ui_ns);
        max_b2p_ns = max_b2p_ns.max(s.build_to_present_ns);
        max_req_to_glass_ns = max_req_to_glass_ns.max(req_to_glass);
        if s.presented_ns > s.link_target.saturating_add(period / 2) {
            missed_refreshes += 1;
        }
        if s.ui_ns > period || s.build_to_present_ns > period || req_to_glass > period {
            over_period += 1;
        }
        total_app_allocs += s.app_allocs;
        total_own_allocs += s.own_allocs;
        total_wgpu_allocs += s.wgpu_allocs;
        if !s.changed || !s.presented || s.paint_visits != KEYS as u64 || s.other_visits != 0 {
            bad_control += 1;
        }
    }

    let period_ms = ns_to_ms(outcome.native_period_ns);
    let hz = if outcome.native_period_ns > 0 {
        1e9 / outcome.native_period_ns as f64
    } else {
        0.0
    };
    let period_pass = !outcome.samples.is_empty() && missed_refreshes == 0 && over_period == 0;
    println!(
        "bar one-period switch (display {period_ms:.3} ms / {hz:.2} Hz): max ui {:.3} ms, \
         max build+present {:.3} ms, max req->glass {:.3} ms, missed refreshes \
         {missed_refreshes}, over-period {over_period}: {}",
        ns_to_ms(max_ui_ns),
        ns_to_ms(max_b2p_ns),
        ns_to_ms(max_req_to_glass_ns),
        verdict(period_pass)
    );

    let idle_total_builds = outcome.idle_builds + outcome.tail_builds;
    let idle_total_frames = outcome.idle_frames + outcome.tail_frames;
    let idle_pass = idle_total_builds == 0 && idle_total_frames == 0;
    println!(
        "bar idle draws nothing: inter-switch {} builds / {} frames, 2s tail {} builds / {} \
         frames: {}",
        outcome.idle_builds,
        outcome.idle_frames,
        outcome.tail_builds,
        outcome.tail_frames,
        verdict(idle_pass)
    );

    let alloc_pass = total_app_allocs == 0 && total_own_allocs == 0;
    println!(
        "bar steady allocs: app {total_app_allocs}, own {total_own_allocs} (wgpu \
         {total_wgpu_allocs}, not held): {}",
        verdict(alloc_pass)
    );

    let control_pass = !outcome.samples.is_empty() && bad_control == 0;
    println!(
        "bar positive control (Paint={KEYS}, other=0, presented): {bad_control} mismatches: {}",
        verdict(control_pass)
    );

    if !valid {
        println!("result: INVALID (the run does not count)");
        INVALID
    } else if period_pass && idle_pass && alloc_pass && control_pass {
        println!("result: PASS");
        PASS
    } else {
        println!("result: FAIL");
        FAIL
    }
}

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    proof::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("theme_switch: macOS only");
    std::process::ExitCode::from(INVALID)
}

#[cfg(target_os = "macos")]
mod proof {
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use block2_06::RcBlock;
    use kui_app::{CoreWindow, FrameProbe, WindowCounts, WindowOptions, WindowTimings, run};
    use kui_core::cells::{Latest, LatestTx};
    use kui_core::layout::Flex;
    use kui_core::paint::CornerRadii;
    use kui_core::phase::{Config, PAINT, Rd, lane};
    use kui_counters::alloc::Snapshot;
    use kui_frame::timings::{
        FrameOutcome, FrameStage, FrameTimings, PresentedSource, instant_from_stamp_ns, stamp_ns,
    };
    use kui_render::regions::AllocRegion;
    use kui_types::Size;
    use kui_widgets::feel::Recipe;
    use kui_widgets::{
        Button, Component, Feel, FeelId, Finish, Palette, Part, Root, Scheme, Theme, Themes, Ui,
    };
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::{NSApplication, NSWindow};
    use objc2_foundation_03::NSOperationQueue;

    use super::{
        FAIL, INVALID, KEYS, MEASURED, Outcome, PASS, SwitchSample, WARM_UP, judge, ns_to_ms,
    };

    /// Window title, used to locate our own window on the main thread for close.
    const TITLE: &str = "kui: theme switch (drives itself)";

    const MS: Duration = Duration::from_millis(1);
    const S: Duration = Duration::from_secs(1);

    /// Keys per row (25 rows of 40 = 1,000 keys, matching `kui_widgets::ab`).
    const ROW: usize = 40;
    /// Every tenth key is `Finish::Primary`.
    const PRIMARY_EVERY: usize = 10;

    /// Total switches (warm-up + measured).
    const TOTAL_SWITCHES: usize = WARM_UP + MEASURED;
    /// Wait at most this long for the initial frame to present.
    const VISIBLE_TIMEOUT: Duration = Duration::from_secs(5);
    /// Wait at most this long for a switch to build and present.
    const SWITCH_TIMEOUT: Duration = Duration::from_secs(2);
    /// Wait at most this long for Metal's presented callback to amend the ring.
    const PRESENTED_TIMEOUT: Duration = Duration::from_millis(250);
    /// Idle periods between measured switches (aligned to refresh edges).
    const IDLE_PERIODS: u64 = 12;
    /// Quiet idle tail after the last measured switch.
    const IDLE_TAIL: Duration = Duration::from_secs(2);
    /// Ring capacity for `WindowTimings` (holds initial + all warm-up + measured frames).
    const TIMINGS_RING: usize = 256;

    /// Rubber's key with squarer corners (same layout statics as `Feel::RUBBER`).
    static SWITCH_KEY: Recipe = Recipe {
        radius: CornerRadii::all(6.0),
        ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
    };
    /// Rubber's primary dome with squarer corners.
    static SWITCH_DOME: Recipe = Recipe {
        radius: CornerRadii::all(6.0),
        ..*Feel::RUBBER.recipe(Part::Key, Finish::Primary)
    };
    /// Rubber's focus ring with squarer corners.
    static SWITCH_RING: Recipe = Recipe {
        radius: CornerRadii::all(6.0),
        ..*Feel::RUBBER.recipe(Part::FocusRing, Finish::Neutral)
    };
    /// Second feel differing in every key/ring recipe with identical layout statics.
    static SWITCH: Feel = Feel::RUBBER
        .derive("window proof switch")
        .part(Part::Key, &SWITCH_KEY)
        .with(Part::Key, Finish::Primary, &SWITCH_DOME)
        .part(Part::FocusRing, &SWITCH_RING);

    /// The 1,000-key board (25 rows × 40 keys, ~1,356 × 846 points).
    #[derive(PartialEq)]
    struct Board;

    impl Component for Board {
        fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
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

    kui_core::state! {
        /// Holds the off-thread wake cell alive for the window's lifetime.
        struct WakeCell {
            _seq: Latest<u64>,
        }
    }

    /// Pre-allocated per-switch slot written once by the UI thread and read by the driver.
    #[derive(Default)]
    struct SampleSlot {
        frame_id: AtomicU64,
        paint_visits: AtomicU64,
        other_visits: AtomicU64,
        app_allocs: AtomicU64,
        own_allocs: AtomicU64,
        wgpu_allocs: AtomicU64,
        changed: AtomicBool,
        presented: AtomicBool,
        done: AtomicBool,
    }

    /// Lock-free, allocation-free handoff between driver thread and UI thread.
    struct Shared {
        pending_seq: AtomicU64,
        slots: Box<[SampleSlot]>,
    }

    impl Shared {
        fn new() -> Self {
            let slots = (0..TOTAL_SWITCHES)
                .map(|_| SampleSlot::default())
                .collect::<Vec<_>>()
                .into_boxed_slice();
            Self {
                pending_seq: AtomicU64::new(0),
                slots,
            }
        }
    }

    /// Single-UI-thread scratch shared between `before` and `after` probe hooks.
    struct Active {
        slot: AtomicUsize,
        visits_paint: AtomicU64,
        visits_total: AtomicU64,
        alloc_app: AtomicU64,
        alloc_own: AtomicU64,
        alloc_wgpu: AtomicU64,
        changed: AtomicBool,
    }

    impl Active {
        const fn new() -> Self {
            Self {
                slot: AtomicUsize::new(usize::MAX),
                visits_paint: AtomicU64::new(0),
                visits_total: AtomicU64::new(0),
                alloc_app: AtomicU64::new(0),
                alloc_own: AtomicU64::new(0),
                alloc_wgpu: AtomicU64::new(0),
                changed: AtomicBool::new(false),
            }
        }
    }

    /// Run `work` on our proof window on the AppKit main thread.
    fn on_main(work: fn(&NSWindow)) {
        let block = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            for window in NSApplication::sharedApplication(mtm).windows().iter() {
                if window.title().to_string() == TITLE {
                    work(&window);
                }
            }
        });
        // SAFETY: `work` is a plain `fn(&NSWindow)`, which is `Send`.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct Reading {
        builds: u64,
        frames: u64,
    }

    impl Reading {
        fn of(counts: &WindowCounts) -> Self {
            Self {
                builds: counts.builds(),
                frames: counts.frames(),
            }
        }

        const fn since(self, earlier: Self) -> Self {
            Self {
                builds: self.builds - earlier.builds,
                frames: self.frames - earlier.frames,
            }
        }
    }

    struct Driver {
        counts: Arc<WindowCounts>,
        timings: Arc<WindowTimings>,
        shared: Arc<Shared>,
        trigger: LatestTx<u64>,
        status: Arc<AtomicU8>,
        ring_buf: Vec<FrameTimings>,
        max_late: Duration,
    }

    impl Driver {
        /// Sleep until `at`, halving down to 1 ms to avoid macOS timer coalescing.
        fn sleep_until(&mut self, at: Instant) {
            while let Some(left) = at.checked_duration_since(Instant::now()) {
                if left > MS {
                    thread::sleep(left / 2);
                } else {
                    thread::sleep(left);
                    break;
                }
            }
            self.max_late = self
                .max_late
                .max(Instant::now().saturating_duration_since(at));
        }

        /// Find `frame_id` in the timings ring.
        fn find_frame(&mut self, frame_id: u64) -> Option<FrameTimings> {
            self.ring_buf.clear();
            self.timings.ring().latest(TIMINGS_RING, &mut self.ring_buf);
            self.ring_buf
                .iter()
                .rev()
                .find(|r| r.frame_id == frame_id)
                .copied()
        }

        /// Wait for the initial visible frame and read the display's native period.
        fn wait_visible(&mut self) -> Option<(u64, u64)> {
            let start = Instant::now();
            while start.elapsed() < VISIBLE_TIMEOUT {
                self.ring_buf.clear();
                self.timings.ring().latest(TIMINGS_RING, &mut self.ring_buf);
                if let Some(first) = self.ring_buf.iter().find(|r| {
                    r.outcome == FrameOutcome::Submitted
                        && r.native_period_ns > 0
                        && r.presented_source == PresentedSource::DrawablePresentedTime
                }) {
                    return Some((first.native_period_ns, first.presented_ns));
                }
                thread::sleep(5 * MS);
            }
            None
        }

        /// Trigger switch `seq` (1-based) and wait for its UI probe slot and drawable timing.
        fn trigger_switch(&mut self, seq: usize) -> Option<(u64, &SampleSlot, FrameTimings)> {
            let slot_idx = seq - 1;
            let req_ns = stamp_ns(Instant::now());
            self.shared.pending_seq.store(seq as u64, Ordering::Release);
            self.trigger.store(seq as u64);

            let start = Instant::now();
            while !self.shared.slots[slot_idx].done.load(Ordering::Acquire) {
                if start.elapsed() > SWITCH_TIMEOUT {
                    return None;
                }
                thread::sleep(MS);
            }
            let frame_id = self.shared.slots[slot_idx].frame_id.load(Ordering::Relaxed);

            // Wait for `WindowLoop` to commit the frame and amend its Metal presented time.
            let amend_start = Instant::now();
            let mut latest = None;
            while amend_start.elapsed() < PRESENTED_TIMEOUT {
                if let Some(rec) = self.find_frame(frame_id) {
                    latest = Some(rec);
                    if rec.presented_source == PresentedSource::DrawablePresentedTime {
                        break;
                    }
                }
                thread::sleep(2 * MS);
            }
            let record = latest?;
            Some((req_ns, &self.shared.slots[slot_idx], record))
        }

        /// Execute the 40 measured switches separated by aligned idle gaps.
        fn run_measured(
            &mut self,
            native_period_ns: u64,
            last_presented_ns: &mut u64,
            outcome: &mut Outcome,
        ) {
            let period = Duration::from_nanos(native_period_ns);
            for m in 0..MEASURED {
                let seq = WARM_UP + m + 1;

                // Measure idle quietness across the inter-switch gap: wait 3 refreshes
                // after the last present so the link stops, then observe the remaining
                // gap until the aligned request instant.
                let settle_delay = (period * 3).max(Duration::from_millis(25));
                thread::sleep(settle_delay);
                let idle_before = Reading::of(&self.counts);

                // Align request to ~10% into a fresh refresh slot well after the idle gap.
                let now_ns = stamp_ns(Instant::now());
                let min_target_ns = now_ns.saturating_add(native_period_ns * IDLE_PERIODS);
                let periods_ahead = min_target_ns
                    .saturating_sub(*last_presented_ns)
                    .div_ceil(native_period_ns);
                let aligned_ns = last_presented_ns
                    .saturating_add(periods_ahead.saturating_mul(native_period_ns))
                    .saturating_add(native_period_ns / 10);
                if let Some(at) = instant_from_stamp_ns(aligned_ns) {
                    self.sleep_until(at);
                } else {
                    thread::sleep(period * IDLE_PERIODS as u32);
                }
                let idle_step = Reading::of(&self.counts).since(idle_before);
                outcome.idle_builds += idle_step.builds;
                outcome.idle_frames += idle_step.frames;

                let Some((req_ns, slot, rec)) = self.trigger_switch(seq) else {
                    outcome.timed_out += 1;
                    println!("INVALID: measured switch {m} timed out");
                    break;
                };
                if rec.presented_ns > 0 {
                    *last_presented_ns = rec.presented_ns;
                }
                let sample = SwitchSample {
                    index: m,
                    frame_id: rec.frame_id,
                    req_ns,
                    ui_ns: rec.ui_ns().unwrap_or(u64::MAX),
                    build_to_present_ns: rec
                        .span_ns(FrameStage::ProduceStart, FrameStage::PresentCalled)
                        .unwrap_or(u64::MAX),
                    link_target: rec.link_target,
                    presented_ns: rec.presented_ns,
                    presented_source: rec.presented_source,
                    outcome: rec.outcome,
                    native_period_ns: rec.native_period_ns,
                    paint_visits: slot.paint_visits.load(Ordering::Relaxed),
                    other_visits: slot.other_visits.load(Ordering::Relaxed),
                    changed: slot.changed.load(Ordering::Relaxed),
                    presented: slot.presented.load(Ordering::Relaxed),
                    app_allocs: slot.app_allocs.load(Ordering::Relaxed),
                    own_allocs: slot.own_allocs.load(Ordering::Relaxed),
                    wgpu_allocs: slot.wgpu_allocs.load(Ordering::Relaxed),
                };
                let req_to_glass = sample.presented_ns.saturating_sub(sample.req_ns);
                let target_err_ms =
                    (sample.presented_ns as i128 - sample.link_target as i128) as f64 / 1e6;
                println!(
                    "switch {m:2} (frame {:3}): ui {:.3} ms, build+present {:.3} ms, req->glass \
                     {:.3} ms, err {target_err_ms:+.3} ms, paint {}, other {}, allocs \
                     {}/{}/{} (app/own/wgpu), {:?}",
                    sample.frame_id,
                    ns_to_ms(sample.ui_ns),
                    ns_to_ms(sample.build_to_present_ns),
                    ns_to_ms(req_to_glass),
                    sample.paint_visits,
                    sample.other_visits,
                    sample.app_allocs,
                    sample.own_allocs,
                    sample.wgpu_allocs,
                    sample.presented_source,
                );
                outcome.samples.push(sample);
            }
        }

        fn run(mut self) -> ! {
            println!(
                "theme_switch: pre-registered bars: 1,000-key feel switch ({WARM_UP} warm-up, \
                 {MEASURED} measured) built & presented within 1 native display period with 0 \
                 missed refreshes; idle draws 0 between switches and over 2s tail; steady \
                 UI-thread allocs = 0 (app + own); Paint visits = {KEYS}, other lanes = 0"
            );

            // Positive control: verify the counting global allocator is live.
            let before = Snapshot::now();
            drop(std::hint::black_box(Box::new(0_u64)));
            let alloc_control_ok = Snapshot::now().since(before).allocs() == 1;

            let mut outcome = Outcome {
                alloc_control_ok,
                ..Outcome::default()
            };

            let Some((native_period_ns, mut last_presented_ns)) = self.wait_visible() else {
                println!(
                    "INVALID: window presented no initial frame with drawable timing within {}s",
                    VISIBLE_TIMEOUT.as_secs()
                );
                let status = judge(&outcome);
                self.close(status);
            };
            outcome.visible = true;
            outcome.native_period_ns = native_period_ns;
            println!(
                "display: native period {:.3} ms ({:.2} Hz); initial frame presented; \
                 running {WARM_UP} warm-up switches",
                ns_to_ms(native_period_ns),
                1e9 / native_period_ns as f64
            );

            // Warm-up phase (not judged on timing/allocs, must not time out).
            for w in 1..=WARM_UP {
                thread::sleep(Duration::from_millis(80));
                match self.trigger_switch(w) {
                    Some((_, _, rec)) => {
                        if rec.presented_ns > 0 {
                            last_presented_ns = rec.presented_ns;
                        }
                    }
                    None => {
                        outcome.timed_out += 1;
                        println!("INVALID: warm-up switch {w} timed out");
                        outcome.max_late = self.max_late;
                        let status = judge(&outcome);
                        self.close(status);
                    }
                }
            }
            // Let the link stop completely after warm-up before measured switches.
            thread::sleep(Duration::from_millis(250));
            // Reset lateness tracking for the measured phase.
            self.max_late = Duration::ZERO;

            self.run_measured(native_period_ns, &mut last_presented_ns, &mut outcome);

            // Dedicated 2 s quiet idle tail after the last switch settles.
            thread::sleep(Duration::from_millis(200));
            let tail_before = Reading::of(&self.counts);
            thread::sleep(IDLE_TAIL);
            let tail_step = Reading::of(&self.counts).since(tail_before);
            outcome.tail_builds = tail_step.builds;
            outcome.tail_frames = tail_step.frames;
            outcome.max_late = self.max_late;

            let status = judge(&outcome);
            self.close(status);
        }

        fn close(&self, status: u8) -> ! {
            self.status.store(status, Ordering::Relaxed);
            on_main(|window| window.performClose(None));
            thread::sleep(15 * S);
            eprintln!("theme_switch: window did not close; exiting");
            std::process::exit(i32::from(status));
        }
    }

    fn make_probe(themes: Themes, switch_feel: FeelId, shared: Arc<Shared>) -> FrameProbe {
        let active = Arc::new(Active::new());
        let before_shared = Arc::clone(&shared);
        let before_active = Arc::clone(&active);
        let after_shared = shared;
        let after_active = active;
        let mut applied_seq = 0_u64;

        FrameProbe {
            before: Box::new(move |lease, _frame_id, visits| {
                let seq = before_shared.pending_seq.load(Ordering::Acquire);
                if seq > applied_seq && (seq as usize) <= TOTAL_SWITCHES {
                    applied_seq = seq;
                    let slot_idx = (seq - 1) as usize;
                    let snap = Snapshot::now();
                    let feel = if seq % 2 == 1 {
                        switch_feel
                    } else {
                        FeelId::INSTALLED
                    };
                    let changed = themes.set_feel(lease, feel);
                    before_active
                        .visits_paint
                        .store(visits.lane(PAINT), Ordering::Relaxed);
                    before_active
                        .visits_total
                        .store(visits.nodes_visited(), Ordering::Relaxed);
                    before_active.alloc_app.store(
                        snap.region(AllocRegion::None as usize).allocs,
                        Ordering::Relaxed,
                    );
                    before_active.alloc_own.store(
                        snap.region(AllocRegion::Own as usize).allocs,
                        Ordering::Relaxed,
                    );
                    before_active.alloc_wgpu.store(
                        snap.region(AllocRegion::Wgpu as usize).allocs,
                        Ordering::Relaxed,
                    );
                    before_active.changed.store(changed, Ordering::Relaxed);
                    before_active.slot.store(slot_idx, Ordering::Relaxed);
                }
            }),
            after: Box::new(move |frame_id, visits, presented| {
                let slot_idx = after_active.slot.swap(usize::MAX, Ordering::Relaxed);
                if slot_idx < TOTAL_SWITCHES {
                    let snap = Snapshot::now();
                    let paint = visits
                        .lane(PAINT)
                        .saturating_sub(after_active.visits_paint.load(Ordering::Relaxed));
                    let total = visits
                        .nodes_visited()
                        .saturating_sub(after_active.visits_total.load(Ordering::Relaxed));
                    let app = snap
                        .region(AllocRegion::None as usize)
                        .allocs
                        .saturating_sub(after_active.alloc_app.load(Ordering::Relaxed));
                    let own = snap
                        .region(AllocRegion::Own as usize)
                        .allocs
                        .saturating_sub(after_active.alloc_own.load(Ordering::Relaxed));
                    let wgpu = snap
                        .region(AllocRegion::Wgpu as usize)
                        .allocs
                        .saturating_sub(after_active.alloc_wgpu.load(Ordering::Relaxed));
                    let slot = &after_shared.slots[slot_idx];
                    slot.frame_id.store(frame_id, Ordering::Relaxed);
                    slot.paint_visits.store(paint, Ordering::Relaxed);
                    slot.other_visits
                        .store(total.saturating_sub(paint), Ordering::Relaxed);
                    slot.app_allocs.store(app, Ordering::Relaxed);
                    slot.own_allocs.store(own, Ordering::Relaxed);
                    slot.wgpu_allocs.store(wgpu, Ordering::Relaxed);
                    slot.changed.store(
                        after_active.changed.load(Ordering::Relaxed),
                        Ordering::Relaxed,
                    );
                    slot.presented.store(presented, Ordering::Relaxed);
                    slot.done.store(true, Ordering::Release);
                }
            }),
        }
    }

    pub fn main() -> ExitCode {
        let theme = Theme::new(Scheme::DARK_TITANIUM, Palette::PERSIMMON, Feel::RUBBER);
        let options = WindowOptions {
            title: TITLE.to_owned(),
            size: Size::new(1400.0, 880.0),
            background: theme.layer_background(),
            config: Config {
                nodes: 2 * KEYS,
                rows: 64,
                ..Config::default()
            },
            ..WindowOptions::default()
        };
        let status = Arc::new(AtomicU8::new(INVALID));
        let driver_status = Arc::clone(&status);
        let opened = run(
            options,
            |_viewport| Root::new(Board),
            move |window: &mut CoreWindow| {
                let counts = window.counts();
                let timings = window.attach_timings(TIMINGS_RING);
                let (wake_cell, trigger) = Latest::new(window.changes(), 0_u64);
                let (themes, switch_feel): (Themes, FeelId) = {
                    let mut lease = window.lease();
                    lease.insert_state(|_| WakeCell { _seq: wake_cell });
                    let themes = theme.install(&mut lease);
                    assert!(
                        Root::<Board>::set_look(&mut lease, themes.look()),
                        "root accepts the theme look"
                    );
                    let switch_feel = themes.add_feel(&mut lease, &SWITCH);
                    (themes, switch_feel)
                };

                let shared = Arc::new(Shared::new());
                window.set_frame_probe(make_probe(themes, switch_feel, Arc::clone(&shared)));

                let driver = Driver {
                    counts,
                    timings,
                    shared,
                    trigger,
                    status: driver_status,
                    ring_buf: Vec::with_capacity(TIMINGS_RING),
                    max_late: Duration::ZERO,
                };
                thread::Builder::new()
                    .name("theme-switch-driver".to_owned())
                    .spawn(move || driver.run())
                    .expect("spawn theme-switch driver");
            },
        );
        if let Err(error) = opened {
            eprintln!("theme_switch: {error}");
            return ExitCode::from(INVALID);
        }
        let code = status.load(Ordering::Relaxed);
        debug_assert!(code == PASS || code == FAIL || code == INVALID);
        ExitCode::from(code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD_120HZ: u64 = 8_333_333;

    fn passing_sample(index: usize) -> SwitchSample {
        let base = 1_000_000_000 + (index as u64) * 100_000_000;
        let req_ns = base + PERIOD_120HZ / 10;
        let link_target = base + PERIOD_120HZ;
        SwitchSample {
            index,
            frame_id: (WARM_UP + index + 2) as u64,
            req_ns,
            ui_ns: 650_000,
            build_to_present_ns: 1_500_000,
            link_target,
            presented_ns: link_target,
            presented_source: PresentedSource::DrawablePresentedTime,
            outcome: FrameOutcome::Submitted,
            native_period_ns: PERIOD_120HZ,
            paint_visits: KEYS as u64,
            other_visits: 0,
            changed: true,
            presented: true,
            app_allocs: 0,
            own_allocs: 0,
            wgpu_allocs: 4,
        }
    }

    fn passing_outcome() -> Outcome {
        Outcome {
            alloc_control_ok: true,
            visible: true,
            native_period_ns: PERIOD_120HZ,
            timed_out: 0,
            max_late: Duration::from_millis(2),
            idle_builds: 0,
            idle_frames: 0,
            tail_builds: 0,
            tail_frames: 0,
            samples: (0..MEASURED).map(passing_sample).collect(),
        }
    }

    #[test]
    fn a_clean_run_passes_every_bar() {
        assert_eq!(judge(&passing_outcome()), PASS);
    }

    #[test]
    fn a_missed_refresh_or_over_period_switch_fails() {
        // Missed the CVDisplayLink target without exceeding one period from request to glass.
        let mut missed = passing_outcome();
        let target = missed.samples[5].link_target;
        missed.samples[5].req_ns = target - PERIOD_120HZ / 8;
        missed.samples[5].presented_ns = target + (PERIOD_120HZ * 3) / 4;
        assert_eq!(judge(&missed), FAIL);

        // Request-to-glass over one period even if aligned to the target refresh.
        let mut slow_glass = passing_outcome();
        slow_glass.samples[6].req_ns = slow_glass.samples[6].link_target - PERIOD_120HZ - 1;
        assert_eq!(judge(&slow_glass), FAIL);

        let mut slow_ui = passing_outcome();
        slow_ui.samples[3].ui_ns = PERIOD_120HZ + 1;
        assert_eq!(judge(&slow_ui), FAIL);

        let mut slow_present = passing_outcome();
        slow_present.samples[7].build_to_present_ns = PERIOD_120HZ + 1;
        assert_eq!(judge(&slow_present), FAIL);
    }

    #[test]
    fn any_idle_draw_fails() {
        let mut mid = passing_outcome();
        mid.idle_builds = 1;
        assert_eq!(judge(&mid), FAIL);

        let mut tail = passing_outcome();
        tail.tail_frames = 1;
        assert_eq!(judge(&tail), FAIL);
    }

    #[test]
    fn any_steady_app_or_own_allocation_fails() {
        let mut app = passing_outcome();
        app.samples[10].app_allocs = 1;
        assert_eq!(judge(&app), FAIL);

        let mut own = passing_outcome();
        own.samples[11].own_allocs = 1;
        assert_eq!(judge(&own), FAIL);
    }

    #[test]
    fn a_switch_that_paints_fewer_than_1000_keys_or_runs_another_lane_fails() {
        let mut fewer = passing_outcome();
        fewer.samples[0].paint_visits = (KEYS - 1) as u64;
        assert_eq!(judge(&fewer), FAIL);

        let mut extra_lane = passing_outcome();
        extra_lane.samples[1].other_visits = 1;
        assert_eq!(judge(&extra_lane), FAIL);

        let mut not_changed = passing_outcome();
        not_changed.samples[2].changed = false;
        assert_eq!(judge(&not_changed), FAIL);
    }

    #[test]
    fn invalid_conditions_mark_the_run_invalid() {
        let mut no_alloc_ctrl = passing_outcome();
        no_alloc_ctrl.alloc_control_ok = false;
        assert_eq!(judge(&no_alloc_ctrl), INVALID);

        let mut not_visible = passing_outcome();
        not_visible.visible = false;
        assert_eq!(judge(&not_visible), INVALID);

        let mut late = passing_outcome();
        late.max_late = MAX_LATE + Duration::from_millis(1);
        assert_eq!(judge(&late), INVALID);

        let mut missing_drawable = passing_outcome();
        missing_drawable.samples[4].presented_source = PresentedSource::PresentCallLowerBound;
        assert_eq!(judge(&missing_drawable), INVALID);

        let mut incomplete = passing_outcome();
        incomplete.samples.pop();
        assert_eq!(judge(&incomplete), INVALID);
    }
}
