//! T1: the offscreen tier, through kui-perf-harness's `run_offscreen`.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use kui_perf_harness::{FrameSample, ReportContext, Scene, aggregate, run_offscreen};
use kui_perf_schema::{Distribution, DriverMode, Metric, NotCapturedReason};

use crate::report::{CANARY_REPORT_VERSION, CanaryRunReport, ClassSection};
use crate::scene::{CanaryScene, FrameClass, Tier};

/// Run `scene` offscreen for `frames` frames and report it.
///
/// T1 is not production-faithful until V2 (kui-test's hand-mirrored loop,
/// charter §7); it gates per-stage CPU cost, allocations and structure.
pub fn run_t1(scene: &Arc<dyn CanaryScene>, frames: u64) -> Result<CanaryRunReport> {
    let context = ReportContext::detect(scene.name(), DriverMode::Offscreen, scene.scale_factor());
    let driven: Arc<dyn Scene> = Arc::<dyn CanaryScene>::clone(scene);
    let samples = run_offscreen(driven, frames);
    let app = aggregate(&context, &samples);
    let report = CanaryRunReport {
        schema_version: CANARY_REPORT_VERSION,
        scene: scene.id(),
        tier: Tier::T1,
        script: None,
        weights: scene.config().weights.clone(),
        app: Metric::Measured(app),
        readings: scene.readings(),
        classes: t1_class_sections(scene.as_ref(), &samples),
        windowed: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
    };
    report.validate()?;
    Ok(report)
}

/// Per-class distributions of offscreen samples.
///
/// UI = rebuild + layout + primitive emission; render CPU = the wgpu encode
/// and submit (`render_gpu_submit_ns`); readback is excluded as a harness
/// artifact.
pub fn t1_class_sections(scene: &dyn CanaryScene, samples: &[FrameSample]) -> Vec<ClassSection> {
    let mut groups: BTreeMap<FrameClass, Vec<&FrameSample>> = BTreeMap::new();
    for sample in samples {
        groups
            .entry(scene.frame_class(sample.frame))
            .or_default()
            .push(sample);
    }
    groups
        .into_iter()
        .map(|(class, members)| {
            let pick = |field: fn(&FrameSample) -> u64| {
                let values: Vec<u64> = members.iter().copied().map(field).collect();
                distribution(&values)
            };
            ClassSection {
                class,
                frames: members.len() as u64,
                ui_ns: pick(|sample| {
                    sample
                        .rebuild_ns
                        .saturating_add(sample.layout_ns)
                        .saturating_add(sample.render_cpu_ns)
                }),
                render_cpu_ns: pick(|sample| sample.render_gpu_submit_ns),
                gpu_busy_ns: Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                primitives: pick(|sample| sample.render_primitives),
            }
        })
        .collect()
}

/// A presence-aware distribution.
pub fn distribution(values: &[u64]) -> Metric<Distribution> {
    Metric::from_option(
        Distribution::from_samples(values),
        NotCapturedReason::NoFramesRecorded,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_population_is_not_captured() {
        assert_eq!(
            distribution(&[]),
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
        assert_eq!(distribution(&[5]).measured().map(|d| d.p50), Some(5));
    }
}
