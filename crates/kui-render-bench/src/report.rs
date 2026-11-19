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
    }
}

/// Label every run's clock state.
///
/// Each run is read against the same scene's back-to-back run (same mode
/// and format) and the session's fastest probe; a session without contrast
/// labels every run `inconclusive` ([`clock::session_reference`]).
pub fn label_clocks(runs: &mut [RunReport]) {
    let (probe_ref, contrast) = clock::session_reference(
        runs.iter()
            .flat_map(|r| [r.clock.probe_before_us, r.clock.probe_after_us])
            .flatten(),
    );
    let p50 = |r: &RunReport| r.gpu.as_ref().and_then(|g| g.frame_ms).map(|s| s.p50);
    let same = |a: &RunReport, b: &RunReport| {
        a.scene == b.scene && a.mode == b.mode && a.format == b.format
    };
    let b2b: Vec<(usize, Option<f64>, Option<f64>)> = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| r.pace == "back-to-back")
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
        run.clock.label = if contrast {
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
