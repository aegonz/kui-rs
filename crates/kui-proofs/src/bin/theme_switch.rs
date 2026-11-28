//! A 1,000-key board switching feel on screen (ADR-055, WT1c / F-397 window
//! proof).
//!
//! Launch on a quiet machine through the owner-priority wrapper:
//!
//! ```text
//! tools/at-owner-priority.sh \
//!   cargo run -p kui-proofs --release --bin theme_switch
//! ```
//!
//! **Shipping build configuration (`crates/kui-proofs`):** Because `kui-proofs`
//! carries only normal dependencies (zero `[dev-dependencies]`), building this
//! binary enables `kui-app/metrics` alone — with **neither `kui-core/mutants`
//! nor any `testing` feature** (`kui-app/testing`, `kui-render/testing`,
//! `kui-host/testing`). All five flags are printed on startup and gated by
//! `check_valid` (`INVALID` if `mutants` or any `testing` feature is active).
//!
//! It drives itself and needs no one at the screen: it opens one window
//! holding 1,000 `Button` keys (25 rows of 40, one in ten `Finish::Primary`,
//! under `kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER}`),
//! waits for the initial frame to present, runs 16 warm-up feel switches
//! (`Rubber` ↔ `SWITCH`, squarer corners in the same layout statics), then
//! runs 40 measured switches separated by idle gaps, waits a 2 s quiet idle
//! tail, runs 1 post-tail flush switch to poll Metal's final `GPUEndTime`,
//! prints `judge()` results, and closes its own window.
//!
//! ## Pre-registered bars (ADR-055 §5, `evidence/wt1c/window/PLAN.md`)
//!
//! Every bar below is judged across all 40 measured switches:
//! - **One-period switch & zero missed refreshes:** every measured switch
//!   frame's pure work (`work_ns = ui_ns + encode_ns + gpu_ns`, where `ui_ns`
//!   is `ProduceStart -> Published`, `encode_ns` is `Acquired -> Submitted`,
//!   and `gpu_ns` is Metal's `FrameTimings::gpu_cost_ns`) is at most one native
//!   display period (`native_period_ns`), and every switch hits its initial
//!   planned refresh with zero pacer replans: `!replanned`, and it reaches
//!   the glass no more whole refreshes after `initial_link_target` than its
//!   record's floor, the pacer's after its reading of the switch
//!   (`FrameTimings::pace`, F-451; a paced frame lands floor·T after its
//!   target, F-449), or 0 for an unpaced switch. A step to a deeper path
//!   reads late until the pacer's floor follows it: the switches come after
//!   idle, where the pacer drops a pending rise check, so that can take
//!   until the shallower readings leave its floor's second. Full
//!   `ProduceStart -> PresentCalled` (which includes acquire wait and pacer
//!   hold) and `req->glass` (`presented_ns - req_ns`) are printed as
//!   diagnostic context.
//! - **Idle draws nothing:** across every inter-switch idle gap and the 2 s
//!   idle tail after the final switch, `0` frames are built and `0` frames
//!   are presented.
//! - **Zero steady-frame allocations:** measured on the UI thread via
//!   `kui_counters::alloc::Counting` tagged with `kui_render::regions::current_index`
//!   across BOTH the full switch frame (`FrameProbe::before` -> `FrameProbe::presented`:
//!   `Themes::set_feel`, dispatch, `Phases::frame`, apply, render, acquire,
//!   encode, submit, present, and rehover) AND the inter-switch settle gap
//!   (previous `presented_call` -> next `before`: `commit_frame`,
//!   `amend_presented`, `amend_gpu`, and idle park/wake): every measured switch
//!   allocates `0` in `AllocRegion::None` (app/core/widgets) and `0` in
//!   `AllocRegion::Own` (renderer own work). (`AllocRegion::Wgpu` is printed
//!   for transparency, matching `kui_app::testing::floors`.)
//! - **Positive control (1,000-key repaint):** every measured switch changed
//!   the theme, ran `Paint` on exactly 1,000 nodes, `0` nodes in every other
//!   lane, and presented. An unpresented switch fails this bar (`FAIL`, exit 1)
//!   rather than invalidating the run.
//!
//! ## INVALID rules (exit 2 — run does not count)
//!
//! The run does not count when:
//! - the binary was built with `kui-core/mutants` or any `testing` feature
//!   enabled;
//! - the counting allocator positive control fails (a planted `Box` is not
//!   counted);
//! - the window fails to present its initial frame within 5 s or reports a
//!   zero `native_period_ns` (not visible or display period unreadable);
//! - any switch times out (> 2 s without completing its UI build/present —
//!   e.g. the window became occluded) or a presented switch has no ring record;
//! - any *presented* measured switch lacks exact drawable timing
//!   (`outcome != Submitted`, `initial_link_target == 0`, `link_target == 0`,
//!   or `presented_source != DrawablePresentedTime`), Metal GPU timing
//!   (`gpu_ns.is_none()`), or, paced, the pacer's reading
//!   (`PaceSample::Unread`: not judged);
//! - any measured switch's aligned request woke more than a quarter native
//!   period late (`req_late_ns > native_period_ns / 4`);
//! - fewer than 40 measured switches completed.
//!
//! Exit status: `0` on PASS, `1` on FAIL, `2` on INVALID or if the window
//! failed to open.
//!
//! ## The WT2 showcase (`--showcase`)
//!
//! ```text
//! cargo run -p kui-proofs --release --bin theme_switch -- --showcase
//! ```
//!
//! opens the dual-theme showcase instead (`showcase.rs`): Soft Rubber
//! following macOS Light and Dark, CNC Trough's schemes, feel and palettes,
//! and a drifting feel, to see an ease (hover a key), a palette fade
//! (click a scheme or a palette) and an ambient drift (click `Drift`). It
//! runs until its window is closed and judges nothing.

#[allow(dead_code)]
#[path = "../board.rs"]
mod board;
#[path = "../showcase.rs"]
mod showcase;

use board::KEYS;
use kui_counters::alloc::Counting;
use kui_frame::refreshes_after_target;
use kui_frame::timings::{FrameOutcome, PaceSample, PresentedSource};

#[global_allocator]
static ALLOC: Counting = Counting::tagged(kui_render::regions::current_index);

/// Warm-up switches before measurement starts (matching `ALLOC_WARM_UP`).
const WARM_UP: usize = 16;
/// Measured feel switches (20 pairs of Rubber -> Switch -> Rubber).
const MEASURED: usize = 40;

/// Exit statuses (mirroring `covered_feed`).
const PASS: u8 = 0;
const FAIL: u8 = 1;
const INVALID: u8 = 2;

/// What the binary runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// The self-driving 1,000-key feel-switch proof (no arguments).
    Proof,
    /// The interactive WT2 showcase (`--showcase`).
    Showcase,
    /// The usage (`-h`, `--help`).
    Help,
}

const USAGE: &str = "usage: theme_switch [--showcase | --help]";

/// The mode `args` ask for, or the argument it does not know.
fn parse_mode<'a>(args: impl IntoIterator<Item = &'a str>) -> Result<Mode, String> {
    let mut mode = Mode::Proof;
    for arg in args {
        match arg {
            "--showcase" => mode = Mode::Showcase,
            "-h" | "--help" => return Ok(Mode::Help),
            other => return Err(format!("unknown argument: {other}")),
        }
    }
    Ok(mode)
}

/// One measured switch frame's timing, visits, and UI-thread allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SwitchSample {
    index: usize,
    frame_id: u64,
    req_ns: u64,
    /// How late the driver thread woke past the aligned request target (ns).
    req_late_ns: u64,
    /// Actual request phase within the refresh slot in permille (0..1000).
    slot_phase_permille: u32,
    /// UI produce work: `ProduceStart -> Published`.
    ui_ns: u64,
    /// CPU encode + submit work: `Acquired -> Submitted`.
    encode_ns: u64,
    /// Metal GPU completion work (`FrameTimings::gpu_cost_ns`), amended on the next present.
    gpu_ns: Option<u64>,
    /// Diagnostic only (includes acquire wait + pacer hold): `ProduceStart -> PresentCalled`.
    build_to_present_ns: u64,
    /// Initial planned refresh target captured before any pacer replan.
    initial_link_target: u64,
    /// Final ring `link_target` (may differ from `initial_link_target` if replanned).
    link_target: u64,
    presented_ns: u64,
    presented_source: PresentedSource,
    outcome: FrameOutcome,
    native_period_ns: u64,
    /// The pacer's reading of the switch frame (F-451).
    pace: PaceSample,
    replanned: bool,
    paint_visits: u64,
    other_visits: u64,
    changed: bool,
    presented: bool,
    /// Full-frame UI-thread allocations (`before` -> `presented_call`, or `after` if unpresented).
    app_allocs: u64,
    own_allocs: u64,
    wgpu_allocs: u64,
    /// Inter-switch settle UI-thread allocations (previous `presented_call` -> this `before`).
    settle_app_allocs: u64,
    settle_own_allocs: u64,
}

impl SwitchSample {
    /// Total switch work across UI produce, encode+submit, and GPU completion.
    const fn work_ns(&self) -> u64 {
        let gpu = match self.gpu_ns {
            Some(gpu) => gpu,
            None => 0,
        };
        self.ui_ns
            .saturating_add(self.encode_ns)
            .saturating_add(gpu)
    }
}

/// Whole refreshes from switch `s`'s initial planned target to its glass
/// ([`refreshes_after_target`]); `None` when it did not present or has no
/// reading.
fn depth(s: &SwitchSample) -> Option<i64> {
    if !s.presented {
        return None;
    }
    refreshes_after_target(s.presented_ns, s.initial_link_target, s.native_period_ns)
}

/// The floors the presented switches were judged against (F-451): the
/// newest, and how often it changed between them. A paced frame reaches the
/// glass floor·T after its target (floor 2 on the 120 Hz panel), and the
/// pacer counts a frame late only past its floor (`kui_frame::pacing`, rule
/// 4), as `f165_read` reads it.
fn floors(samples: &[SwitchSample]) -> (Option<i8>, usize) {
    let mut judged = samples
        .iter()
        .filter(|s| s.presented)
        .filter_map(|s| s.pace.judge_floor());
    let first = judged.next();
    judged.fold((first, 0), |(last, changes), floor| {
        (Some(floor), changes + usize::from(last != Some(floor)))
    })
}

/// Whether switch `s` missed its initial planned refresh: replanned, or
/// reaching the glass more whole refreshes after it than its record's
/// floor. A switch the pacer did not read is not judged here
/// ([`check_valid`] refuses the run).
fn missed(s: &SwitchSample) -> bool {
    s.replanned
        || depth(s)
            .zip(s.pace.judge_floor())
            .is_some_and(|(depth, floor)| depth > i64::from(floor))
}

/// Complete run outcome judged against the pre-registered bars.
#[derive(Debug, Default)]
struct Outcome {
    mutants_enabled: bool,
    testing_enabled: bool,
    alloc_control_ok: bool,
    visible: bool,
    native_period_ns: u64,
    timed_out: u64,
    missing_timing: u64,
    total_replans: u64,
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
    if outcome.mutants_enabled {
        println!("INVALID: proof built with kui-core/mutants enabled");
        valid = false;
    }
    if outcome.testing_enabled {
        println!("INVALID: proof built with a testing feature enabled");
        valid = false;
    }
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
    if outcome.missing_timing > 0 {
        println!(
            "INVALID: {} presented switches produced no FrameTimings record",
            outcome.missing_timing
        );
        valid = false;
    }
    let mut late_switches = 0_usize;
    let mut max_late_ns = 0_u64;
    for s in &outcome.samples {
        let period = if s.native_period_ns > 0 {
            s.native_period_ns
        } else {
            outcome.native_period_ns
        };
        max_late_ns = max_late_ns.max(s.req_late_ns);
        if period > 0 && s.req_late_ns > period / 4 {
            late_switches += 1;
        }
    }
    if late_switches > 0 {
        let limit_ms = ns_to_ms(outcome.native_period_ns / 4);
        println!(
            "INVALID: {late_switches} measured switches woke more than a quarter period late \
             (max {:.3} ms, limit {limit_ms:.3} ms)",
            ns_to_ms(max_late_ns)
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
            s.presented
                && (s.outcome != FrameOutcome::Submitted
                    || s.initial_link_target == 0
                    || s.link_target == 0
                    || s.presented_source != PresentedSource::DrawablePresentedTime
                    || s.native_period_ns == 0)
        })
        .count();
    if bad_timing > 0 {
        println!(
            "INVALID: {bad_timing} presented switches lacked exact drawable presentation timing"
        );
        valid = false;
    }
    let missing_gpu = outcome
        .samples
        .iter()
        .filter(|s| s.presented && s.gpu_ns.is_none())
        .count();
    if missing_gpu > 0 {
        println!("INVALID: {missing_gpu} presented switches lacked Metal GPU completion timing");
        valid = false;
    }
    let unread = outcome
        .samples
        .iter()
        .filter(|s| s.presented && s.pace == PaceSample::Unread)
        .count();
    if unread > 0 {
        println!(
            "INVALID: {unread} presented switches lacked the pacer's reading (not judged, F-451)"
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
    let mut max_encode_ns = 0_u64;
    let mut max_gpu_ns = 0_u64;
    let mut max_work_ns = 0_u64;
    let mut max_b2p_ns = 0_u64;
    let mut max_req_to_glass_ns = 0_u64;
    let mut missed_refreshes = 0_usize;
    let mut replanned_count = 0_usize;
    let mut over_period = 0_usize;
    let mut presented_count = 0_usize;
    let mut total_app_allocs = 0_u64;
    let mut total_own_allocs = 0_u64;
    let mut total_wgpu_allocs = 0_u64;
    let mut total_settle_app_allocs = 0_u64;
    let mut total_settle_own_allocs = 0_u64;
    let mut bad_control = 0_usize;
    let (floor, floor_changes) = floors(&outcome.samples);

    for s in &outcome.samples {
        if s.presented {
            presented_count += 1;
            let period = s.native_period_ns.max(1);
            let work = s.work_ns();
            let req_to_glass = s.presented_ns.saturating_sub(s.req_ns);
            max_ui_ns = max_ui_ns.max(s.ui_ns);
            max_encode_ns = max_encode_ns.max(s.encode_ns);
            max_gpu_ns = max_gpu_ns.max(s.gpu_ns.unwrap_or(0));
            max_work_ns = max_work_ns.max(work);
            max_b2p_ns = max_b2p_ns.max(s.build_to_present_ns);
            max_req_to_glass_ns = max_req_to_glass_ns.max(req_to_glass);
            if s.replanned {
                replanned_count += 1;
            }
            if missed(s) {
                missed_refreshes += 1;
            }
            if work > period {
                over_period += 1;
            }
        }
        total_app_allocs += s.app_allocs;
        total_own_allocs += s.own_allocs;
        total_wgpu_allocs += s.wgpu_allocs;
        total_settle_app_allocs += s.settle_app_allocs;
        total_settle_own_allocs += s.settle_own_allocs;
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
    let period_pass = !outcome.samples.is_empty()
        && presented_count == outcome.samples.len()
        && missed_refreshes == 0
        && over_period == 0;
    let floor = floor.map_or_else(|| "?".to_owned(), |floor| floor.to_string());
    println!(
        "bar one-period switch (display {period_ms:.3} ms / {hz:.2} Hz): max work {:.3} ms \
         (ui {:.3} + enc {:.3} + gpu {:.3}), missed refreshes {missed_refreshes} (floor {floor}, \
         {floor_changes} changes, replans {replanned_count}, window total {}), over-period \
         {over_period} [diag: max build+present {:.3} ms, max req->glass {:.3} ms]: {}",
        ns_to_ms(max_work_ns),
        ns_to_ms(max_ui_ns),
        ns_to_ms(max_encode_ns),
        ns_to_ms(max_gpu_ns),
        outcome.total_replans,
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

    let alloc_pass = total_app_allocs == 0
        && total_own_allocs == 0
        && total_settle_app_allocs == 0
        && total_settle_own_allocs == 0;
    println!(
        "bar steady allocs (full frame + settle): frame app {total_app_allocs} / own \
         {total_own_allocs}, settle app {total_settle_app_allocs} / own \
         {total_settle_own_allocs} (wgpu {total_wgpu_allocs}, not held): {}",
        verdict(alloc_pass)
    );

    let control_pass = !outcome.samples.is_empty() && bad_control == 0;
    println!(
        "bar positive control (Paint={KEYS}, other=0, changed, presented): {bad_control} \
         mismatches: {}",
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
    let args: Vec<String> = std::env::args().skip(1).collect();
    match parse_mode(args.iter().map(String::as_str)) {
        Ok(Mode::Proof) => proof::main(),
        Ok(Mode::Showcase) => proof::run_showcase(),
        Ok(Mode::Help) => {
            println!("{USAGE}");
            println!("  (none)      the self-driving 1,000-key feel-switch window proof");
            println!(
                "  --showcase  the interactive dual-theme showcase (Soft Rubber and CNC Trough)"
            );
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("theme_switch: {error}\n{USAGE}");
            std::process::ExitCode::from(INVALID)
        }
    }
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
    use kui_app::{FrameProbe, SetupCx, WindowCounts, WindowOptions, WindowTimings, run};
    use kui_core::cells::{Latest, LatestTx};
    use kui_core::phase::PAINT;
    use kui_counters::alloc::Snapshot;
    use kui_frame::timings::{
        FrameOutcome, FrameStage, FrameTimings, PresentedSource, instant_from_stamp_ns, stamp_ns,
    };
    use kui_render::regions::AllocRegion;
    use kui_theme_rubber::THEME;
    use kui_types::Size;
    use kui_widgets::{FeelId, Themes};
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::{NSApplication, NSWindow};
    use objc2_foundation_03::NSOperationQueue;

    use super::board::{Board, SWITCH, board_config};
    use super::{
        FAIL, INVALID, KEYS, MEASURED, Outcome, PASS, PaceSample, SwitchSample, WARM_UP, judge,
        ns_to_ms,
    };

    /// Window title, used to locate our own window on the main thread for close.
    const TITLE: &str = "kui: theme switch (drives itself)";

    const MS: Duration = Duration::from_millis(1);
    const S: Duration = Duration::from_secs(1);

    /// One post-tail switch to trigger Metal's `after_present_call` poll so
    /// the last measured switch's `gpu_cost_ns` is amended into `WindowTimings`.
    const FLUSH_SWITCHES: usize = 1;
    /// Total switches (warm-up + measured + post-tail GPU flush).
    const TOTAL_SWITCHES: usize = WARM_UP + MEASURED + FLUSH_SWITCHES;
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
    /// Ring capacity for `WindowTimings` (holds initial + warm-up + measured + flush).
    const TIMINGS_RING: usize = 256;
    /// Small ring read window during per-switch polling (minimizes ring lock hold).
    const POLL_RECENT: usize = 4;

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
        initial_link_target: AtomicU64,
        paint_visits: AtomicU64,
        other_visits: AtomicU64,
        app_allocs: AtomicU64,
        own_allocs: AtomicU64,
        wgpu_allocs: AtomicU64,
        settle_app_allocs: AtomicU64,
        settle_own_allocs: AtomicU64,
        changed: AtomicBool,
        presented: AtomicBool,
        replanned: AtomicBool,
        build_done: AtomicBool,
        present_done: AtomicBool,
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

    /// Single-UI-thread scratch shared between `before`, `after`, and `presented` hooks.
    struct Active {
        build_slot: AtomicUsize,
        present_slot: AtomicUsize,
        present_frame_id: AtomicU64,
        initial_target_ns: AtomicU64,
        visits_paint: AtomicU64,
        visits_total: AtomicU64,
        start_app: AtomicU64,
        start_own: AtomicU64,
        start_wgpu: AtomicU64,
        settle_app: AtomicU64,
        settle_own: AtomicU64,
        prev_present_app: AtomicU64,
        prev_present_own: AtomicU64,
        prev_present_valid: AtomicBool,
        changed: AtomicBool,
    }

    impl Active {
        const fn new() -> Self {
            Self {
                build_slot: AtomicUsize::new(usize::MAX),
                present_slot: AtomicUsize::new(usize::MAX),
                present_frame_id: AtomicU64::new(0),
                initial_target_ns: AtomicU64::new(0),
                visits_paint: AtomicU64::new(0),
                visits_total: AtomicU64::new(0),
                start_app: AtomicU64::new(0),
                start_own: AtomicU64::new(0),
                start_wgpu: AtomicU64::new(0),
                settle_app: AtomicU64::new(0),
                settle_own: AtomicU64::new(0),
                prev_present_app: AtomicU64::new(0),
                prev_present_own: AtomicU64::new(0),
                prev_present_valid: AtomicBool::new(false),
                changed: AtomicBool::new(false),
            }
        }
    }

    /// Outcome of triggering one switch from the driver thread.
    enum Triggered<'a> {
        Presented {
            req_ns: u64,
            slot: &'a SampleSlot,
            record: Box<FrameTimings>,
        },
        NotPresented {
            req_ns: u64,
            slot: &'a SampleSlot,
        },
        TimedOut,
        MissingTiming,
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
    }

    impl Driver {
        /// Sleep until `at`, halving down to 1 ms to avoid macOS timer coalescing.
        /// Returns how late the wake arrived past `at`.
        fn sleep_until(&mut self, at: Instant) -> Duration {
            while let Some(left) = at.checked_duration_since(Instant::now()) {
                if left > MS {
                    thread::sleep(left / 2);
                } else {
                    thread::sleep(left);
                    break;
                }
            }
            Instant::now().saturating_duration_since(at)
        }

        /// Find `frame_id` among the most recent `POLL_RECENT` records (short lock hold).
        fn find_frame_recent(&mut self, frame_id: u64) -> Option<FrameTimings> {
            self.ring_buf.clear();
            self.timings.ring().latest(POLL_RECENT, &mut self.ring_buf);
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
                self.timings.ring().latest(POLL_RECENT, &mut self.ring_buf);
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
        fn trigger_switch(&mut self, seq: usize, period: Duration) -> Triggered<'_> {
            let slot_idx = seq - 1;
            let req_ns = stamp_ns(Instant::now());
            self.shared.pending_seq.store(seq as u64, Ordering::Release);
            self.trigger.store(seq as u64);

            let start = Instant::now();
            while !self.shared.slots[slot_idx]
                .build_done
                .load(Ordering::Acquire)
            {
                if start.elapsed() > SWITCH_TIMEOUT {
                    return Triggered::TimedOut;
                }
                thread::sleep(MS);
            }
            // Check whether the build asked to present before waiting on the ring:
            // an unpresented switch has no ring record and must FAIL the control bar,
            // not time out as INVALID.
            if !self.shared.slots[slot_idx]
                .presented
                .load(Ordering::Relaxed)
            {
                return Triggered::NotPresented {
                    req_ns,
                    slot: &self.shared.slots[slot_idx],
                };
            }

            while !self.shared.slots[slot_idx]
                .present_done
                .load(Ordering::Acquire)
            {
                if start.elapsed() > SWITCH_TIMEOUT {
                    return Triggered::TimedOut;
                }
                thread::sleep(MS);
            }
            let frame_id = self.shared.slots[slot_idx].frame_id.load(Ordering::Relaxed);

            // Sleep past the expected commit + presentation before touching the ring
            // lock, avoiding contention with the UI thread during the switch frame.
            thread::sleep(period + 4 * MS);

            let amend_start = Instant::now();
            let mut latest = None;
            while amend_start.elapsed() < PRESENTED_TIMEOUT {
                if let Some(rec) = self.find_frame_recent(frame_id) {
                    latest = Some(rec);
                    if rec.presented_source == PresentedSource::DrawablePresentedTime {
                        break;
                    }
                }
                thread::sleep(2 * MS);
            }
            let Some(record) = latest else {
                return Triggered::MissingTiming;
            };
            Triggered::Presented {
                req_ns,
                slot: &self.shared.slots[slot_idx],
                record: Box::new(record),
            }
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
                let late = if let Some(at) = instant_from_stamp_ns(aligned_ns) {
                    self.sleep_until(at)
                } else {
                    thread::sleep(period * IDLE_PERIODS as u32);
                    Duration::ZERO
                };
                let req_late_ns = u64::try_from(late.as_nanos()).unwrap_or(u64::MAX);
                let idle_step = Reading::of(&self.counts).since(idle_before);
                outcome.idle_builds += idle_step.builds;
                outcome.idle_frames += idle_step.frames;

                let phase_anchor = *last_presented_ns;
                match self.trigger_switch(seq, period) {
                    Triggered::Presented {
                        req_ns,
                        slot,
                        record: rec,
                    } => {
                        let phase_ns = req_ns.saturating_sub(phase_anchor) % native_period_ns;
                        let slot_phase_permille =
                            ((u128::from(phase_ns) * 1000) / u128::from(native_period_ns)) as u32;
                        if rec.presented_ns > 0 {
                            *last_presented_ns = rec.presented_ns;
                        }
                        outcome.samples.push(SwitchSample {
                            index: m,
                            frame_id: rec.frame_id,
                            req_ns,
                            req_late_ns,
                            slot_phase_permille,
                            ui_ns: rec.ui_ns().unwrap_or(u64::MAX),
                            encode_ns: rec
                                .span_ns(FrameStage::Acquired, FrameStage::Submitted)
                                .unwrap_or(u64::MAX),
                            gpu_ns: rec.gpu_cost_ns,
                            build_to_present_ns: rec
                                .span_ns(FrameStage::ProduceStart, FrameStage::PresentCalled)
                                .unwrap_or(u64::MAX),
                            initial_link_target: slot.initial_link_target.load(Ordering::Relaxed),
                            link_target: rec.link_target,
                            presented_ns: rec.presented_ns,
                            presented_source: rec.presented_source,
                            outcome: rec.outcome,
                            native_period_ns: rec.native_period_ns,
                            pace: rec.pace,
                            replanned: slot.replanned.load(Ordering::Relaxed),
                            paint_visits: slot.paint_visits.load(Ordering::Relaxed),
                            other_visits: slot.other_visits.load(Ordering::Relaxed),
                            changed: slot.changed.load(Ordering::Relaxed),
                            presented: true,
                            app_allocs: slot.app_allocs.load(Ordering::Relaxed),
                            own_allocs: slot.own_allocs.load(Ordering::Relaxed),
                            wgpu_allocs: slot.wgpu_allocs.load(Ordering::Relaxed),
                            settle_app_allocs: slot.settle_app_allocs.load(Ordering::Relaxed),
                            settle_own_allocs: slot.settle_own_allocs.load(Ordering::Relaxed),
                        });
                    }
                    Triggered::NotPresented { req_ns, slot } => {
                        let phase_ns = req_ns.saturating_sub(phase_anchor) % native_period_ns;
                        let slot_phase_permille =
                            ((u128::from(phase_ns) * 1000) / u128::from(native_period_ns)) as u32;
                        outcome.samples.push(SwitchSample {
                            index: m,
                            frame_id: slot.frame_id.load(Ordering::Relaxed),
                            req_ns,
                            req_late_ns,
                            slot_phase_permille,
                            ui_ns: 0,
                            encode_ns: 0,
                            gpu_ns: None,
                            build_to_present_ns: 0,
                            initial_link_target: slot.initial_link_target.load(Ordering::Relaxed),
                            link_target: 0,
                            presented_ns: 0,
                            presented_source: PresentedSource::None,
                            outcome: FrameOutcome::Pending,
                            native_period_ns,
                            pace: PaceSample::Unread,
                            replanned: false,
                            paint_visits: slot.paint_visits.load(Ordering::Relaxed),
                            other_visits: slot.other_visits.load(Ordering::Relaxed),
                            changed: slot.changed.load(Ordering::Relaxed),
                            presented: false,
                            app_allocs: slot.app_allocs.load(Ordering::Relaxed),
                            own_allocs: slot.own_allocs.load(Ordering::Relaxed),
                            wgpu_allocs: slot.wgpu_allocs.load(Ordering::Relaxed),
                            settle_app_allocs: slot.settle_app_allocs.load(Ordering::Relaxed),
                            settle_own_allocs: slot.settle_own_allocs.load(Ordering::Relaxed),
                        });
                    }
                    Triggered::TimedOut => {
                        outcome.timed_out += 1;
                        println!("INVALID: measured switch {m} timed out");
                        break;
                    }
                    Triggered::MissingTiming => {
                        outcome.missing_timing += 1;
                        println!("INVALID: measured switch {m} produced no FrameTimings record");
                        break;
                    }
                }
            }
        }

        /// Backfill `gpu_cost_ns` for every presented switch from the ring after
        /// the post-tail flush switch has polled Metal's final GPU completion.
        fn backfill_gpu_costs(&mut self, samples: &mut [SwitchSample]) {
            self.ring_buf.clear();
            self.timings.ring().latest(TIMINGS_RING, &mut self.ring_buf);
            for sample in samples.iter_mut().filter(|s| s.presented) {
                if let Some(rec) = self
                    .ring_buf
                    .iter()
                    .rev()
                    .find(|r| r.frame_id == sample.frame_id)
                {
                    sample.gpu_ns = rec.gpu_cost_ns;
                }
            }
        }

        fn print_samples(samples: &[SwitchSample]) {
            for s in samples {
                let phase_pct = f64::from(s.slot_phase_permille) / 10.0;
                if !s.presented {
                    println!(
                        "switch {:2} (frame {:3}): NOT PRESENTED (changed={}, paint={}, \
                         other={}, phase {phase_pct:.1}%, late {:.2} ms, allocs {}/{}/{} \
                         settle {}/{})",
                        s.index,
                        s.frame_id,
                        s.changed,
                        s.paint_visits,
                        s.other_visits,
                        ns_to_ms(s.req_late_ns),
                        s.app_allocs,
                        s.own_allocs,
                        s.wgpu_allocs,
                        s.settle_app_allocs,
                        s.settle_own_allocs,
                    );
                    continue;
                }
                let req_to_glass = s.presented_ns.saturating_sub(s.req_ns);
                let target_err_ms =
                    (s.presented_ns as i128 - s.initial_link_target as i128) as f64 / 1e6;
                let gpu_str = s
                    .gpu_ns
                    .map_or_else(|| "none".to_owned(), |g| format!("{:.3}", ns_to_ms(g)));
                println!(
                    "switch {:2} (frame {:3}): work {:.3} ms (ui {:.3} + enc {:.3} + gpu \
                     {gpu_str}), b2p {:.3} ms, req->glass {:.3} ms, err {target_err_ms:+.3} ms \
                     replan={}, phase {phase_pct:.1}% late {:.2} ms, paint {}, other {}, \
                     allocs {}/{}/{} settle {}/{}, {:?}",
                    s.index,
                    s.frame_id,
                    ns_to_ms(s.work_ns()),
                    ns_to_ms(s.ui_ns),
                    ns_to_ms(s.encode_ns),
                    ns_to_ms(s.build_to_present_ns),
                    ns_to_ms(req_to_glass),
                    s.replanned,
                    ns_to_ms(s.req_late_ns),
                    s.paint_visits,
                    s.other_visits,
                    s.app_allocs,
                    s.own_allocs,
                    s.wgpu_allocs,
                    s.settle_app_allocs,
                    s.settle_own_allocs,
                    s.presented_source,
                );
            }
        }

        fn run(mut self) -> ! {
            let testing_enabled = kui_app::TESTING_ENABLED
                || kui_render::TESTING_ENABLED
                || kui_host::TESTING_ENABLED;
            println!(
                "build config: kui-app/metrics={}, kui-app/testing={}, kui-core/mutants={}, \
                 kui-render/testing={}, kui-host/testing={}",
                kui_app::METRICS_ENABLED,
                kui_app::TESTING_ENABLED,
                kui_core::MUTANTS_ENABLED,
                kui_render::TESTING_ENABLED,
                kui_host::TESTING_ENABLED,
            );
            println!(
                "theme_switch: pre-registered bars: 1,000-key feel switch ({WARM_UP} warm-up, \
                 {MEASURED} measured) work (ui+enc+gpu) <= 1 native period with 0 missed \
                 refreshes / 0 replans; idle draws 0 between switches and over 2s tail; \
                 steady UI-thread allocs = 0 (full frame + settle, app + own); Paint visits = \
                 {KEYS}, other lanes = 0, presented"
            );

            // Positive control: verify the counting global allocator is live.
            let before = Snapshot::now();
            drop(std::hint::black_box(Box::new(0_u64)));
            let alloc_control_ok = Snapshot::now().since(before).allocs() == 1;

            let mut outcome = Outcome {
                mutants_enabled: kui_core::MUTANTS_ENABLED,
                testing_enabled,
                alloc_control_ok,
                ..Outcome::default()
            };

            let Some((native_period_ns, mut last_presented_ns)) = self.wait_visible() else {
                println!(
                    "INVALID: window presented no initial frame with drawable timing within {}s",
                    VISIBLE_TIMEOUT.as_secs()
                );
                outcome.total_replans = self.counts.replans();
                let status = judge(&outcome);
                self.close(status);
            };
            let period = Duration::from_nanos(native_period_ns);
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
                match self.trigger_switch(w, period) {
                    Triggered::Presented { record, .. } => {
                        if record.presented_ns > 0 {
                            last_presented_ns = record.presented_ns;
                        }
                    }
                    Triggered::NotPresented { .. } => {}
                    Triggered::TimedOut => {
                        outcome.timed_out += 1;
                        println!("INVALID: warm-up switch {w} timed out");
                        outcome.total_replans = self.counts.replans();
                        let status = judge(&outcome);
                        self.close(status);
                    }
                    Triggered::MissingTiming => {
                        outcome.missing_timing += 1;
                        println!("INVALID: warm-up switch {w} produced no FrameTimings record");
                        outcome.total_replans = self.counts.replans();
                        let status = judge(&outcome);
                        self.close(status);
                    }
                }
            }
            // Let the link stop completely after warm-up before measured switches.
            thread::sleep(Duration::from_millis(250));

            self.run_measured(native_period_ns, &mut last_presented_ns, &mut outcome);

            // Dedicated 2 s quiet idle tail after the last switch settles.
            thread::sleep(Duration::from_millis(200));
            let tail_before = Reading::of(&self.counts);
            thread::sleep(IDLE_TAIL);
            let tail_step = Reading::of(&self.counts).since(tail_before);
            outcome.tail_builds = tail_step.builds;
            outcome.tail_frames = tail_step.frames;

            // After the idle tail is recorded, trigger one unjudged flush switch so
            // Metal's `after_present_call` polls the final measured switch's `GPUEndTime`.
            if outcome.samples.iter().any(|s| s.presented) {
                let _ = self.trigger_switch(WARM_UP + MEASURED + 1, period);
                self.backfill_gpu_costs(&mut outcome.samples);
            }
            outcome.total_replans = self.counts.replans();

            Self::print_samples(&outcome.samples);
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

    fn make_before_hook(
        themes: Themes,
        switch_feel: FeelId,
        shared: Arc<Shared>,
        active: Arc<Active>,
    ) -> kui_app::BeforeBuildFn {
        let mut applied_seq = 0_u64;
        Box::new(move |lease, _frame_id, initial_target_ns, _, visits| {
            let seq = shared.pending_seq.load(Ordering::Acquire);
            if seq > applied_seq && (seq as usize) <= TOTAL_SWITCHES {
                applied_seq = seq;
                let slot_idx = (seq - 1) as usize;
                let snap = Snapshot::now();
                let cur_app = snap.region(AllocRegion::None as usize).allocs;
                let cur_own = snap.region(AllocRegion::Own as usize).allocs;
                let cur_wgpu = snap.region(AllocRegion::Wgpu as usize).allocs;
                let (settle_app, settle_own) = if active.prev_present_valid.load(Ordering::Relaxed)
                {
                    (
                        cur_app.saturating_sub(active.prev_present_app.load(Ordering::Relaxed)),
                        cur_own.saturating_sub(active.prev_present_own.load(Ordering::Relaxed)),
                    )
                } else {
                    (0, 0)
                };
                let feel = if seq % 2 == 1 {
                    switch_feel
                } else {
                    FeelId::INSTALLED
                };
                let changed = themes.set_feel(lease, feel);
                active
                    .initial_target_ns
                    .store(initial_target_ns, Ordering::Relaxed);
                active
                    .visits_paint
                    .store(visits.lane(PAINT), Ordering::Relaxed);
                active
                    .visits_total
                    .store(visits.nodes_visited(), Ordering::Relaxed);
                active.start_app.store(cur_app, Ordering::Relaxed);
                active.start_own.store(cur_own, Ordering::Relaxed);
                active.start_wgpu.store(cur_wgpu, Ordering::Relaxed);
                active.settle_app.store(settle_app, Ordering::Relaxed);
                active.settle_own.store(settle_own, Ordering::Relaxed);
                active.changed.store(changed, Ordering::Relaxed);
                active.build_slot.store(slot_idx, Ordering::Relaxed);
            }
        })
    }

    fn make_after_hook(shared: Arc<Shared>, active: Arc<Active>) -> kui_app::AfterBuildFn {
        Box::new(move |frame_id, visits, presented| {
            let slot_idx = active.build_slot.swap(usize::MAX, Ordering::Relaxed);
            if slot_idx < TOTAL_SWITCHES {
                let paint = visits
                    .lane(PAINT)
                    .saturating_sub(active.visits_paint.load(Ordering::Relaxed));
                let total = visits
                    .nodes_visited()
                    .saturating_sub(active.visits_total.load(Ordering::Relaxed));
                let slot = &shared.slots[slot_idx];
                slot.frame_id.store(frame_id, Ordering::Relaxed);
                slot.initial_link_target.store(
                    active.initial_target_ns.load(Ordering::Relaxed),
                    Ordering::Relaxed,
                );
                slot.paint_visits.store(paint, Ordering::Relaxed);
                slot.other_visits
                    .store(total.saturating_sub(paint), Ordering::Relaxed);
                slot.settle_app_allocs
                    .store(active.settle_app.load(Ordering::Relaxed), Ordering::Relaxed);
                slot.settle_own_allocs
                    .store(active.settle_own.load(Ordering::Relaxed), Ordering::Relaxed);
                slot.changed
                    .store(active.changed.load(Ordering::Relaxed), Ordering::Relaxed);
                slot.presented.store(presented, Ordering::Relaxed);
                if presented {
                    active.present_frame_id.store(frame_id, Ordering::Relaxed);
                    active.present_slot.store(slot_idx, Ordering::Relaxed);
                    slot.build_done.store(true, Ordering::Release);
                } else {
                    let snap = Snapshot::now();
                    slot.app_allocs.store(
                        snap.region(AllocRegion::None as usize)
                            .allocs
                            .saturating_sub(active.start_app.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                    slot.own_allocs.store(
                        snap.region(AllocRegion::Own as usize)
                            .allocs
                            .saturating_sub(active.start_own.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                    slot.wgpu_allocs.store(
                        snap.region(AllocRegion::Wgpu as usize)
                            .allocs
                            .saturating_sub(active.start_wgpu.load(Ordering::Relaxed)),
                        Ordering::Relaxed,
                    );
                    slot.replanned.store(false, Ordering::Relaxed);
                    active.prev_present_valid.store(false, Ordering::Relaxed);
                    slot.present_done.store(true, Ordering::Release);
                    slot.build_done.store(true, Ordering::Release);
                }
            }
        })
    }

    fn make_presented_hook(shared: Arc<Shared>, active: Arc<Active>) -> kui_app::AfterPresentFn {
        Box::new(move |frame_id, replanned| {
            let slot_idx = active.present_slot.load(Ordering::Relaxed);
            if slot_idx < TOTAL_SWITCHES
                && active.present_frame_id.load(Ordering::Relaxed) == frame_id
            {
                active.present_slot.store(usize::MAX, Ordering::Relaxed);
                let snap = Snapshot::now();
                let cur_app = snap.region(AllocRegion::None as usize).allocs;
                let cur_own = snap.region(AllocRegion::Own as usize).allocs;
                let cur_wgpu = snap.region(AllocRegion::Wgpu as usize).allocs;
                let slot = &shared.slots[slot_idx];
                slot.app_allocs.store(
                    cur_app.saturating_sub(active.start_app.load(Ordering::Relaxed)),
                    Ordering::Relaxed,
                );
                slot.own_allocs.store(
                    cur_own.saturating_sub(active.start_own.load(Ordering::Relaxed)),
                    Ordering::Relaxed,
                );
                slot.wgpu_allocs.store(
                    cur_wgpu.saturating_sub(active.start_wgpu.load(Ordering::Relaxed)),
                    Ordering::Relaxed,
                );
                slot.replanned.store(replanned, Ordering::Relaxed);
                active.prev_present_app.store(cur_app, Ordering::Relaxed);
                active.prev_present_own.store(cur_own, Ordering::Relaxed);
                active.prev_present_valid.store(true, Ordering::Relaxed);
                slot.present_done.store(true, Ordering::Release);
            }
        })
    }

    fn make_probe(themes: Themes, switch_feel: FeelId, shared: Arc<Shared>) -> FrameProbe {
        let active = Arc::new(Active::new());
        FrameProbe {
            before: make_before_hook(
                themes,
                switch_feel,
                Arc::clone(&shared),
                Arc::clone(&active),
            ),
            after: make_after_hook(Arc::clone(&shared), Arc::clone(&active)),
            presented: Some(make_presented_hook(shared, active)),
            timings: None,
        }
    }

    pub fn main() -> ExitCode {
        let theme = THEME;
        let options = WindowOptions {
            title: TITLE.to_owned(),
            size: Size::new(1400.0, 880.0),
            background: theme.layer_background(),
            config: board_config(),
            ..WindowOptions::default()
        };
        let status = Arc::new(AtomicU8::new(INVALID));
        let driver_status = Arc::clone(&status);
        let opened = run(options, move |cx: &mut SetupCx<'_>| {
            let counts = cx.counts();
            let timings = cx.attach_timings(TIMINGS_RING);
            let (wake_cell, trigger) = Latest::new(cx.changes(), 0_u64);
            cx.insert_state(|_| WakeCell { _seq: wake_cell });
            let themes = theme.install(cx);
            let switch_feel = themes.add_feel(&mut **cx, &SWITCH);

            let shared = Arc::new(Shared::new());
            cx.set_frame_probe(make_probe(themes, switch_feel, Arc::clone(&shared)));

            let driver = Driver {
                counts,
                timings,
                shared,
                trigger,
                status: driver_status,
                ring_buf: Vec::with_capacity(TIMINGS_RING),
            };
            thread::Builder::new()
                .name("theme-switch-driver".to_owned())
                .spawn(move || driver.run())
                .expect("spawn theme-switch driver");
            themes.root(Board)
        });
        if let Err(error) = opened {
            eprintln!("theme_switch: {error}");
            return ExitCode::from(INVALID);
        }
        let code = status.load(Ordering::Relaxed);
        debug_assert!(code == PASS || code == FAIL || code == INVALID);
        ExitCode::from(code)
    }

    /// Open the WT2 showcase and run it until its window closes.
    pub fn run_showcase() -> ExitCode {
        let fonts = Arc::new(
            kui_text::FontLibraryBuilder::default()
                .system_fonts(kui_text::SystemFonts::Curated)
                .build(),
        );
        if let Err(error) = run(super::showcase::options(fonts), super::showcase::root) {
            eprintln!("theme_switch --showcase: {error}");
            return ExitCode::from(INVALID);
        }
        ExitCode::SUCCESS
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
            req_late_ns: 200_000,
            slot_phase_permille: 120,
            ui_ns: 650_000,
            encode_ns: 150_000,
            gpu_ns: Some(400_000),
            build_to_present_ns: 2_500_000,
            initial_link_target: link_target,
            link_target,
            presented_ns: link_target,
            presented_source: PresentedSource::DrawablePresentedTime,
            outcome: FrameOutcome::Submitted,
            native_period_ns: PERIOD_120HZ,
            pace: PaceSample::Read { late: 0, floor: 0 },
            replanned: false,
            paint_visits: KEYS as u64,
            other_visits: 0,
            changed: true,
            presented: true,
            app_allocs: 0,
            own_allocs: 0,
            wgpu_allocs: 4,
            settle_app_allocs: 0,
            settle_own_allocs: 0,
        }
    }

    fn passing_outcome() -> Outcome {
        Outcome {
            mutants_enabled: false,
            testing_enabled: false,
            alloc_control_ok: true,
            visible: true,
            native_period_ns: PERIOD_120HZ,
            timed_out: 0,
            missing_timing: 0,
            total_replans: 0,
            idle_builds: 0,
            idle_frames: 0,
            tail_builds: 0,
            tail_frames: 0,
            samples: (0..MEASURED).map(passing_sample).collect(),
        }
    }

    #[test]
    fn metrics_feature_is_enabled_in_kui_proofs() {
        // `kui_core::MUTANTS_ENABLED` and `TESTING_ENABLED` are asserted false
        // for `-p kui-proofs` builds by `dependency_gate::kui_proofs_builds_without_testing_or_mutants_and_reaches_no_facade`
        // (and gated at runtime by `check_valid`); workspace-wide `cargo test`
        // invocations unify `kui-app`'s dev-dependencies across members.
        const {
            assert!(kui_app::METRICS_ENABLED, "kui-proofs requires metrics");
        }
    }

    #[test]
    fn a_clean_run_passes_every_bar() {
        assert_eq!(judge(&passing_outcome()), PASS);
    }

    #[test]
    fn build_to_present_hold_does_not_false_fail_when_pure_work_fits() {
        // Pacer hold / acquire wait pushing build_to_present_ns past one period
        // must not fail the bar when ui + encode + gpu fits and the target lands.
        let mut held = passing_outcome();
        held.samples[4].build_to_present_ns = PERIOD_120HZ + 2_000_000;
        assert_eq!(judge(&held), PASS);
    }

    #[test]
    fn over_period_work_in_ui_encode_gpu_or_sum_fails() {
        let mut slow_ui = passing_outcome();
        slow_ui.samples[3].ui_ns = PERIOD_120HZ + 1;
        assert_eq!(judge(&slow_ui), FAIL);

        let mut slow_enc = passing_outcome();
        slow_enc.samples[4].encode_ns = PERIOD_120HZ + 1;
        assert_eq!(judge(&slow_enc), FAIL);

        let mut slow_gpu = passing_outcome();
        slow_gpu.samples[5].gpu_ns = Some(PERIOD_120HZ + 1);
        assert_eq!(judge(&slow_gpu), FAIL);

        // Each stage fits alone, but ui + encode + gpu exceeds one period.
        let mut slow_sum = passing_outcome();
        slow_sum.samples[6].ui_ns = 3_000_000;
        slow_sum.samples[6].encode_ns = 3_000_000;
        slow_sum.samples[6].gpu_ns = Some(3_000_000);
        assert_eq!(judge(&slow_sum), FAIL);
    }

    #[test]
    fn a_missed_initial_target_or_pacer_replan_fails() {
        // Missed the initial planned target.
        let mut missed = passing_outcome();
        let target = missed.samples[5].initial_link_target;
        missed.samples[5].presented_ns = target + (PERIOD_120HZ * 3) / 4;
        assert_eq!(judge(&missed), FAIL);

        // Pacer moved the frame one refresh later and it landed on the moved target:
        // link_target == presented_ns, but replanned == true and initial_link_target was missed.
        let mut replanned_only = passing_outcome();
        replanned_only.samples[7].replanned = true;
        assert_eq!(judge(&replanned_only), FAIL);

        let mut moved_target = passing_outcome();
        let moved = moved_target.samples[8].initial_link_target + PERIOD_120HZ;
        moved_target.samples[8].link_target = moved;
        moved_target.samples[8].presented_ns = moved;
        assert_eq!(judge(&moved_target), FAIL);
    }

    /// F-449 / F-451: a paced frame reaches the glass floor·T after its
    /// target, so against half a period every switch of a window run
    /// missed. Each switch is judged against its own record's floor, the
    /// pacer's after its reading.
    #[test]
    fn switches_at_their_floor_pass_and_one_past_it_or_replanned_misses() {
        let at_depth = |depth: u64, floor: i8| {
            let mut run = passing_outcome();
            for s in &mut run.samples {
                s.presented_ns = s.initial_link_target + depth * PERIOD_120HZ;
                s.pace = PaceSample::Read {
                    late: i8::try_from(depth).expect("a few refreshes"),
                    floor,
                };
            }
            run
        };
        let misses = |run: &Outcome| run.samples.iter().filter(|s| missed(s)).count();
        let on_time = at_depth(2, 2);
        assert_eq!(floors(&on_time.samples), (Some(2), 0));
        assert_eq!(misses(&on_time), 0);
        assert_eq!(judge(&on_time), PASS, "on time at floor 2");

        // One switch a refresh past its floor; the first one too.
        for index in [9, 0] {
            let mut late = at_depth(2, 2);
            late.samples[index].presented_ns += PERIOD_120HZ;
            assert_eq!(misses(&late), 1, "switch {index}");
            assert_eq!(judge(&late), FAIL);
        }

        // A replanned switch that made its moved target, floor·T later: the
        // pacer reads it on time against the moved target.
        let mut replanned = at_depth(2, 2);
        let s = &mut replanned.samples[7];
        s.replanned = true;
        s.link_target = s.initial_link_target + PERIOD_120HZ;
        s.presented_ns = s.link_target + 2 * PERIOD_120HZ;
        assert_eq!(depth(s), Some(3));
        assert_eq!(misses(&replanned), 1);
        assert_eq!(judge(&replanned), FAIL);

        // Every switch a refresh deeper than the pacer's floor: all late,
        // which a floor taken from the switches' own depths could not see.
        let deep = at_depth(3, 2);
        assert_eq!(misses(&deep), MEASURED);
        assert_eq!(judge(&deep), FAIL);
        // Deep where the pacer's floor is too (a run deep from its start):
        // on time, the pacer's verdict.
        assert_eq!(judge(&at_depth(3, 3)), PASS);
        // The floor following a step counts its change.
        let mut step = at_depth(3, 2);
        for s in &mut step.samples[20..] {
            s.pace = PaceSample::Read { late: 3, floor: 3 };
        }
        assert_eq!(floors(&step.samples), (Some(3), 1));
        assert_eq!(misses(&step), 20);
    }

    /// F-451: a presented switch the pacer did not read is not judged, and
    /// the run does not count; an unpaced switch is judged against floor 0.
    #[test]
    fn an_unread_switch_invalidates_the_run_and_an_unpaced_one_is_judged_against_floor_0() {
        let mut unread = passing_outcome();
        unread.samples[3].pace = PaceSample::Unread;
        unread.samples[3].presented_ns += 2 * PERIOD_120HZ;
        assert!(
            !missed(&unread.samples[3]),
            "two refreshes deep, not judged"
        );
        assert_eq!(judge(&unread), INVALID);

        let mut unpaced = passing_outcome();
        for s in &mut unpaced.samples {
            s.pace = PaceSample::Unpaced;
        }
        assert_eq!(judge(&unpaced), PASS, "at their targets");
        unpaced.samples[5].presented_ns += PERIOD_120HZ;
        assert!(missed(&unpaced.samples[5]), "a refresh past floor 0");
        assert_eq!(judge(&unpaced), FAIL);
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
    fn any_steady_frame_or_settle_allocation_fails() {
        let mut app = passing_outcome();
        app.samples[10].app_allocs = 1;
        assert_eq!(judge(&app), FAIL);

        let mut own = passing_outcome();
        own.samples[11].own_allocs = 1;
        assert_eq!(judge(&own), FAIL);

        let mut settle_app = passing_outcome();
        settle_app.samples[12].settle_app_allocs = 1;
        assert_eq!(judge(&settle_app), FAIL);

        let mut settle_own = passing_outcome();
        settle_own.samples[13].settle_own_allocs = 1;
        assert_eq!(judge(&settle_own), FAIL);
    }

    #[test]
    fn a_switch_that_paints_fewer_than_1000_keys_runs_another_lane_or_skips_present_fails() {
        let mut fewer = passing_outcome();
        fewer.samples[0].paint_visits = (KEYS - 1) as u64;
        assert_eq!(judge(&fewer), FAIL);

        let mut extra_lane = passing_outcome();
        extra_lane.samples[1].other_visits = 1;
        assert_eq!(judge(&extra_lane), FAIL);

        let mut not_changed = passing_outcome();
        not_changed.samples[2].changed = false;
        assert_eq!(judge(&not_changed), FAIL);

        // Unpresented switch has no ring record and must FAIL (exit 1), NOT INVALID (exit 2).
        let mut not_presented = passing_outcome();
        not_presented.samples[3].presented = false;
        not_presented.samples[3].changed = false;
        not_presented.samples[3].outcome = FrameOutcome::Pending;
        not_presented.samples[3].presented_source = PresentedSource::None;
        not_presented.samples[3].link_target = 0;
        not_presented.samples[3].initial_link_target = 0;
        not_presented.samples[3].gpu_ns = None;
        assert_eq!(judge(&not_presented), FAIL);
    }

    #[test]
    fn invalid_conditions_mark_the_run_invalid() {
        let mut mutants = passing_outcome();
        mutants.mutants_enabled = true;
        assert_eq!(judge(&mutants), INVALID);

        let mut testing = passing_outcome();
        testing.testing_enabled = true;
        assert_eq!(judge(&testing), INVALID);

        let mut no_alloc_ctrl = passing_outcome();
        no_alloc_ctrl.alloc_control_ok = false;
        assert_eq!(judge(&no_alloc_ctrl), INVALID);

        let mut not_visible = passing_outcome();
        not_visible.visible = false;
        assert_eq!(judge(&not_visible), INVALID);

        let mut timed_out = passing_outcome();
        timed_out.timed_out = 1;
        assert_eq!(judge(&timed_out), INVALID);

        let mut missing_timing = passing_outcome();
        missing_timing.missing_timing = 1;
        assert_eq!(judge(&missing_timing), INVALID);

        // Per-switch lateness bar: at quarter period passes; 1 ns past quarter period is INVALID.
        let mut at_quarter = passing_outcome();
        at_quarter.samples[2].req_late_ns = PERIOD_120HZ / 4;
        assert_eq!(judge(&at_quarter), PASS);

        let mut past_quarter = passing_outcome();
        past_quarter.samples[2].req_late_ns = PERIOD_120HZ / 4 + 1;
        assert_eq!(judge(&past_quarter), INVALID);

        let mut missing_drawable = passing_outcome();
        missing_drawable.samples[4].presented_source = PresentedSource::PresentCallLowerBound;
        assert_eq!(judge(&missing_drawable), INVALID);

        let mut missing_gpu = passing_outcome();
        missing_gpu.samples[5].gpu_ns = None;
        assert_eq!(judge(&missing_gpu), INVALID);

        let mut incomplete = passing_outcome();
        incomplete.samples.pop();
        assert_eq!(judge(&incomplete), INVALID);
    }

    #[test]
    fn no_argument_is_the_proof_and_showcase_or_help_pick_the_others() {
        assert_eq!(parse_mode([]), Ok(Mode::Proof));
        assert_eq!(parse_mode(["--showcase"]), Ok(Mode::Showcase));
        assert_eq!(parse_mode(["--help"]), Ok(Mode::Help));
        assert_eq!(parse_mode(["-h"]), Ok(Mode::Help));
        assert!(parse_mode(["--showcase", "--other"]).is_err());
    }

    /// The showcase's keys switch what they name, and its drift feel
    /// drifts the window's Primary keys at rest and not the sealed strip's.
    #[test]
    fn the_showcase_switches_its_theme_and_drifts_under_its_drift_feel_alone() {
        use std::sync::Arc;
        use std::time::{Duration, Instant};

        use kui_core::phase::Phases;
        use kui_records::{DeltaCapacity, FrameDelta, PresentTime};
        use kui_text::FontLibraryBuilder;
        use kui_theme_trough::{CERAMIC_FIELD, TROUGH};
        use showcase::{Catalog, Showcase, config};

        const TICK_NS: u64 = 8_333_333;
        let fonts = Arc::new(FontLibraryBuilder::default().build());
        let mut unrooted = Phases::unrooted(config(fonts), || {}, |_| {});
        unrooted.set_viewport(1_640, 1_240, 2.0);
        let catalog = Catalog::install(&mut unrooted.lease());
        let mut phases = unrooted.root(catalog.themes.root(Showcase { catalog }));
        let mut delta = FrameDelta::with_capacity(DeltaCapacity::STARTING);
        let t0 = Instant::now();
        let mut tick = 0;
        let mut frame = |phases: &mut Phases| {
            delta.target = PresentTime {
                host_ns: 1_000_000_000 + tick * TICK_NS,
            };
            phases.frame_sampled(
                tick == 0,
                t0 + Duration::from_nanos(tick * TICK_NS),
                &mut delta,
            );
            delta.reset();
            tick += 1;
            phases.lease().band().stats().live_emitters
        };
        assert_eq!(frame(&mut phases), 0, "Soft Rubber drifts nothing");
        let themes = catalog.themes;
        assert!(themes.set_feel(&mut phases.lease(), catalog.drift));
        assert_eq!(
            frame(&mut phases),
            2,
            "the finishes' and the pair's Primary keys drift; the sealed strip's does not"
        );
        assert!(themes.set_feel(&mut phases.lease(), catalog.trough));
        assert_eq!(frame(&mut phases), 0, "CNC Trough drifts nothing");

        assert!(themes.set_scheme(&mut phases.lease(), catalog.light));
        assert_eq!(
            themes.layer_background(&phases.lease()),
            CERAMIC_FIELD.layer_background()
        );
        for palette in catalog.palettes {
            let _ = themes.set_palette(&mut phases.lease(), palette);
            assert_eq!(themes.palette(&phases.lease()), palette);
        }
        assert!(catalog.sealed.is_sealed());
        assert_eq!(catalog.sealed, kui_widgets::Look::sealed(&TROUGH));
    }
}
