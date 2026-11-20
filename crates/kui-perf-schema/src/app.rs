//! `AppReport`: one whole-frame run. Its writers (kui-perf-harness,
//! kui-canary) went with the old core at HC-2 and its gate, `cargo perfcheck
//! app`, with F-106: only this crate's own tests use it now.

use serde::{Deserialize, Serialize};

use crate::alloc::AllocTotals;
use crate::conditions::RunConditions;
use crate::error::{
    SchemaError, check_schema_version, from_json_str, parse_json_value, require_schema_version,
};
use crate::frame_timings::{FrameTimingsSection, exact_population};
use crate::identity::{AllocatorMode, CaptureIdentity, FrameBoundary, Instrumentation};
use crate::metric::{Distribution, Metric, NotCapturedReason};
use crate::startup::{CompileCounts, StartupTimeline};

/// Document kind used in `AppReport` errors.
pub const APP_REPORT_DOCUMENT: &str = "app report";

/// The frame driver that produced a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriverMode {
    /// kui-test offscreen driver: exact frame boundaries, no presentation.
    Offscreen,
    /// A real window: store-last per-frame values, real presentation.
    Windowed,
}

impl DriverMode {
    /// The CLI and JSON name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Offscreen => "offscreen",
            Self::Windowed => "windowed",
        }
    }

    /// Parse a CLI name.
    pub fn parse_name(name: &str) -> Option<Self> {
        match name {
            "offscreen" => Some(Self::Offscreen),
            "windowed" => Some(Self::Windowed),
            _ => None,
        }
    }
}

/// Cache hit and miss totals across the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheTotals {
    /// Layout cache hits.
    pub layout_hits: u64,
    /// Layout cache misses.
    pub layout_misses: u64,
    /// Glyph atlas hits.
    pub atlas_hits: u64,
    /// Glyph atlas misses.
    pub atlas_misses: u64,
    /// Text shaping cache hits.
    pub text_hits: u64,
    /// Text shaping cache misses.
    pub text_misses: u64,
}

/// Text work totals across the run: shape requests and acquisitions of
/// the shared text lock (kui's `TextCounters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextCounters {
    /// Shape requests.
    pub shape_invocations: u64,
    /// Text-lock acquisitions.
    pub text_lock_acquisitions: u64,
}

/// Animation subsystem totals across the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnimationTotals {
    /// Animator ticks fired.
    pub ticks: u64,
    /// Tween samples taken.
    pub tween_samples: u64,
    /// Simulation evaluations.
    pub simulation_evals: u64,
    /// Most active controllers seen at any frame end.
    pub max_active_controllers: u64,
}

/// Publication and presentation accounting of a windowed run.
///
/// The two latency distributions come from fixed histograms: their
/// percentiles and `max` are bucket upper bounds, and `mean` is exact.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeliverySection {
    /// Frames published during the interval.
    pub published_frame_count: u64,
    /// Span of published frame ids.
    pub published_frame_id_span: u64,
    /// Frames displaced in the latest-wins mailbox.
    pub mailbox_overwrite_count: u64,
    /// Frames whose `Queue::present` returned.
    pub present_submission_count: u64,
    /// Frames that did not reach `Queue::present`: a surface failure, an
    /// empty-damage skip (nothing changed, so nothing was rendered), or a
    /// checked frame a newer publication replaced after the acquire.
    pub present_submission_failure_count: u64,
    /// Frames in flight when the interval started.
    pub starting_inflight_frame_count: u64,
    /// Frames in flight when it ended.
    pub ending_inflight_frame_count: u64,
    /// Submitted over terminal frames, in parts per million.
    pub delivery_ratio_ppm: u64,
    /// Present submissions carrying a latency sample.
    pub publish_to_present_submission_sample_count: u64,
    /// Sum of publish to present-return latencies.
    pub publish_to_present_submission_total_ns: u64,
    /// Publish to present-return latency.
    pub publish_to_present_submission_ns: Metric<Distribution>,
    /// Sum of render-thread dequeue to present-return times.
    pub render_thread_present_submission_total_ns: u64,
    /// Render-thread dequeue to present-return time.
    pub render_thread_present_submission_ns: Metric<Distribution>,
    /// Writers that serialized on the publication state (diagnostic).
    pub present_submission_writer_contentions: u64,
    /// Present submissions the sampler missed between polls.
    pub sampler_missed_submission_count: u64,
}

/// One whole-frame run.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppReport {
    /// `SCHEMA_VERSION`.
    pub schema_version: u32,
    /// The scene driven.
    pub scene: String,
    /// The frame driver.
    pub mode: DriverMode,
    /// Frames sampled; the population of every per-frame metric.
    pub frames: u64,
    /// Capture provenance.
    pub identity: CaptureIdentity,
    /// Allocator and frame boundary.
    pub instrumentation: Instrumentation,
    /// Host and display conditions.
    pub conditions: RunConditions,
    /// Whole-frame wall time.
    pub wall_ns: Metric<Distribution>,
    /// Rebuild time.
    pub rebuild_ns: Metric<Distribution>,
    /// Layout time.
    pub layout_ns: Metric<Distribution>,
    /// Render time (offscreen: the sum of the three render parts below).
    pub render_ns: Metric<Distribution>,
    /// `ViewContainer::render` primitive emission.
    pub render_cpu_ns: Metric<Distribution>,
    /// wgpu encode and submit work.
    pub render_gpu_submit_ns: Metric<Distribution>,
    /// Offscreen readback wait and copy (a harness artifact).
    pub render_readback_ns: Metric<Distribution>,
    /// Allocations per frame.
    pub allocs_per_frame: Metric<Distribution>,
    /// Allocated bytes per frame.
    pub alloc_bytes_per_frame: Metric<Distribution>,
    /// Exact allocation totals over the sampled frames (`iters == frames`).
    pub alloc_totals: Metric<AllocTotals>,
    /// Primitives rendered per frame.
    pub render_primitives: Metric<Distribution>,
    /// Vertices uploaded per frame.
    pub render_vertices: Metric<Distribution>,
    /// Cache totals.
    pub caches: CacheTotals,
    /// Text work totals.
    pub text: TextCounters,
    /// Animation totals.
    pub animation: AnimationTotals,
    /// Windowed publication and presentation accounting.
    pub delivery: Metric<DeliverySection>,
    /// The window's FrameTimings over the capture interval.
    pub frame_timings: Metric<FrameTimingsSection>,
    /// Shader compiles and font-match scans by thread class: the process's
    /// totals when the report was written. Reports written before this
    /// field existed read as zeros; `SCHEMA_VERSION` does not change.
    #[serde(default)]
    pub compiles: CompileCounts,
    /// The process startup timeline, windowed runs only. Reports written
    /// before this field existed read as `not_captured`.
    #[serde(default = "startup_not_captured")]
    pub startup: Metric<StartupTimeline>,
}

impl AppReport {
    /// Every metric whose population is `frames`, with its field name.
    pub const fn per_frame_metrics(&self) -> [(&'static str, &Metric<Distribution>); 11] {
        [
            ("wall_ns", &self.wall_ns),
            ("rebuild_ns", &self.rebuild_ns),
            ("layout_ns", &self.layout_ns),
            ("render_ns", &self.render_ns),
            ("render_cpu_ns", &self.render_cpu_ns),
            ("render_gpu_submit_ns", &self.render_gpu_submit_ns),
            ("render_readback_ns", &self.render_readback_ns),
            ("allocs_per_frame", &self.allocs_per_frame),
            ("alloc_bytes_per_frame", &self.alloc_bytes_per_frame),
            ("render_primitives", &self.render_primitives),
            ("render_vertices", &self.render_vertices),
        ]
    }

    /// Check every invariant a gate relies on.
    ///
    /// A `schema_version` other than `SCHEMA_VERSION` fails as in
    /// `parse_app_report`: 0 is `Malformed`, and any other value is a
    /// `Version` error that is never legacy.
    pub fn validate(&self) -> Result<(), SchemaError> {
        require_schema_version(self.schema_version, APP_REPORT_DOCUMENT)?;
        if self.scene.trim().is_empty() {
            return Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "scene",
                "empty scene name",
            ));
        }
        if self.frames == 0 {
            return Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "frames",
                "a report needs at least one frame",
            ));
        }
        for (field, metric) in self.per_frame_metrics() {
            metric.validate_distribution(APP_REPORT_DOCUMENT, field, Some(self.frames))?;
        }
        if let Metric::Measured(totals) = &self.alloc_totals {
            totals.validate(APP_REPORT_DOCUMENT, "alloc_totals")?;
            if totals.iters != self.frames {
                return Err(SchemaError::invalid(
                    APP_REPORT_DOCUMENT,
                    "alloc_totals",
                    format!("{} iterations for {} frames", totals.iters, self.frames),
                ));
            }
        }
        self.validate_instrumentation()?;
        self.validate_delivery()?;
        if let Metric::Measured(timeline) = &self.startup {
            if self.mode == DriverMode::Offscreen {
                return Err(SchemaError::invalid(
                    APP_REPORT_DOCUMENT,
                    "startup",
                    "an offscreen run has no process startup to report",
                ));
            }
            timeline.validate(APP_REPORT_DOCUMENT)?;
        }
        if let Metric::Measured(section) = &self.frame_timings {
            if self.mode == DriverMode::Offscreen {
                return Err(SchemaError::invalid(
                    APP_REPORT_DOCUMENT,
                    "frame_timings",
                    "an offscreen run has no window task, so no FrameTimings ring",
                ));
            }
            section.validate(APP_REPORT_DOCUMENT)?;
        }
        Ok(())
    }

    fn validate_instrumentation(&self) -> Result<(), SchemaError> {
        let expected = match self.mode {
            DriverMode::Offscreen => FrameBoundary::Exact,
            DriverMode::Windowed => FrameBoundary::StoreLast,
        };
        if self.instrumentation.frame_boundary != expected {
            return Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "instrumentation.frame_boundary",
                format!(
                    "a {} run needs frame_boundary {expected:?}",
                    self.mode.as_str()
                ),
            ));
        }
        let allocations_measured = self.allocs_per_frame.is_measured()
            || self.alloc_bytes_per_frame.is_measured()
            || self.alloc_totals.is_measured();
        if self.instrumentation.allocator == AllocatorMode::NotCounting && allocations_measured {
            return Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "instrumentation.allocator",
                "allocation metrics require the counting allocator; record them as not_captured",
            ));
        }
        if self.instrumentation.frame_boundary == FrameBoundary::StoreLast
            && self.alloc_totals.is_measured()
        {
            return Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "alloc_totals",
                "store-last samples are not frame-exact; record alloc_totals as not_captured",
            ));
        }
        Ok(())
    }

    fn validate_delivery(&self) -> Result<(), SchemaError> {
        match (self.mode, &self.delivery) {
            (DriverMode::Offscreen, Metric::NotCaptured(_)) => Ok(()),
            (DriverMode::Offscreen, Metric::Measured(_)) => Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "delivery",
                "an offscreen run has no present submissions",
            )),
            (DriverMode::Windowed, Metric::NotCaptured(_)) => Err(SchemaError::invalid(
                APP_REPORT_DOCUMENT,
                "delivery",
                "a windowed run must report delivery",
            )),
            (DriverMode::Windowed, Metric::Measured(delivery)) => {
                validate_delivery_counts(delivery)
            }
        }
    }
}

/// The `startup` of a report that has none.
const fn startup_not_captured() -> Metric<StartupTimeline> {
    Metric::NotCaptured(NotCapturedReason::StageNotStamped)
}

/// The internal consistency of a windowed delivery section.
///
/// Both latency histograms record one sample per latency-carrying present
/// submission, so each distribution's population is exactly
/// `publish_to_present_submission_sample_count`; no submission carries more
/// than one sample, and the delivery ratio cannot exceed one.
fn validate_delivery_counts(delivery: &DeliverySection) -> Result<(), SchemaError> {
    if delivery.delivery_ratio_ppm > 1_000_000 {
        return Err(SchemaError::invalid(
            APP_REPORT_DOCUMENT,
            "delivery.delivery_ratio_ppm",
            format!("{} ppm exceeds 1,000,000", delivery.delivery_ratio_ppm),
        ));
    }
    let samples = delivery.publish_to_present_submission_sample_count;
    if samples > delivery.present_submission_count {
        return Err(SchemaError::invalid(
            APP_REPORT_DOCUMENT,
            "delivery.publish_to_present_submission_sample_count",
            format!(
                "{samples} latency samples for {} present submissions",
                delivery.present_submission_count
            ),
        ));
    }
    exact_population(
        &delivery.publish_to_present_submission_ns,
        APP_REPORT_DOCUMENT,
        "delivery.publish_to_present_submission_ns",
        samples,
    )?;
    exact_population(
        &delivery.render_thread_present_submission_ns,
        APP_REPORT_DOCUMENT,
        "delivery.render_thread_present_submission_ns",
        samples,
    )
}

/// Parse and validate an `AppReport`.
///
/// A pre-schema report (no `schema_version` field) fails with
/// `SchemaError::Version { found: 0, .. }` (`is_legacy()`); a declared
/// `schema_version: 0`, or a missing, unknown or repeated field, fails as
/// `Malformed`.
pub fn parse_app_report(json: &str) -> Result<AppReport, SchemaError> {
    let value = parse_json_value(json, APP_REPORT_DOCUMENT)?;
    check_schema_version(&value, APP_REPORT_DOCUMENT)?;
    let report: AppReport = from_json_str(json, APP_REPORT_DOCUMENT)?;
    report.validate()?;
    Ok(report)
}
