//! What a run reports.
//!
//! GPU time p50/p95/p99 from pass timestamps and from the whole-submit
//! bracket, CPU time per phase, allocations per frame by region, the
//! effective rate and its validity, the clock label, the load and the quiet
//! locks.
//!
//! GPU rows are advisory (renderer-spine ruling 11): printed, never gated.
//! A GPU p95 or p99 taken under a 1-minute load above [`LOADED_ABOVE`] is
//! printed with a LOADED label and must not be read against a pass bar.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

use crate::counters::{self, Totals};
use crate::harness::{FrameRec, RunResult};
use crate::measure::clock::{self, ClockInputs, ClockLabel};
use crate::measure::stats::Summary;
use crate::measure::timing::ReadRoute;
use crate::wake::WakeResult;
use crate::wake::cpu::CoreLayout;

/// A run whose load average exceeds this is LOADED.
pub const LOADED_ABOVE: f64 = 4.0;

/// One measure's percentiles.
#[derive(Clone, Copy, Debug, Serialize, PartialEq)]
pub struct Stat {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub min: f64,
    pub max: f64,
    pub mean: f64,
}

impl Stat {
    fn of(samples: impl Iterator<Item = f64>) -> Option<Self> {
        let mut v: Vec<f64> = samples.collect();
        Summary::of(&mut v).map(|s| Self {
            n: s.n,
            p50: s.p50,
            p95: s.p95,
            p99: s.p99,
            min: s.min,
            max: s.max,
            mean: s.mean,
        })
    }
}

/// GPU time of a run, in milliseconds.
#[derive(Clone, Debug, Serialize)]
pub struct GpuRows {
    /// First pass begin to last pass end, from timestamps.
    pub frame_ms: Option<Stat>,
    pub passes_ms: BTreeMap<String, Stat>,
    /// The whole-submit bracket (sentinels).
    pub cb_frame_ms: Option<Stat>,
    pub cb_frame_end_ms: Option<Stat>,
    /// Passes whose end was not after their begin, over the run.
    pub ts_degenerate: u64,
    /// Frames whose slot still held an earlier frame's samples.
    pub ts_stale: u64,
    /// Completion polls that failed other than by timing out.
    pub poll_errors: u64,
    pub frames_timed: usize,
    pub read_route: &'static str,
}

/// Allocations per frame in one region.
#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct RegionRows {
    pub allocs_per_frame_mean: f64,
    pub allocs_per_frame_max: u64,
    pub allocs_total: u64,
    pub bytes_total: u64,
}

impl RegionRows {
    fn of(recs: &[FrameRec], get: fn(&FrameRec) -> Totals) -> Self {
        let total = recs.iter().map(get).fold(Totals::default(), counters::sum);
        Self {
            allocs_per_frame_mean: if recs.is_empty() {
                0.0
            } else {
                total.allocs as f64 / recs.len() as f64
            },
            allocs_per_frame_max: recs.iter().map(|r| get(r).allocs).max().unwrap_or(0),
            allocs_total: total.allocs,
            bytes_total: total.alloc_bytes,
        }
    }
}

/// The clock state of a run.
#[derive(Clone, Debug, Serialize)]
pub struct ClockRows {
    pub label: &'static str,
    pub probe_before_us: Option<f64>,
    pub probe_after_us: Option<f64>,
    pub probe_ref_us: Option<f64>,
    /// This run's GPU p50 over the same scene's back-to-back p50.
    pub ratio_to_back_to_back: Option<f64>,
}

/// One run's report.
#[derive(Clone, Debug, Serialize)]
pub struct RunReport {
    pub scene: String,
    /// `paced` or `back-to-back`.
    pub pace: &'static str,
    pub target_hz: Option<f64>,
    pub period_us: Option<f64>,
    pub mode: &'static str,
    pub placement: &'static str,
    pub format: String,
    pub retained: [u32; 2],
    pub drawable: [u32; 2],
    pub frames: usize,
    pub warmup: usize,
    pub rendered: usize,
    pub effective_hz: f64,
    /// Paced: effective rate at least 0.98 of the target.
    pub valid: bool,
    /// Slots the bench's thread skipped, having come back for its next
    /// frame a whole period or more late (`measure::pace`). A headless run
    /// presents nothing, so this counts no dropped frame. The GPU may have
    /// been on time or, in wait mode, may be the cause: `wait` in `cpu_us`
    /// tells. Zero does not mean every frame started on time: `start_late`
    /// in `cpu_us` shows that.
    pub missed_slots: u64,
    pub slot_waits: u64,
    /// `None` without `TIMESTAMP_QUERY`; see `gpu_unmeasured`.
    pub gpu: Option<GpuRows>,
    pub gpu_unmeasured: Option<&'static str>,
    pub cpu_us: BTreeMap<String, Stat>,
    pub own: RegionRows,
    pub wgpu: RegionRows,
    pub measure: RegionRows,
    pub clock: ClockRows,
    pub load_before: f64,
    pub load_after: f64,
    pub loaded: bool,
    /// The GPU's device utilisation before and after the run, in percent
    /// (the reading after includes the run's own work).
    pub gpu_util_before_pct: Option<u32>,
    pub gpu_util_after_pct: Option<u32>,
    /// Its readings during the frames, with `--gpu-util-during` (see
    /// [`crate::preflight`]).
    pub gpu_util_during_pct: Option<Vec<u32>>,
    /// Rendered frames that overlapped such a reading, left out of the
    /// timing rows.
    pub frames_util_overlap: usize,
    /// The run thread's scheduling class.
    pub thread_class: &'static str,
    pub locks: Vec<(String, &'static str)>,
    /// The wake-cost study's row ([`crate::wake`]).
    pub wake: WakeRows,
}

/// Frames or readings on one cluster.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct ClusterShare {
    /// [`CoreLayout::cluster`]'s name, or `core<N>` outside the layout.
    pub cluster: String,
    pub count: u64,
    pub share: f64,
}

/// One run's row of the wake-cost table: every arm, the same columns.
#[derive(Clone, Debug, Default, Serialize)]
pub struct WakeRows {
    /// The arm ([`crate::wake::WakeSpec::label`]).
    pub arm: String,
    /// A ramp-time arm (a spin before the slot); its frames are not the
    /// product's.
    pub not_for_product: bool,
    /// The kernel's class for the run thread after its class call.
    pub class_seen: &'static str,
    /// The renderer's part of the frame: the frame call less the app's
    /// `delta` phase, as the acceptance run times it.
    pub frame_cpu_us: Option<Stat>,
    pub poll_us: Option<Stat>,
    /// The `apply` phase: the upload, on a tick scene.
    pub upload_us: Option<Stat>,
    /// How late each frame started after its slot.
    pub start_late_us: Option<Stat>,
    /// Paced frames whose lateness plus busy time (to the end of the
    /// settle) passed the period. In `--mode wait` the busy time includes
    /// the wait for the GPU, so the count is comparable with the
    /// acceptance run's CPU-only count in `--mode free` only.
    pub late_frames: u64,
    /// With counters, over the frame call: instructions, cycles, and
    /// cycles per µs of the call's wall time (MHz). The MHz is a lower
    /// bound: time the call spent blocked or preempted counts, cycles do
    /// not.
    pub instructions: Option<Stat>,
    pub cycles: Option<Stat>,
    pub mhz: Option<Stat>,
    /// With counters: frames by the core and the cluster they started on.
    pub frame_cores: Vec<u64>,
    pub clusters: Vec<ClusterShare>,
    /// With side work: the busy thread's readings by cluster.
    pub side_clusters: Vec<ClusterShare>,
    /// With a spin before the slot: measured waits that spun (a sleep that
    /// woke after the slot spins nothing), and the spin each wait did.
    pub spun: u64,
    pub spin_us: Option<Stat>,
    pub layout: Option<CoreLayout>,
    #[serde(flatten)]
    pub arms: WakeResult,
}

/// Counts per core number, grouped by `layout`'s clusters in core order.
pub fn cluster_shares(layout: Option<&CoreLayout>, cores: &[u64]) -> Vec<ClusterShare> {
    let total: u64 = cores.iter().sum();
    let mut out: Vec<ClusterShare> = Vec::new();
    for (core, &count) in cores.iter().enumerate().filter(|(_, n)| **n > 0) {
        let name = layout
            .and_then(|l| l.cluster(core as u32))
            .unwrap_or_else(|| format!("core{core}"));
        match out.iter_mut().find(|s| s.cluster == name) {
            Some(share) => share.count += count,
            None => out.push(ClusterShare {
                cluster: name,
                count,
                share: 0.0,
            }),
        }
    }
    for share in &mut out {
        share.share = share.count as f64 / total.max(1) as f64;
    }
    out
}

fn wake_rows(run: &RunResult, kept: &[&FrameRec], cpu_us: &BTreeMap<String, Stat>) -> WakeRows {
    let delta = run.phases.iter().position(|p| *p == "delta");
    let renderer =
        |r: &FrameRec| f64::from(r.frame_us - delta.and_then(|i| r.cpu_us[i]).unwrap_or(0.0));
    let counted = || kept.iter().filter_map(|r| r.counts.map(|c| (r, c)));
    let period_us = run.spec.pace.target_hz().map(|hz| 1e6 / hz);
    let mut frame_cores = Vec::new();
    for core in kept.iter().filter_map(|r| r.core) {
        let at = core as usize;
        if frame_cores.len() <= at {
            frame_cores.resize(at + 1, 0);
        }
        frame_cores[at] += 1;
    }
    let side = run
        .wake
        .side
        .as_ref()
        .map_or(&[][..], |s| s.cores.as_slice());
    WakeRows {
        arm: run.spec.wake.label(run.spec.thread.as_str()),
        not_for_product: run.spec.wake.not_for_product(),
        class_seen: run.class_seen,
        frame_cpu_us: Stat::of(kept.iter().map(|r| renderer(r))),
        poll_us: cpu_us.get("poll").copied(),
        upload_us: cpu_us.get("apply").copied(),
        start_late_us: cpu_us.get("start_late").copied(),
        late_frames: period_us.map_or(0, |period| {
            run.recs
                .iter()
                .filter(|r| r.rendered && f64::from(r.late_us + r.busy_us) > period)
                .count() as u64
        }),
        instructions: Stat::of(counted().map(|(_, c)| c.instructions as f64)),
        cycles: Stat::of(counted().map(|(_, c)| c.cycles as f64)),
        mhz: Stat::of(
            counted()
                .map(|(r, c)| c.cycles as f64 / f64::from((r.frame_us + r.measure_us).max(0.001))),
        ),
        clusters: cluster_shares(run.layout.as_ref(), &frame_cores),
        frame_cores,
        side_clusters: cluster_shares(run.layout.as_ref(), side),
        spun: kept.iter().filter(|r| r.spin_us > 0.0).count() as u64,
        spin_us: run
            .spec
            .wake
            .not_for_product()
            .then(|| Stat::of(kept.iter().map(|r| f64::from(r.spin_us))))
            .flatten(),
        layout: run.layout.clone(),
        arms: run.wake.clone(),
    }
}

/// The target settings a run was opened with, for its report.
#[derive(Clone, Copy, Debug)]
pub struct Targets {
    pub format: wgpu::TextureFormat,
    pub retained: [u32; 2],
    pub drawable: [u32; 2],
}

/// Summarise a run. The clock label is filled by [`label_clocks`].
///
/// The timing rows (GPU and CPU) leave out frames that overlapped a
/// utilisation reading ([`FrameRec::util_overlap`]); the fault counts and
/// `frames_timed` cover every rendered frame.
pub fn summarize(scene: &str, run: &RunResult, targets: Targets) -> RunReport {
    let recs = &run.recs;
    let rendered: Vec<&FrameRec> = recs.iter().filter(|r| r.rendered).collect();
    let kept: Vec<&FrameRec> = rendered
        .iter()
        .copied()
        .filter(|r| !r.util_overlap)
        .collect();
    let gpu = run.read_route.map(|route| {
        let timed = || rendered.iter().filter_map(|r| r.gpu);
        let kept_timed = || kept.iter().filter_map(|r| r.gpu);
        let passes_ms = run
            .passes
            .iter()
            .enumerate()
            .filter_map(|(i, name)| {
                Stat::of(
                    kept_timed()
                        .filter_map(|g| g.passes.get(i).copied().flatten())
                        .map(|ns| ns / 1e6),
                )
                .map(|s| ((*name).to_owned(), s))
            })
            .collect();
        GpuRows {
            frame_ms: Stat::of(kept_timed().filter_map(|g| g.frame_ns).map(|ns| ns / 1e6)),
            passes_ms,
            cb_frame_ms: Stat::of(kept.iter().filter_map(|r| r.cb).map(|c| c.frame_ms)),
            cb_frame_end_ms: Stat::of(kept.iter().filter_map(|r| r.cb).map(|c| c.frame_end_ms)),
            ts_degenerate: timed().map(|g| u64::from(g.degenerate)).sum(),
            ts_stale: timed().filter(|g| g.stale).count() as u64,
            poll_errors: run.poll_errors,
            frames_timed: timed().count(),
            read_route: match route {
                ReadRoute::Mapped => "mapped",
                ReadRoute::MapAsync => "map-async",
            },
        }
    });
    let mut cpu_us = BTreeMap::new();
    for (i, name) in run.phases.iter().enumerate() {
        if let Some(s) = Stat::of(kept.iter().filter_map(|r| r.cpu_us[i]).map(f64::from)) {
            cpu_us.insert((*name).to_owned(), s);
        }
    }
    if let Some(s) = Stat::of(kept.iter().filter_map(|r| r.submit_us).map(f64::from)) {
        cpu_us.insert("submit".to_owned(), s);
    }
    for (name, get) in [
        ("frame", (|r: &FrameRec| r.frame_us) as fn(&FrameRec) -> f32),
        ("wait", |r| r.wait_us),
        ("measure", |r| r.measure_us),
        ("start_late", |r| r.late_us),
    ] {
        if let Some(s) = Stat::of(kept.iter().map(|r| f64::from(get(r)))) {
            cpu_us.insert(name.to_owned(), s);
        }
    }
    let target_hz = run.spec.pace.target_hz();
    let wake = wake_rows(run, &kept, &cpu_us);
    RunReport {
        scene: scene.to_owned(),
        pace: if target_hz.is_some() {
            "paced"
        } else {
            "back-to-back"
        },
        target_hz,
        period_us: target_hz.map(|hz| 1e6 / hz),
        mode: run.spec.mode.as_str(),
        placement: match run.spec.placement {
            crate::measure::timing::Placement::AfterCompletion => "after-completion",
            crate::measure::timing::Placement::SameSubmit => "same-submit",
        },
        format: format!("{:?}", targets.format),
        retained: targets.retained,
        drawable: targets.drawable,
        frames: recs.len(),
        warmup: run.spec.warmup,
        rendered: rendered.len(),
        effective_hz: run.effective.hz,
        valid: run.effective.valid,
        missed_slots: run.effective.missed,
        slot_waits: run.slot_waits,
        gpu_unmeasured: gpu
            .is_none()
            .then_some(crate::noadapter::NO_TIMESTAMPS_LABEL),
        gpu,
        cpu_us,
        own: RegionRows::of(recs, |r| r.own),
        wgpu: RegionRows::of(recs, |r| r.wgpu),
        measure: RegionRows::of(recs, |r| r.measure),
        clock: ClockRows {
            label: ClockLabel::Inconclusive.as_str(),
            probe_before_us: run.probe_before_us,
            probe_after_us: run.probe_after_us,
            probe_ref_us: None,
            ratio_to_back_to_back: None,
        },
        load_before: run.load_before,
        load_after: run.load_after,
        loaded: run.load_before > LOADED_ABOVE || run.load_after > LOADED_ABOVE,
        gpu_util_before_pct: run.gpu_util_before,
        gpu_util_after_pct: run.gpu_util_after,
        gpu_util_during_pct: run.gpu_util_during.clone(),
        frames_util_overlap: rendered.len() - kept.len(),
        thread_class: run.spec.thread.as_str(),
        locks: run
            .locks
            .iter()
            .map(|l| (l.path.clone(), l.state))
            .collect(),
        wake,
    }
}

/// Label every run's clock state.
///
/// Each run is read against the same scene's back-to-back run (same mode
/// and format; only a valid one with settled probes) and the session's
/// fastest probe. The fastest probe is read from runs whose own probes
/// agree, and the contrast from runs whose probes also sit on one side of
/// it ([`clock::probes_settled`]; the fastest run always does, so the
/// reference does not move). A session without contrast labels every run
/// `inconclusive` ([`clock::session_reference`]), except a run whose own
/// probes disagree, straddle the reference or are missing, which stays
/// `unknown`.
pub fn label_clocks(runs: &mut [RunReport]) {
    let readings = |r: &RunReport| [r.clock.probe_before_us, r.clock.probe_after_us];
    let agree =
        |r: &RunReport| clock::probes_agree(r.clock.probe_before_us, r.clock.probe_after_us);
    let (probe_ref, _) = clock::session_reference(
        runs.iter()
            .filter(|r| agree(r))
            .flat_map(readings)
            .flatten(),
    );
    let settled = |r: &RunReport| {
        clock::probes_settled(r.clock.probe_before_us, r.clock.probe_after_us, probe_ref)
    };
    let (_, contrast) = clock::session_reference(
        runs.iter()
            .filter(|r| settled(r))
            .flat_map(readings)
            .flatten(),
    );
    let p50 = |r: &RunReport| r.gpu.as_ref().and_then(|g| g.frame_ms).map(|s| s.p50);
    let same = |a: &RunReport, b: &RunReport| {
        a.scene == b.scene && a.mode == b.mode && a.format == b.format
    };
    let b2b: Vec<(usize, Option<f64>, Option<f64>)> = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.pace == "back-to-back" && r.valid && settled(r))
        .map(|(i, r)| (i, p50(r), r.clock.probe_after_us))
        .collect();
    for i in 0..runs.len() {
        let back = b2b.iter().find(|(j, _, _)| same(&runs[*j], &runs[i]));
        let run = &mut runs[i];
        let mine = p50(run);
        let back_p50 = back.and_then(|b| b.1);
        run.clock.probe_ref_us = probe_ref;
        run.clock.ratio_to_back_to_back = mine.zip(back_p50).map(|(a, b)| a / b);
        let label = clock::label(ClockInputs {
            back_to_back: run.pace == "back-to-back",
            p50: mine,
            back_to_back_p50: back_p50,
            back_to_back_probe_us: back.and_then(|b| b.2),
            probe_before_us: run.clock.probe_before_us,
            probe_after_us: run.clock.probe_after_us,
            probe_ref_us: probe_ref,
        });
        run.clock.label = if contrast || label == ClockLabel::Unknown {
            label
        } else {
            ClockLabel::Inconclusive
        }
        .as_str();
    }
}

fn ms(s: Option<&Stat>, loaded: bool) -> String {
    s.map_or_else(
        || "-".to_owned(),
        |s| {
            format!(
                "{:.3}/{:.3}/{:.3}{}",
                s.p50,
                s.p95,
                s.p99,
                if loaded { " LOADED" } else { "" }
            )
        },
    )
}

/// The wake-cost table's row for a run: `wake` then `key=value` columns,
/// the same in every arm, so the rows of several quiet commands line up.
pub fn wake_line(r: &RunReport) -> String {
    let w = &r.wake;
    let pair = |s: Option<Stat>, digits: usize| {
        s.map_or_else(
            || "-".to_owned(),
            |s| format!("{:.digits$}/{:.digits$}", s.p50, s.p99),
        )
    };
    let p50 = |s: Option<Stat>| s.map_or_else(|| "-".to_owned(), |s| format!("{:.0}", s.p50));
    let shares = |shares: &[ClusterShare]| {
        if shares.is_empty() {
            return "-".to_owned();
        }
        shares
            .iter()
            .map(|s| format!("{}={:.1}%", s.cluster, s.share * 100.0))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "wake arm={} scene={} pace={} frames={} valid={} frame_cpu_us={} poll_us={} \
         upload_us_p50={} late_frames={} start_late_us={} spin_us={} spun={} instructions_p50={} \
         cycles_p50={} mhz_p50={} clusters={} side={} class={}/{}/{} errors={}{}",
        w.arm,
        r.scene,
        r.target_hz
            .map_or_else(|| "back-to-back".to_owned(), |hz| format!("paced@{hz:.0}")),
        r.frames,
        r.valid,
        pair(w.frame_cpu_us, 2),
        pair(w.poll_us, 2),
        w.upload_us
            .map_or_else(|| "-".to_owned(), |s| format!("{:.2}", s.p50)),
        w.late_frames,
        pair(w.start_late_us, 1),
        pair(w.spin_us, 1),
        w.spun,
        p50(w.instructions),
        p50(w.cycles),
        p50(w.mhz),
        shares(&w.clusters),
        shares(&w.side_clusters),
        w.class_seen,
        w.arms.class_during,
        w.arms.class_after,
        w.arms.errors.len(),
        if w.not_for_product {
            " NOT-FOR-PRODUCT (ramp time only)"
        } else {
            ""
        },
    )
}

/// One line per run, for the terminal.
pub fn line(r: &RunReport) -> String {
    let mut out = format!(
        "{:<22} {:<12} mode={} {:?} frames={} eff={:.1}Hz{} ",
        r.scene,
        r.target_hz
            .map_or_else(|| "back-to-back".to_owned(), |hz| format!("paced@{hz:.0}")),
        r.mode,
        r.format,
        r.frames,
        r.effective_hz,
        if r.valid { "" } else { " INVALID" },
    );
    match &r.gpu {
        Some(g) => {
            let _ = write!(
                out,
                "| gpu p50/p95/p99 {} ms | cb {} | degenerate {} stale {} ",
                ms(g.frame_ms.as_ref(), r.loaded),
                ms(g.cb_frame_ms.as_ref(), r.loaded),
                g.ts_degenerate,
                g.ts_stale
            );
        }
        None => {
            let _ = write!(out, "| {} ", r.gpu_unmeasured.unwrap_or("gpu unmeasured"));
        }
    }
    let cpu = |k: &str| {
        r.cpu_us
            .get(k)
            .map_or_else(|| "-".to_owned(), |s| format!("{:.1}/{:.1}", s.p50, s.p99))
    };
    let during = match r.gpu_util_during_pct.as_deref() {
        None => "-".to_owned(),
        Some(seen) => format!(
            "max {} ({} frames left out)",
            seen.iter()
                .max()
                .map_or_else(|| "-".to_owned(), u32::to_string),
            r.frames_util_overlap
        ),
    };
    let _ = write!(
        out,
        "| cpu frame p50/p99 {} us | allocs/frame own {:.1} wgpu {:.1} measure {:.1} | clock={} | load {:.2} | gpu util before {} during {} after {} % | locks {}",
        cpu("frame"),
        r.own.allocs_per_frame_mean,
        r.wgpu.allocs_per_frame_mean,
        r.measure.allocs_per_frame_mean,
        r.clock.label,
        r.load_after,
        r.gpu_util_before_pct
            .map_or_else(|| "-".to_owned(), |v| v.to_string()),
        during,
        r.gpu_util_after_pct
            .map_or_else(|| "-".to_owned(), |v| v.to_string()),
        r.locks
            .iter()
            .map(|(_, s)| *s)
            .collect::<Vec<_>>()
            .join(","),
    );
    out
}

/// Planted reports for the tests of the label and bar rules.
#[cfg(test)]
pub(crate) mod planted {
    use super::*;

    fn stat(v: f64) -> Stat {
        Stat {
            n: 1,
            p50: v,
            p95: v,
            p99: v,
            min: v,
            max: v,
            mean: v,
        }
    }

    /// A valid run of `scene` in the product's target, with GPU p50
    /// `gpu_ms`, an `encode+submit` p50 of 100 µs, and probes of `probes`
    /// µs before and after.
    pub fn run(scene: &str, pace: &'static str, gpu_ms: f64, probes: (f64, f64)) -> RunReport {
        RunReport {
            scene: scene.to_owned(),
            pace,
            target_hz: (pace == "paced").then_some(120.0),
            period_us: (pace == "paced").then_some(8_333.3),
            mode: "wait",
            placement: "after-completion",
            format: "Bgra8UnormSrgb".to_owned(),
            retained: [3024, 1964],
            drawable: [3024, 1964],
            frames: 600,
            warmup: 30,
            rendered: 600,
            effective_hz: 120.0,
            valid: true,
            missed_slots: 0,
            slot_waits: 0,
            gpu: Some(GpuRows {
                frame_ms: Some(stat(gpu_ms)),
                passes_ms: BTreeMap::new(),
                cb_frame_ms: Some(stat(gpu_ms)),
                cb_frame_end_ms: None,
                ts_degenerate: 0,
                ts_stale: 0,
                poll_errors: 0,
                frames_timed: 600,
                read_route: "mapped",
            }),
            gpu_unmeasured: None,
            cpu_us: BTreeMap::from([("encode+submit".to_owned(), stat(100.0))]),
            own: RegionRows::default(),
            wgpu: RegionRows::default(),
            measure: RegionRows::default(),
            clock: ClockRows {
                label: ClockLabel::Inconclusive.as_str(),
                probe_before_us: Some(probes.0),
                probe_after_us: Some(probes.1),
                probe_ref_us: None,
                ratio_to_back_to_back: None,
            },
            load_before: 1.0,
            load_after: 1.0,
            loaded: false,
            gpu_util_before_pct: None,
            gpu_util_after_pct: None,
            gpu_util_during_pct: None,
            frames_util_overlap: 0,
            thread_class: "user-interactive",
            locks: Vec::new(),
            wake: WakeRows::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Through the session: a planted probe before one back-to-back
    /// run disagrees with its probe after, and that run alone reads
    /// `unknown`; the session's other runs keep their labels.
    #[test]
    fn a_planted_disagreeing_probe_labels_its_run_unknown() {
        let fast = (8.0, 8.2);
        let mut runs = vec![
            planted::run("a", "paced", 1.0, (24.0, 25.0)),
            planted::run("a", "back-to-back", 0.5, fast),
            planted::run("b", "back-to-back", 0.5, (30.0, 8.1)),
        ];
        label_clocks(&mut runs);
        let labels: Vec<&str> = runs.iter().map(|r| r.clock.label).collect();
        assert_eq!(labels, ["low", "high", "unknown"]);
        // A session that saw one clock state: `inconclusive`, except the
        // run whose probe is missing.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, fast),
            planted::run("a", "paced", 0.6, fast),
        ];
        runs[1].clock.probe_before_us = None;
        label_clocks(&mut runs);
        assert_eq!(runs[0].clock.label, "inconclusive");
        assert_eq!(runs[1].clock.label, "unknown");
    }

    /// The disagreeing run's readings set neither the reference nor the
    /// contrast, and a paced run is not read against an unknown
    /// back-to-back run.
    #[test]
    fn a_planted_odd_probe_relabels_no_other_run() {
        let labels = |runs: &mut Vec<RunReport>| {
            label_clocks(runs);
            runs.iter().map(|r| r.clock.label).collect::<Vec<_>>()
        };
        // A fast odd reading would be the reference, and the others low.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, (8.0, 8.1)),
            planted::run("a", "paced", 0.6, (8.1, 8.0)),
            planted::run("b", "back-to-back", 0.5, (4.0, 8.0)),
        ];
        assert_eq!(
            labels(&mut runs),
            ["inconclusive", "inconclusive", "unknown"]
        );
        assert_eq!(runs[0].clock.probe_ref_us, Some(8.0));
        // A slow odd reading would give a flat session contrast.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, (8.0, 8.1)),
            planted::run("a", "paced", 0.6, (8.1, 8.0)),
            planted::run("b", "back-to-back", 0.5, (8.0, 20.0)),
        ];
        assert_eq!(
            labels(&mut runs),
            ["inconclusive", "inconclusive", "unknown"]
        );
        // With contrast, a paced run whose back-to-back run is unknown has
        // no run ratio: inconclusive, not low.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, (8.0, 30.0)),
            planted::run("a", "paced", 1.0, (24.0, 25.0)),
            planted::run("b", "back-to-back", 0.5, (8.0, 8.1)),
        ];
        assert_eq!(labels(&mut runs), ["unknown", "inconclusive", "high"]);
        assert_eq!(runs[1].clock.ratio_to_back_to_back, None);
        // Two readings that agree but straddle the reference: unknown, and
        // no contrast for a flat session either.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, (8.0, 8.1)),
            planted::run("a", "paced", 0.6, (8.1, 8.0)),
            planted::run("b", "back-to-back", 0.5, (11.0, 13.0)),
        ];
        assert_eq!(
            labels(&mut runs),
            ["inconclusive", "inconclusive", "unknown"]
        );
        // Nor does a straddling back-to-back run calibrate its paced run.
        let mut runs = vec![
            planted::run("a", "back-to-back", 0.5, (11.0, 13.0)),
            planted::run("a", "paced", 1.0, (24.0, 25.0)),
            planted::run("b", "back-to-back", 0.5, (8.0, 8.1)),
        ];
        assert_eq!(labels(&mut runs), ["unknown", "inconclusive", "high"]);
        assert_eq!(runs[1].clock.ratio_to_back_to_back, None);
    }

    #[test]
    fn cluster_shares_follow_the_layout() {
        let layout = CoreLayout::from_levels(&[("Performance", 8, 4), ("Efficiency", 4, 4)]);
        let mut cores = vec![0; 12];
        (cores[1], cores[5], cores[6], cores[9]) = (1, 2, 1, 4);
        let shares = cluster_shares(Some(&layout), &cores);
        let named: Vec<(&str, u64)> = shares
            .iter()
            .map(|s| (s.cluster.as_str(), s.count))
            .collect();
        assert_eq!(
            named,
            [
                ("Efficiency0:0-3", 1),
                ("Performance0:4-7", 3),
                ("Performance1:8-11", 4)
            ]
        );
        assert!((shares[2].share - 0.5).abs() < 1e-9);
        assert_eq!(cluster_shares(None, &[0, 3])[0].cluster, "core1");
    }
}
