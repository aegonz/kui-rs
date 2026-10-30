//! RS-05 `replica_cold_first_use`: the fresh-process transition tier.
//!
//! `kui-canary t1-cold` runs `kui-canary t1-cold-child --transition <name>`
//! once per sample, K times per transition. Each child measures one
//! transition in a fresh process (cold font database, cold glyph atlas,
//! cold pipelines) and prints one tagged JSON line; the parent aggregates
//! the samples into a [`ColdTierReport`], which gates on the max
//! (frame budget §5.2). Per-transition counters (pipeline compiles, font
//! scans, text-lock acquisitions, glyph and icon rasters) are added in
//! [`ColdProbe`], the one seam every transition measures through.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use kui::metrics::counters::{FontMatchScans, PipelineCompiles};
use kui_perf_harness::ReportContext;
use kui_perf_schema::DriverMode;

use crate::report::{ColdSample, ColdTierReport};
use crate::scene::{ColdTransition, SceneId};
use crate::weights::ReplicaWeights;

pub mod harness;
mod transitions;

/// The tag that starts the child's sample line on stdout.
pub const COLD_SAMPLE_PREFIX: &str = "kui-canary-cold-sample ";
/// The scale every cold transition runs at (the 120 Hz panel's).
pub const COLD_SCALE: f32 = 2.0;
/// The hidden subcommand a child runs.
pub const CHILD_SUBCOMMAND: &str = "t1-cold-child";
/// The transitions this build measures; `--transition all` means these.
pub const BUILT_TRANSITIONS: &[ColdTransition] = &ColdTransition::ALL;

/// Wall time since `started`, in nanoseconds.
pub(crate) fn ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

/// The measurement seam of one cold transition.
///
/// `start` runs just before the transition and `finish` just after it. A
/// counter the sample carries is snapshotted in `start` and its delta is
/// written into the sample in `finish`, so no transition body reads a
/// counter itself.
#[derive(Debug)]
pub struct ColdProbe {
    transition: ColdTransition,
    compiles: PipelineCompiles,
    scans: FontMatchScans,
}

impl ColdProbe {
    /// Open the measurement of `transition`.
    pub fn start(transition: ColdTransition) -> Self {
        Self {
            transition,
            compiles: PipelineCompiles::process(),
            scans: FontMatchScans::this_thread(),
        }
    }

    /// Close it with the UI and render time of the transition frame.
    ///
    /// Compiles are a process delta, because pipeline builds can run on
    /// builder threads. In a cold child nothing else runs, so the delta is
    /// the transition's own; in a unit test another test can add to it. Scans are this thread's delta:
    /// `ColdHarness` runs the UI and render halves on the calling thread and
    /// marks each with its `FramePath`.
    pub fn finish(self, ui_ns: u64, render_ns: u64) -> ColdSample {
        let compiles = PipelineCompiles::process().since(self.compiles);
        let scans = FontMatchScans::this_thread().since(self.scans);
        ColdSample {
            transition: self.transition,
            ui_ns,
            render_ns,
            total_ns: ui_ns.saturating_add(render_ns),
            frame_path_compiles: compiles.frame_path,
            worker_compiles: compiles.worker,
            ui_thread_scans: scans.ui_thread,
            render_thread_scans: scans.render_thread,
        }
    }
}

/// Measure `transition` in this process (the child's work).
pub fn run_cold_child(transition: ColdTransition, weights: &ReplicaWeights) -> Result<ColdSample> {
    match transition {
        ColdTransition::ColdPipelines => transitions::cold_pipelines(),
        ColdTransition::FirstChartsShow => transitions::first_charts_show(weights),
        ColdTransition::FirstBoldItalic => Ok(transitions::first_bold_italic()),
        ColdTransition::FirstIconModal => transitions::first_icon_modal(),
        ColdTransition::CjkSymbolSwitch => Ok(transitions::cjk_symbol_switch(weights)),
        ColdTransition::Dpi2To1 => transitions::dpi_2_to_1(weights),
        ColdTransition::AtlasGrowth => Ok(transitions::atlas_growth()),
    }
}

/// The child's stdout line for `sample`.
pub fn sample_line(sample: &ColdSample) -> Result<String> {
    Ok(format!(
        "{COLD_SAMPLE_PREFIX}{}",
        serde_json::to_string(sample)?
    ))
}

/// The sample in a child's stdout: its last tagged line.
pub fn parse_child_sample(stdout: &str) -> Result<ColdSample> {
    let json = stdout
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix(COLD_SAMPLE_PREFIX))
        .context("the cold child printed no sample")?;
    serde_json::from_str(json).context("parsing the cold child's sample")
}

/// Run `runs` fresh children of `exe` for `transition`, one after another,
/// and aggregate their samples.
pub fn run_cold_tier(
    exe: &Path,
    transition: ColdTransition,
    runs: u32,
    weights: &ReplicaWeights,
) -> Result<ColdTierReport> {
    ensure!(runs > 0, "--runs must be at least 1");
    let mut samples = Vec::with_capacity(runs as usize);
    for run in 0..runs {
        let output = Command::new(exe)
            .args([CHILD_SUBCOMMAND, "--transition", transition.name()])
            .stdin(Stdio::null())
            .stderr(Stdio::inherit())
            .output()
            .with_context(|| format!("spawning cold child {run} of {}", transition.name()))?;
        ensure!(
            output.status.success(),
            "cold child {run} of {} failed: {}",
            transition.name(),
            output.status
        );
        let sample = parse_child_sample(&String::from_utf8_lossy(&output.stdout))
            .with_context(|| format!("cold child {run} of {}", transition.name()))?;
        ensure!(
            sample.transition == transition,
            "cold child {run} measured {} instead of {}",
            sample.transition.name(),
            transition.name()
        );
        samples.push(sample);
    }
    let identity =
        ReportContext::detect(SceneId::Rs05.name(), DriverMode::Offscreen, COLD_SCALE).identity;
    ColdTierReport::from_samples(transition, identity, weights.clone(), &samples)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use kui::metrics::counters::FramePath;
    use kui::render::ShaderRegistry;
    use kui::style::TextStyle;
    use kui::text::TextSystem;

    use super::*;
    use crate::gpu::headless_gpu;

    fn sample(transition: ColdTransition, total_ns: u64) -> ColdSample {
        ColdProbe::start(transition).finish(total_ns / 2, total_ns - total_ns / 2)
    }

    #[test]
    fn the_probe_sums_the_critical_path() {
        let sample = ColdProbe::start(ColdTransition::Dpi2To1).finish(1_000, 2_500);
        assert_eq!(sample.transition, ColdTransition::Dpi2To1);
        assert_eq!(
            (sample.ui_ns, sample.render_ns, sample.total_ns),
            (1_000, 2_500, 3_500)
        );
        let saturated = ColdProbe::start(ColdTransition::Dpi2To1).finish(u64::MAX, 1);
        assert_eq!(saturated.total_ns, u64::MAX);
    }

    #[test]
    fn the_probe_counts_each_halfs_scans_on_this_thread() {
        let mut system = kui_test::fonts::text_system();
        let probe = ColdProbe::start(ColdTransition::FirstBoldItalic);
        {
            let _ui = FramePath::Ui.enter();
            let _ = system.create_buffer("ui half", &TextStyle::default(), None);
        }
        {
            let _render = FramePath::Render.enter();
            let _ = system.create_buffer("render half", &TextStyle::default().bold(), None);
        }
        let sample = probe.finish(1, 1);
        assert_eq!((sample.ui_thread_scans, sample.render_thread_scans), (1, 1));
        assert_eq!(sample.frame_path_compiles, 0);
    }

    #[test]
    fn the_parent_reads_the_last_tagged_line() {
        let first = sample(ColdTransition::ColdPipelines, 10);
        let last = sample(ColdTransition::ColdPipelines, 20);
        let stdout = format!(
            "noise\n{}\nmore noise\n{}\n",
            sample_line(&first).expect("line"),
            sample_line(&last).expect("line")
        );
        assert_eq!(parse_child_sample(&stdout).expect("a sample"), last);
    }

    #[test]
    fn output_without_a_tagged_line_is_refused() {
        let error = parse_child_sample("warming up\n").expect_err("no sample");
        assert!(error.to_string().contains("no sample"), "{error:#}");
    }

    #[test]
    fn every_transition_is_built() {
        assert_eq!(BUILT_TRANSITIONS, ColdTransition::ALL.as_slice());
    }

    #[test]
    fn cold_pipelines_times_the_pipeline_build_alone() {
        // The device and the text system are open before the measured call,
        // and its reading lies within the call, so neither is in the reading.
        let gpu = headless_gpu(false).expect("a headless device");
        let text_system = Arc::new(Mutex::new(TextSystem::new()));
        let called = Instant::now();
        let sample = transitions::build_pipelines(&gpu, text_system, &ShaderRegistry::new());
        let call_ns = ns(called);
        assert_eq!(sample.transition, ColdTransition::ColdPipelines);
        assert_eq!(sample.ui_ns, 0, "no UI work in a pipeline build");
        assert!(
            sample.render_ns > 0 && sample.render_ns <= call_ns,
            "{sample:?} outside a {call_ns} ns call"
        );
        assert_eq!(sample.total_ns, sample.render_ns);
        // 6 modules and 18 pipelines (computed). Other tests in this binary
        // may compile at the same time, so the process delta is a floor.
        assert!(sample.worker_compiles >= 24, "{sample:?}");
        assert_eq!(sample.frame_path_compiles, 0, "{sample:?}");
    }

    #[test]
    fn the_child_measures_cold_pipelines() {
        let sample = run_cold_child(ColdTransition::ColdPipelines, &ReplicaWeights::default())
            .expect("a headless device");
        assert_eq!(sample.transition, ColdTransition::ColdPipelines);
        assert!(sample.render_ns > 0);
    }

    #[test]
    fn the_child_measures_atlas_growth() {
        let sample = run_cold_child(ColdTransition::AtlasGrowth, &ReplicaWeights::default())
            .expect("the glyph walls render");
        assert_eq!(sample.transition, ColdTransition::AtlasGrowth);
        assert!(sample.render_ns > 0);
    }
}
