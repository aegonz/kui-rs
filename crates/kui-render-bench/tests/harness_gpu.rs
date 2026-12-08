//! The harness on this machine's GPU, through the synthetic scenes.
//!
//! The tests share the GPU, so each takes [`GPU`] first. Without an adapter
//! they fail, unless `KUI_RENDER_NO_GPU_OK=1` says the machine has none.
//! A control that needs the GPU still busy, which a loaded CPU can take
//! away, makes its test inconclusive rather than failed ([`vouched`],
//! F-356). So does a clock probe that a loaded CPU preempted
//! ([`inversion`], F-376). Both fail instead with `KUI_GPU_CONTROLS=strict`,
//! or on a quiet machine, where only a broken control fails to show
//! ([`inconclusive`], F-357).

use std::hint::black_box;
use std::io::Write;
use std::sync::Mutex;

use kui_render_bench::counters::{self, Counting, Region, Snapshot};
use kui_render_bench::gpu::OpenError;
// `KUI_GPU_CONTROLS=strict` fails a test none of whose runs its control
// vouched for: one parser in the crate (F-386).
use kui_render_bench::gpu_wait::{CONTROLS_ENV, strict_controls};
use kui_render_bench::harness::{
    self, Mode, OpenCx, RunResult, RunSpec, Scene, TargetSpec, ThreadClass,
};
use kui_render_bench::measure::clock::{ClockLabel, Probe};
use kui_render_bench::measure::pace::Pace;
use kui_render_bench::measure::timing::{FrameGpu, PassTimer, Placement, ReadRoute};
use kui_render_bench::noadapter::{NO_GPU_OK, env_flag};
use kui_render_bench::report::{self, ClockRows, Targets};
use kui_render_bench::scenes;
use kui_render_bench::wake::WakeSpec;

#[global_allocator]
static ALLOCATOR: Counting = counters::counting();

static GPU: Mutex<()> = Mutex::new(());

const SIZE: (u32, u32) = (3024, 1964);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

fn open(name: &str) -> Option<Box<dyn Scene>> {
    open_in(name, FORMAT)
}

fn open_in(name: &str, format: wgpu::TextureFormat) -> Option<Box<dyn Scene>> {
    let spec = TargetSpec {
        width: SIZE.0,
        height: SIZE.1,
        format,
    };
    let entry = scenes::find(name).expect("a registered scene");
    match (entry.open)(&OpenCx {
        retained: spec,
        drawable: spec,
        quad_slim_min: None,
    }) {
        Ok(scene) => Some(scene),
        Err(OpenError::NoAdapter(reason)) if env_flag(NO_GPU_OK) => {
            eprintln!("skipped: no adapter ({reason})");
            None
        }
        Err(err) => panic!("{name}: {err:?}"),
    }
}

fn spec(pace: Pace, mode: Mode, frames: usize, placement: Placement) -> RunSpec {
    RunSpec {
        pace,
        mode,
        frames,
        warmup: 12,
        placement,
        thread: ThreadClass::UserInteractive,
        gpu_util_during: false,
        wake: WakeSpec::default(),
    }
}

fn degenerate(run: &RunResult) -> (u64, usize, usize) {
    let rendered = run.recs.iter().filter(|r| r.rendered).count();
    let timed = run
        .recs
        .iter()
        .filter_map(|r| r.gpu)
        .filter(|g| g.frame_ns.is_some())
        .count();
    let bad = run
        .recs
        .iter()
        .filter_map(|r| r.gpu)
        .map(|g| u64::from(g.degenerate))
        .sum();
    (bad, timed, rendered)
}

/// Runs of [`resolve_after_completion_is_valid`]'s arms and control before
/// the test is inconclusive (F-356). The control reads stale ends only
/// while the GPU is still busy when the same-submit resolve runs; a loaded
/// CPU can let the GPU finish first (14 of 200 at a load of 42, the floor
/// of 2026-11-24). The arms' own assertions hold on every run. Three, not
/// kui-host's five: an attempt is 1,400 frames of `synthetic/fill`, and
/// five that are not kept took 31 s at a load near 20.
const ATTEMPTS: usize = 3;

/// Run `attempt` until its control vouches for it, at most [`ATTEMPTS`]
/// times. Each attempt checks the arms' own assertions (a failed one fails
/// the test, whatever the control showed) and returns `Err(why)` when its
/// control could not vouch. When no run vouched, [`inconclusive`] passes
/// or fails the test, with the line
/// `<test> (kui-render-bench harness_gpu): no run of <n> could vouch: <why>`.
fn vouched(test: &str, mut attempt: impl FnMut() -> Result<(), String>) {
    let strict = strict_controls();
    let mut reason = String::new();
    for run in 1..=ATTEMPTS {
        match attempt() {
            Ok(()) => return,
            Err(why) => {
                eprintln!("{test}: run {run} of {ATTEMPTS} not kept: {why}");
                reason = why;
            }
        }
    }
    inconclusive(
        strict,
        &format!(
            "{test} (kui-render-bench harness_gpu): no run of {ATTEMPTS} could vouch: {reason}"
        ),
    );
}

/// Pass as inconclusive with `INCONCLUSIVE: <line>; 1-minute load <n>` on
/// the process's stderr, or fail with that line ([`inconclusive_verdict`]).
/// Every inconclusive test of this file goes through here, so the line has
/// one form and one rule.
fn inconclusive(strict: bool, line: &str) {
    let load = harness::load_average();
    let line = format!("{line}; 1-minute load {load:.1}");
    if let Some(why) = inconclusive_verdict(strict, load) {
        panic!("{line}: {why}");
    }
    // Past the capture: libtest captures `eprintln!`, not the handle.
    let _ = writeln!(std::io::stderr().lock(), "INCONCLUSIVE: {line}");
}

/// Why a test whose control could not vouch fails instead of passing as
/// inconclusive, or `None` to pass. It fails with `strict`
/// ([`CONTROLS_ENV`]), and on a quiet machine: at a 1-minute load at most
/// [`CONTROL_MAX_LOAD`], or one that cannot be read, nothing takes the GPU
/// or the CPU away from the control, so a control that does not show is a
/// control that stopped working (F-357; F-356's review saw a blinded
/// detector pass for good as "inconclusive").
fn inconclusive_verdict(strict: bool, load: f64) -> Option<String> {
    if strict {
        Some(format!("{CONTROLS_ENV}=strict"))
    } else if load > CONTROL_MAX_LOAD {
        None
    } else {
        Some(format!(
            "the machine is quiet (1-minute load at most {CONTROL_MAX_LOAD}, or unreadable), so \
             the control must show"
        ))
    }
}

/// A loaded machine passes as inconclusive; a quiet one, or strict, fails
/// (F-357).
#[test]
fn an_inconclusive_control_fails_on_a_quiet_machine_or_strict() {
    assert_eq!(inconclusive_verdict(false, 26.4), None);
    assert_eq!(inconclusive_verdict(false, 8.01), None);
    for load in [8.0, 2.5, 0.0, f64::NAN] {
        let why = inconclusive_verdict(false, load).expect("quiet fails");
        assert!(why.contains("quiet"), "{load}: {why}");
    }
    for load in [26.4, 2.5, f64::NAN] {
        assert_eq!(
            inconclusive_verdict(true, load).as_deref(),
            Some("KUI_GPU_CONTROLS=strict")
        );
    }
}

/// `inconclusive` acts on the verdict: strict fails, whatever the load.
#[test]
#[should_panic(expected = "KUI_GPU_CONTROLS=strict")]
fn an_inconclusive_test_fails_when_strict() {
    inconclusive(
        true,
        "an_inconclusive_test_fails_when_strict (kui-render-bench harness_gpu)",
    );
}

/// A resolve after the frame completed reads every frame's passes, fresh,
/// in both modes. The control, run after the arms on each attempt: a
/// resolve in the frame's own submission (the measured failure) reads a
/// stale end on most frames, which shows that the arms ran while the GPU
/// was still busy, so their clean reading means something. Without that,
/// the attempt is not kept ([`vouched`]).
#[test]
fn resolve_after_completion_is_valid() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/fill") else {
        return;
    };
    vouched("resolve_after_completion_is_valid", || {
        for mode in [Mode::Wait, Mode::Free] {
            let run = harness::run(
                scene.as_mut(),
                &spec(Pace::BackToBack, mode, 600, Placement::AfterCompletion),
                None,
            );
            let (bad, timed, rendered) = degenerate(&run);
            assert_eq!((bad, timed, rendered), (0, 600, 600), "{mode:?}");
        }
        let run = harness::run(
            scene.as_mut(),
            &spec(Pace::BackToBack, Mode::Wait, 200, Placement::SameSubmit),
            None,
        );
        let (bad, timed, rendered) = degenerate(&run);
        if bad as usize * 2 > rendered {
            Ok(())
        } else {
            Err(format!(
                "a same-submit resolve read stale ends on only {bad} of {rendered} frames (it \
                 must on most; {timed} were timed, {} refused): likely the GPU was done before \
                 the resolve ran",
                rendered.saturating_sub(timed)
            ))
        }
    });
}

/// The 1-minute load above which `pacing_detects_overrun` skips its light
/// control (an unreadable load runs it), and above which
/// [`inconclusive_verdict`] lets a control that could not vouch pass: this
/// machine's performance cores (an M4 Pro, 8 of 12). At loads of 17 to 30
/// the light scene's wakes missed 120 Hz slots, failing one run in six at
/// 17-22 and every run at 26-30 (F-104).
const CONTROL_MAX_LOAD: f64 = 8.0;

#[test]
fn pacing_detects_overrun() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut slow) = open("synthetic/overrun") else {
        return;
    };
    let run = harness::run(
        slow.as_mut(),
        &spec(Pace::hz(120.0), Mode::Wait, 30, Placement::AfterCompletion),
        None,
    );
    assert!(
        !run.effective.valid && run.effective.hz < 100.0 && run.effective.missed > 0,
        "{:?}",
        run.effective
    );
    // Positive control: a light scene holds 120 Hz. The machine is shared,
    // so a loaded moment may cost a slot: one valid run of three is the bar.
    // Above CONTROL_MAX_LOAD it is skipped (F-104): the pacer's own rule is
    // held on a fake clock by `measure::pace`'s tests.
    let load = harness::load_average();
    if load > CONTROL_MAX_LOAD {
        // Straight to stderr: the test harness captures eprintln! from a
        // passing test, and the gate's log should show the skip.
        let _ = writeln!(
            std::io::stderr(),
            "pacing_detects_overrun: the light control is skipped: 1-minute load {load:.1} \
             is above {CONTROL_MAX_LOAD}"
        );
        return;
    }
    let mut light = open("synthetic/clear").expect("opened above");
    let runs: Vec<_> = (0..3)
        .map(|_| {
            harness::run(
                light.as_mut(),
                &spec(Pace::hz(120.0), Mode::Wait, 120, Placement::AfterCompletion),
                None,
            )
            .effective
        })
        .collect();
    assert!(runs.iter().any(|e| e.valid), "{runs:?}");
}

#[test]
fn clock_label_flips_with_load_mode() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/fill") else {
        return;
    };
    let mut probe = Probe::new(scene.device(), scene.queue()).expect("TIMESTAMP_QUERY");
    let targets = Targets {
        format: FORMAT,
        retained: [SIZE.0, SIZE.1],
        drawable: [SIZE.0, SIZE.1],
    };
    let mut reports = Vec::new();
    for pace in [Pace::hz(120.0), Pace::BackToBack] {
        let run = harness::run(
            scene.as_mut(),
            &spec(pace, Mode::Wait, 240, Placement::AfterCompletion),
            Some(&mut probe),
        );
        reports.push(report::summarize("synthetic/fill", &run, targets));
    }
    report::label_clocks(&mut reports);
    // The probe measured every time: a dead probe would leave both labels
    // inconclusive and pass the asserts below.
    for r in &reports {
        for probe in [r.clock.probe_before_us, r.clock.probe_after_us] {
            assert!(probe.is_some_and(|p| p > 0.0), "{:?}", r.clock);
        }
    }
    let strict = strict_controls();
    let (paced, b2b) = (&reports[0].clock, &reports[1].clock);
    eprintln!(
        "clock labels on this machine: paced {}, back to back {} ({paced:?}, {b2b:?})",
        paced.label, b2b.label
    );
    // Inconclusive, mixed or same-state readings are allowed and reported:
    // on this machine the probe after a fast back-to-back run has read the
    // slow clock (23 us against a 13.9 us reference), so a back-to-back
    // `low` is a reading, not a bug. An inverted pair on sane probes is a
    // bug. On a probe a loaded CPU preempted it is no reading, and goes to
    // `inconclusive` (F-376), which passes or fails it. The label
    // rule itself is held by the clock module's unit tests.
    match inversion(paced, b2b) {
        Inversion::NotInverted => {}
        Inversion::Inverted => {
            panic!("inverted: the paced light phase read high and back to back low")
        }
        Inversion::Preempted(probes) => inconclusive(
            strict,
            &format!(
                "clock_label_flips_with_load_mode (kui-render-bench harness_gpu): inverted (paced \
                 high, back to back low) on a preempted probe, {probes}"
            ),
        ),
    }
}

/// A clock probe reading above this many times the session's reference
/// was disturbed ("preempted"), not slowed by the GPU clock: the slow clock
/// reads under 2 times it (23 us against 13.9 us). F-329's floor read 253.5
/// and 290.5 us against a 7.584 us reference at a load near 20. The cause
/// is *(inferred)*: a reading is the median of `PROBE_ITERATIONS` (16)
/// timed passes, each waited for, and both readings sat at 33 and 38 times
/// the reference, so at least half of each reading's passes were slowed:
/// whatever slowed them (other work on the GPU, such as the floor's other
/// GPU tests, or a CPU that left the passes waiting) lasted through the
/// reading, not one pass.
const PREEMPTED_RATIO: f64 = 5.0;

/// A clock probe reading above this many microseconds is no reading either,
/// whatever its reference: quiet readings are 7.5 to 24 us, and the slow
/// clock reads under 2 times the reference. At a load near 26 the
/// reference itself was slowed (probes 190 to 740 us against references of
/// 233 to 277 us), so no ratio could see it (F-376, Fable's review).
const PREEMPTED_US: f64 = 100.0;

/// What [`clock_label_flips_with_load_mode`]'s two labels show (F-376).
#[derive(Debug, PartialEq)]
enum Inversion {
    /// Not inverted.
    NotInverted,
    /// Paced `high` and back to back `low` with every probe sane: a bug.
    Inverted,
    /// Inverted, with these probes above [`PREEMPTED_RATIO`] times their
    /// reference or above [`PREEMPTED_US`]: no reading.
    Preempted(String),
}

/// Whether the paced and back-to-back rows read inverted, and whether a
/// preempted probe can explain it. A row with no reference, or a zero or
/// NaN one, excuses nothing by ratio; a probe above [`PREEMPTED_US`]
/// excuses the pair whatever its reference.
///
/// Both rows are checked, though the clock module's rule cannot label a
/// paced row `high` with a probe that far above the reference today (a
/// `high` row's probes sit within its low ratio of it): a change to that
/// rule must not let a paced row's preempted probe go unread.
fn inversion(paced: &ClockRows, b2b: &ClockRows) -> Inversion {
    if !(paced.label == ClockLabel::High.as_str() && b2b.label == ClockLabel::Low.as_str()) {
        return Inversion::NotInverted;
    }
    let mut preempted = Vec::new();
    for (row, rows) in [("paced", paced), ("back to back", b2b)] {
        let reference = rows.probe_ref_us.filter(|r| *r > 0.0);
        for (when, probe) in [
            ("before", rows.probe_before_us),
            ("after", rows.probe_after_us),
        ] {
            let Some(us) = probe else {
                continue;
            };
            if let Some(reference) = reference.filter(|r| us > PREEMPTED_RATIO * r) {
                preempted.push(format!(
                    "{row} {when} {us} us against a {reference} us reference"
                ));
            } else if us > PREEMPTED_US {
                preempted.push(format!("{row} {when} {us} us, above {PREEMPTED_US} us"));
            }
        }
    }
    if preempted.is_empty() {
        Inversion::Inverted
    } else {
        Inversion::Preempted(preempted.join(", "))
    }
}

fn clock_rows(label: ClockLabel, before: f64, after: f64, reference: f64) -> ClockRows {
    ClockRows {
        label: label.as_str(),
        probe_before_us: Some(before),
        probe_after_us: Some(after),
        probe_ref_us: Some(reference),
        ratio_to_back_to_back: Some(1.0),
    }
}

/// F-329's floor: the back-to-back probes preempted, so its inverted pair
/// is no reading.
#[test]
fn an_inversion_on_a_preempted_probe_is_no_reading() {
    let paced = clock_rows(ClockLabel::High, 7.584, 7.917, 7.584);
    let b2b = clock_rows(ClockLabel::Low, 253.5, 290.5, 7.584);
    assert_eq!(
        inversion(&paced, &b2b),
        Inversion::Preempted(
            "back to back before 253.5 us against a 7.584 us reference, \
             back to back after 290.5 us against a 7.584 us reference"
                .to_owned()
        )
    );
    // One probe is enough, in either row (the paced row's readings here are
    // ones today's label rule would call unknown: see `inversion`).
    let paced = clock_rows(ClockLabel::High, 7.6, 40.0, 7.584);
    let b2b = clock_rows(ClockLabel::Low, 14.0, 14.5, 7.584);
    assert!(matches!(inversion(&paced, &b2b), Inversion::Preempted(_)));
}

/// The broken copy (F-376): a label rule that inverts the pair with sane
/// probes, the slow clock's 2 times included, is still a failure.
#[test]
fn an_inversion_on_sane_probes_is_a_bug() {
    let paced = clock_rows(ClockLabel::High, 7.6, 7.9, 7.584);
    let b2b = clock_rows(ClockLabel::Low, 14.0, 15.0, 7.584);
    assert_eq!(inversion(&paced, &b2b), Inversion::Inverted);
    // Exactly the ratio is still sane.
    let b2b = clock_rows(ClockLabel::Low, 5.0 * 7.584, 14.0, 7.584);
    assert_eq!(inversion(&paced, &b2b), Inversion::Inverted);
}

/// A row with no usable reference excuses nothing by ratio: probes 8 to 12
/// times the paced row's reference, but under [`PREEMPTED_US`], leave the
/// pair a bug. Over it, they excuse it still.
#[test]
fn a_row_without_a_reference_cannot_excuse_an_inversion() {
    let paced = clock_rows(ClockLabel::High, 7.6, 7.9, 7.584);
    for reference in [None, Some(0.0), Some(f64::NAN)] {
        let mut b2b = clock_rows(ClockLabel::Low, 60.0, 90.0, 7.584);
        b2b.probe_ref_us = reference;
        assert_eq!(
            inversion(&paced, &b2b),
            Inversion::Inverted,
            "{reference:?}"
        );
        b2b.probe_after_us = Some(290.5);
        assert_eq!(
            inversion(&paced, &b2b),
            Inversion::Preempted("back to back after 290.5 us, above 100 us".to_owned()),
            "{reference:?}"
        );
    }
}

/// Every probe slowed, the reference too (load 26, Fable's example): each
/// ratio is under [`PREEMPTED_RATIO`], but every probe is above
/// [`PREEMPTED_US`], so the pair is no reading. Exactly the bound is sane.
#[test]
fn an_inversion_with_the_reference_slowed_too_is_no_reading() {
    let paced = clock_rows(ClockLabel::High, 190.0, 200.0, 190.0);
    let b2b = clock_rows(ClockLabel::Low, 500.0, 740.0, 190.0);
    assert_eq!(
        inversion(&paced, &b2b),
        Inversion::Preempted(
            "paced before 190 us, above 100 us, paced after 200 us, above 100 us, \
             back to back before 500 us, above 100 us, back to back after 740 us, above 100 us"
                .to_owned()
        )
    );
    let paced = clock_rows(ClockLabel::High, 30.0, 31.0, 30.0);
    let b2b = clock_rows(ClockLabel::Low, 100.0, 90.0, 30.0);
    assert_eq!(inversion(&paced, &b2b), Inversion::Inverted);
}

#[test]
fn only_paced_high_and_back_to_back_low_is_inverted() {
    let at = |label| clock_rows(label, 300.0, 300.0, 7.584);
    for (paced, b2b) in [
        (ClockLabel::Low, ClockLabel::High),
        (ClockLabel::High, ClockLabel::High),
        (ClockLabel::Low, ClockLabel::Low),
        (ClockLabel::Mixed, ClockLabel::Low),
        (ClockLabel::High, ClockLabel::Inconclusive),
    ] {
        assert_eq!(
            inversion(&at(paced), &at(b2b)),
            Inversion::NotInverted,
            "{paced:?} {b2b:?}"
        );
    }
}

#[test]
fn timestamps_follow_the_work() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (Some(mut fill), Some(mut clear)) = (open("synthetic/fill"), open("synthetic/clear"))
    else {
        return;
    };
    let run = |scene: &mut dyn Scene| {
        harness::run(
            scene,
            &spec(
                Pace::BackToBack,
                Mode::Wait,
                200,
                Placement::AfterCompletion,
            ),
            None,
        )
    };
    let p50 = |run: &RunResult| {
        let mut v: Vec<f64> = run
            .recs
            .iter()
            .filter_map(|r| r.gpu.and_then(|g| g.frame_ns))
            .collect();
        assert!(!v.is_empty(), "no frame was timed");
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    let (heavy, light) = (run(fill.as_mut()), run(clear.as_mut()));
    assert!(
        p50(&heavy) > 2.0 * p50(&light),
        "eight full-target blends read {} ns against one clear's {} ns",
        p50(&heavy),
        p50(&light)
    );
    // The passes lie inside the whole-submit bracket.
    let pairs: Vec<(f64, f64)> = heavy
        .recs
        .iter()
        .filter_map(|r| Some((r.cb?.frame_ms, r.gpu?.frame_ns? / 1e6)))
        .collect();
    let inside = pairs.iter().filter(|(cb, ts)| *cb >= 0.98 * ts).count();
    assert!(
        pairs.len() >= 190 && inside * 100 >= pairs.len() * 95,
        "{inside} of {} frames have the bracket around the passes",
        pairs.len()
    );
}

/// The route test's slots: three, so the copy's per-slot offset and
/// readback are exercised.
const SLOTS: usize = 3;

#[test]
fn mapped_and_map_async_reads_agree() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(scene) = open("synthetic/clear") else {
        return;
    };
    let (device, queue) = (scene.device(), scene.queue());
    let query = device.create_query_set(&wgpu::QuerySetDescriptor {
        label: Some("shared"),
        ty: wgpu::QueryType::Timestamp,
        count: 2 * SLOTS as u32,
    });
    let mut mapped = PassTimer::adopt_routed(
        device,
        queue,
        query.clone(),
        1,
        SLOTS,
        Placement::AfterCompletion,
        ReadRoute::Mapped,
    )
    .expect("TIMESTAMP_QUERY");
    let mut copied = PassTimer::adopt_routed(
        device,
        queue,
        query,
        1,
        SLOTS,
        Placement::AfterCompletion,
        ReadRoute::MapAsync,
    )
    .expect("TIMESTAMP_QUERY");
    assert_eq!(mapped.read_route(), ReadRoute::Mapped);
    assert_eq!(copied.read_route(), ReadRoute::MapAsync);
    let target = device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: 256,
                height: 256,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        })
        .create_view(&wgpu::TextureViewDescriptor::default());
    // Frames 0..20 write their pass's timestamps; frame 20 claims to but
    // writes none, so its slot still holds frame 17's samples: stale.
    for frame in 0..=20 {
        let fresh = frame < 20;
        assert!(mapped.begin(frame) && copied.begin(frame));
        mapped.set_used(1);
        copied.set_used(1);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: None,
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: if fresh { mapped.writes(0) } else { None },
            occlusion_query_set: None,
            multiview_mask: None,
        }));
        let index = queue
            .submit([encoder.finish()])
            .expect("a live device submits");
        mapped.submitted(index.clone());
        copied.submitted(index);
        let (mut a, mut b) = (None::<FrameGpu>, None::<FrameGpu>);
        mapped.finish(device, queue, Some(frame), &mut |_, g| a = Some(g));
        copied.finish(device, queue, Some(frame), &mut |_, g| b = Some(g));
        let (a, b) = (a.expect("mapped read"), b.expect("copied read"));
        assert_eq!(a, b, "frame {frame}");
        if fresh {
            assert!(a.frame_ns.is_some() && !a.stale, "frame {frame}: {a:?}");
        } else {
            assert!(a.stale && a.frame_ns.is_none(), "frame {frame}: {a:?}");
        }
    }
}

#[test]
fn region_split_counts_wgpu_apart() {
    // The counters are per thread, so other tests running meanwhile add
    // nothing; the lock only keeps the GPU tests apart.
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = Snapshot::now();
    {
        let _own = Region::Own.enter();
        black_box(vec![1_u8; 24]);
        {
            let _wgpu = Region::Wgpu.enter();
            black_box(vec![2_u8; 40]);
        }
        black_box(vec![3_u8; 8]);
    }
    black_box(vec![4_u8; 8]);
    let delta = Snapshot::now().since(before);
    let own = delta.region(Region::Own);
    let wgpu = delta.region(Region::Wgpu);
    assert_eq!((own.allocs, own.alloc_bytes), (2, 32));
    assert_eq!((wgpu.allocs, wgpu.alloc_bytes), (1, 40));
}

#[test]
fn harness_adds_nothing_to_the_own_region() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/clear") else {
        return;
    };
    for mode in [Mode::Wait, Mode::Free] {
        let run = harness::run(
            scene.as_mut(),
            &spec(Pace::BackToBack, mode, 200, Placement::AfterCompletion),
            None,
        );
        let own: u64 = run.recs.iter().map(|r| r.own.allocs).sum();
        let measure: u64 = run.recs.iter().map(|r| r.measure.allocs).sum();
        let wgpu: u64 = run.recs.iter().map(|r| r.wgpu.allocs).sum();
        assert_eq!(
            own, 0,
            "{mode:?}: the scene and the harness allocate nothing of their own"
        );
        // Positive controls: the counter is live in the other regions.
        assert!(
            measure > 0 && wgpu > 0,
            "{mode:?}: measure {measure}, wgpu {wgpu}"
        );
    }
}

/// A phase that holds the bench's own work (the pre sentinel inside the
/// quad scene's "encode+submit") is reported without it, so the phases add
/// up to no more than the frame, which leaves that work out too.
#[test]
fn phase_marks_leave_the_bench_work_out() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open_in("quads/1k/tick", FORMAT) else {
        return;
    };
    let run = harness::run(
        scene.as_mut(),
        &spec(Pace::BackToBack, Mode::Wait, 60, Placement::AfterCompletion),
        None,
    );
    assert!(
        run.recs.iter().all(|r| r.rendered && r.measure_us > 0.0),
        "every frame is rendered and bracketed"
    );
    for (f, rec) in run.recs.iter().enumerate() {
        let phases: f32 = rec.cpu_us.iter().flatten().sum();
        assert!(
            phases <= rec.frame_us + 1.0,
            "frame {f}: phases {phases} us > frame {} us (bench work {} us)",
            rec.frame_us,
            rec.measure_us
        );
    }
}
