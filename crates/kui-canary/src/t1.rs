//! T1: the offscreen tier, through kui-perf-harness's `run_offscreen`.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use kui_perf_harness::{FrameSample, ReportContext, Scene, aggregate, run_offscreen};
use kui_perf_schema::{AllocatorMode, Distribution, DriverMode, Metric, NotCapturedReason};

use crate::report::{CANARY_REPORT_VERSION, CanaryRunReport, ClassSection};
use crate::scene::{CanaryScene, FramePopulation, Tier};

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
        classes: t1_class_sections(scene.as_ref(), &samples, context.allocator),
        windowed: Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
    };
    report.validate()?;
    Ok(report)
}

/// Per-class distributions of offscreen samples.
///
/// UI = rebuild + layout + primitive emission; render CPU = the wgpu encode
/// and submit (`render_gpu_submit_ns`); readback is excluded as a harness
/// artifact. Allocations are measured only under the counting allocator:
/// any other leaves the counters at zero, as the app report records.
pub fn t1_class_sections(
    scene: &dyn CanaryScene,
    samples: &[FrameSample],
    allocator: AllocatorMode,
) -> Vec<ClassSection> {
    let mut groups: BTreeMap<FramePopulation, Vec<&FrameSample>> = BTreeMap::new();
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
            let allocation = |field: fn(&FrameSample) -> u64| {
                if allocator == AllocatorMode::Counting {
                    pick(field)
                } else {
                    Metric::NotCaptured(NotCapturedReason::AllocatorNotCounting)
                }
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
                allocs: allocation(|sample| sample.allocs),
                alloc_bytes: allocation(|sample| sample.alloc_bytes),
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
    use std::time::Duration;

    use kui::FrameMetrics;

    use super::*;
    use crate::scene::SceneConfig;
    use crate::scenes::rs03_idle_spinner::IdleSpinnerScene;
    use crate::weights::ReplicaWeights;

    #[test]
    fn class_allocations_come_only_from_the_counting_allocator() {
        let scene = IdleSpinnerScene::new(SceneConfig::t1(ReplicaWeights::default()));
        let samples: Vec<FrameSample> = [(3, 96), (5, 160)]
            .into_iter()
            .zip(0_u64..)
            .map(|((allocs, bytes), frame)| {
                let metrics = FrameMetrics {
                    frame_alloc_count: allocs,
                    frame_alloc_bytes: bytes,
                    ..FrameMetrics::default()
                };
                FrameSample::from_metrics(frame, Duration::from_millis(1), &metrics)
            })
            .collect();
        let counted = t1_class_sections(&scene, &samples, AllocatorMode::Counting);
        assert_eq!(counted.len(), 1, "every RS-03 T1 frame is idle");
        assert_eq!(
            counted[0].allocs.measured().map(|d| (d.samples, d.max)),
            Some((2, 5))
        );
        assert_eq!(counted[0].alloc_bytes.measured().map(|d| d.max), Some(160));
        // Another allocator leaves the counters at zero, which must not read
        // as a frame that allocated nothing.
        let uncounted = t1_class_sections(&scene, &samples, AllocatorMode::NotCounting);
        let unread = Metric::NotCaptured(NotCapturedReason::AllocatorNotCounting);
        assert_eq!(uncounted[0].allocs, unread);
        assert_eq!(uncounted[0].alloc_bytes, unread);
    }

    #[test]
    fn an_empty_population_is_not_captured() {
        assert_eq!(
            distribution(&[]),
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
        assert_eq!(distribution(&[5]).measured().map(|d| d.p50), Some(5));
    }
}
