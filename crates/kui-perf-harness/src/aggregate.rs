//! Per-frame sample collection and reduction into a `kui_perf_schema::AppReport`.
//!
//! Both frame drivers (`offscreen` and `windowed`) emit a stream of
//! [`FrameSample`]s. [`aggregate`] reduces the stream into an [`AppReport`],
//! the versioned document `cargo perfcheck app` gates. Every metric is
//! presence-aware: a quantity the driver does not measure is `not_captured`
//! with a reason, never zero, and an empty population is never written as
//! zeros.

use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result};
use kui::metrics::counters::{FontMatchScans, PipelineCompiles};
use kui::metrics::{FrameLatencyHistogram, FrameMetrics, PresentSubmissionInterval};
use kui_perf_schema::{
    AllocTotals, AllocatorMode, AnimationTotals, AppReport, CacheTotals, CaptureIdentity,
    CompileCounts, DeliverySection, Distribution, DriverMode, FrameBoundary, FrameTimingsSection,
    Instrumentation, Metric, NotCapturedReason, RunConditions, SCHEMA_VERSION, StartupStamp,
    StartupTimeline, TextCounters, calibration_id_from_env, write_json_atomic,
};

/// One frame's worth of sampled metrics.
///
/// The driver records the per-phase wall times itself (via
/// `Instant::now` deltas around the rebuild/layout/render boundary)
/// and collects the global `FrameMetrics` snapshot afterwards.
/// Allocation counters and per-phase stamps are filled in from
/// `FrameMetrics` directly.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FrameSample {
    /// Sequence number of this sample within the run. Useful when
    /// debugging per-frame regressions; not surfaced in the
    /// aggregated report (where percentiles erase per-frame
    /// identity).
    #[allow(dead_code)]
    pub frame: u64,
    /// Wall-clock duration the driver measured from before rebuild to
    /// after render submission. Includes scene tick + reset_metrics
    /// overhead (small) so the harness's total frame budget reflects
    /// real consumer experience.
    pub wall_ns: u64,
    /// `FrameMetrics::rebuild_time` snapshot (stored, not accumulated).
    pub rebuild_ns: u64,
    /// `FrameMetrics::layout_time` snapshot.
    pub layout_ns: u64,
    /// `FrameMetrics::render_time` snapshot.
    ///
    /// In offscreen mode, this is the sum of `render_cpu_ns +
    /// render_gpu_submit_ns + render_readback_ns` (kept for
    /// backwards-compat with existing baselines). The three-way split
    /// fields are populated by [`Self::with_render_split`].
    pub render_ns: u64,
    /// CPU-side primitive emission (`ViewContainer::render`) only.
    /// Zero unless populated via [`Self::with_render_split`].
    #[serde(default)]
    pub render_cpu_ns: u64,
    /// CPU-side wgpu work to queue the frame (texture/encoder setup,
    /// render-pass recording, copy-to-staging, `queue.submit`).
    /// Production-relevant. Zero unless populated via
    /// [`Self::with_render_split`].
    #[serde(default)]
    pub render_gpu_submit_ns: u64,
    /// CPU wait for GPU completion + staging-buffer memcpy. Specific
    /// to the offscreen harness — real apps present via swap chain
    /// and never block on readback. Surfaced separately so perf gates
    /// can ignore this (measurement artifact, not framework cost).
    /// Zero unless populated via [`Self::with_render_split`].
    #[serde(default)]
    pub render_readback_ns: u64,
    /// Per-frame allocation count (from `record_frame_allocs`).
    pub allocs: u64,
    /// Per-frame allocation bytes.
    pub alloc_bytes: u64,
    /// Per-frame deallocation count. Zero unless populated via
    /// [`Self::with_dealloc_counts`] (the offscreen driver does).
    pub deallocs: u64,
    /// Per-frame deallocated bytes.
    pub dealloc_bytes: u64,
    /// Primitive count tessellated this frame.
    pub render_primitives: u64,
    /// Vertex count uploaded this frame.
    pub render_vertices: u64,
    /// Layout cache hits / misses.
    pub layout_cache_hits: u64,
    pub layout_cache_misses: u64,
    /// Atlas hits / misses.
    pub atlas_hits: u64,
    pub atlas_misses: u64,
    /// Text shaping cache hits / misses.
    pub text_cache_hits: u64,
    pub text_cache_misses: u64,
    /// Shape requests this frame (`FrameMetrics::text`).
    pub shape_invocations: u64,
    /// Text-lock acquisitions this frame.
    pub text_lock_acquisitions: u64,
    /// Primitives the unified renderer handed to its tessellator this
    /// frame, whether or not they emitted geometry
    /// (`FrameMetrics::render_tessellated_primitives`).
    pub tessellated_primitives: u64,
    /// Top-level primitives occlusion dropped this frame
    /// (`FrameMetrics::render_occlusion_culled`).
    pub occlusion_culled: u64,
    /// Effect source fills this frame (`FrameMetrics::render_effect_copies`).
    pub effect_copies: u64,
    /// Separable blur passes this frame
    /// (`FrameMetrics::render_effect_blur_passes`).
    pub effect_blur_passes: u64,
    /// Effect composite draws this frame
    /// (`FrameMetrics::render_effect_composites`).
    pub effect_composites: u64,
    /// Animation subsystem counters (A15).
    pub active_controllers: u64,
    pub animator_ticks_fired: u64,
    pub tween_samples: u64,
    pub simulation_evals: u64,
}

impl FrameSample {
    /// Build a sample from the global `FrameMetrics` collector snapshot
    /// taken immediately after the frame's render returned.
    ///
    /// The `render_cpu_ns` / `render_gpu_submit_ns` /
    /// `render_readback_ns` split fields default to 0; populate them
    /// via [`Self::with_render_split`] when the driver has separate
    /// measurements (the offscreen harness does; windowed mode
    /// doesn't).
    pub fn from_metrics(frame: u64, wall: Duration, m: &FrameMetrics) -> Self {
        Self {
            frame,
            wall_ns: u64::try_from(wall.as_nanos()).unwrap_or(u64::MAX),
            rebuild_ns: u64::try_from(m.rebuild_time.as_nanos()).unwrap_or(u64::MAX),
            layout_ns: u64::try_from(m.layout_time.as_nanos()).unwrap_or(u64::MAX),
            render_ns: u64::try_from(m.render_time.as_nanos()).unwrap_or(u64::MAX),
            render_cpu_ns: 0,
            render_gpu_submit_ns: 0,
            render_readback_ns: 0,
            allocs: m.frame_alloc_count,
            alloc_bytes: m.frame_alloc_bytes,
            deallocs: 0,
            dealloc_bytes: 0,
            render_primitives: m.render_primitive_count,
            render_vertices: m.render_vertex_count,
            layout_cache_hits: m.layout_cache_hits,
            layout_cache_misses: m.layout_cache_misses,
            atlas_hits: m.atlas_hits,
            atlas_misses: m.atlas_misses,
            text_cache_hits: m.text_cache_hits,
            text_cache_misses: m.text_cache_misses,
            shape_invocations: m.text.shape_invocations,
            text_lock_acquisitions: m.text.text_lock_acquisitions,
            tessellated_primitives: m.render_tessellated_primitives,
            occlusion_culled: m.render_occlusion_culled,
            effect_copies: m.render_effect_copies,
            effect_blur_passes: m.render_effect_blur_passes,
            effect_composites: m.render_effect_composites,
            active_controllers: m.active_controllers,
            animator_ticks_fired: m.animator_ticks_fired,
            tween_samples: m.tween_samples,
            simulation_evals: m.simulation_evals,
        }
    }

    /// Build one windowed sample from an interval between cumulative global
    /// metrics snapshots.
    ///
    /// Production KUI does not reset accumulating render/cache/animation
    /// counters each frame. Subtracting the previous cursor removes arbitrary
    /// startup work. Lossless submission polling requires precisely one present
    /// submission between reads: a multi-submission interval cannot safely
    /// combine cumulative counters with store-last phase, allocation, and
    /// controller fields. Even for a one-submission interval, those store-last
    /// fields are observational and may belong to a newer published/in-flight
    /// UI frame; they are not frame-ID-correlated and must not back hard
    /// delivery or present-submission-latency gates. Returns `None` unless
    /// `submitted_frames == 1`, or when any cumulative counter moved backwards.
    pub fn from_cumulative_metrics_interval(
        frame: u64,
        wall: Duration,
        current: &FrameMetrics,
        previous: &FrameMetrics,
        submitted_frames: u64,
    ) -> Option<Self> {
        if submitted_frames != 1 {
            return None;
        }
        let per_present = |current: u64, previous: u64| current.checked_sub(previous);
        let mut sample = Self::from_metrics(frame, wall, current);
        sample.render_primitives = per_present(
            current.render_primitive_count,
            previous.render_primitive_count,
        )?;
        sample.render_vertices =
            per_present(current.render_vertex_count, previous.render_vertex_count)?;
        sample.layout_cache_hits =
            per_present(current.layout_cache_hits, previous.layout_cache_hits)?;
        sample.layout_cache_misses =
            per_present(current.layout_cache_misses, previous.layout_cache_misses)?;
        sample.atlas_hits = per_present(current.atlas_hits, previous.atlas_hits)?;
        sample.atlas_misses = per_present(current.atlas_misses, previous.atlas_misses)?;
        sample.text_cache_hits = per_present(current.text_cache_hits, previous.text_cache_hits)?;
        sample.text_cache_misses =
            per_present(current.text_cache_misses, previous.text_cache_misses)?;
        sample.shape_invocations = per_present(
            current.text.shape_invocations,
            previous.text.shape_invocations,
        )?;
        sample.text_lock_acquisitions = per_present(
            current.text.text_lock_acquisitions,
            previous.text.text_lock_acquisitions,
        )?;
        sample.tessellated_primitives = per_present(
            current.render_tessellated_primitives,
            previous.render_tessellated_primitives,
        )?;
        sample.occlusion_culled = per_present(
            current.render_occlusion_culled,
            previous.render_occlusion_culled,
        )?;
        sample.effect_copies =
            per_present(current.render_effect_copies, previous.render_effect_copies)?;
        sample.effect_blur_passes = per_present(
            current.render_effect_blur_passes,
            previous.render_effect_blur_passes,
        )?;
        sample.effect_composites = per_present(
            current.render_effect_composites,
            previous.render_effect_composites,
        )?;
        sample.animator_ticks_fired =
            per_present(current.animator_ticks_fired, previous.animator_ticks_fired)?;
        sample.tween_samples = per_present(current.tween_samples, previous.tween_samples)?;
        sample.simulation_evals = per_present(current.simulation_evals, previous.simulation_evals)?;
        Some(sample)
    }

    /// Annotate the sample with the offscreen-harness render-time split.
    ///
    /// `cpu` covers `ViewContainer::render` (primitive emission).
    /// `gpu_submit` covers wgpu queue work (texture/encoder setup,
    /// render-pass recording, queue.submit) — production-relevant.
    /// `readback` covers the GPU wait + staging memcpy that only
    /// exists in the offscreen harness; real apps present via swap
    /// chain instead. Surfaced separately so perf gating can ignore
    /// readback jitter and focus on the production-relevant cost.
    #[must_use]
    pub fn with_render_split(
        mut self,
        cpu: Duration,
        gpu_submit: Duration,
        readback: Duration,
    ) -> Self {
        self.render_cpu_ns = u64::try_from(cpu.as_nanos()).unwrap_or(u64::MAX);
        self.render_gpu_submit_ns = u64::try_from(gpu_submit.as_nanos()).unwrap_or(u64::MAX);
        self.render_readback_ns = u64::try_from(readback.as_nanos()).unwrap_or(u64::MAX);
        self
    }

    /// Annotate the sample with the frame's deallocation counts.
    #[must_use]
    pub const fn with_dealloc_counts(mut self, deallocs: u64, dealloc_bytes: u64) -> Self {
        self.deallocs = deallocs;
        self.dealloc_bytes = dealloc_bytes;
        self
    }
}

fn duration_ns(duration: Duration) -> u64 {
    u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
}

/// Run-level facts a report records besides its samples.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReportContext {
    /// The scene driven.
    pub scene: String,
    /// The frame driver.
    pub mode: DriverMode,
    /// Capture provenance.
    pub identity: CaptureIdentity,
    /// The process's global allocator.
    pub allocator: AllocatorMode,
    /// Host and display conditions.
    pub conditions: RunConditions,
}

impl ReportContext {
    /// Probe identity, allocator and host conditions for a run of `scene`.
    ///
    /// `scale_factor` is the scene's offscreen scale; a windowed run uses the
    /// monitor's, which the harness does not observe.
    pub fn detect(scene: &str, mode: DriverMode, scale_factor: f32) -> Self {
        let (scale, display) = match mode {
            DriverMode::Offscreen => (
                Metric::Measured(scale_milli(scale_factor)),
                NotCapturedReason::OffscreenDriver,
            ),
            DriverMode::Windowed => (
                Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
                NotCapturedReason::DriverLacksMeasurement,
            ),
        };
        Self {
            scene: scene.to_owned(),
            mode,
            identity: CaptureIdentity::detect(
                build_profile(),
                calibration_id_from_env(),
                Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
            ),
            allocator: detect_allocator_mode(),
            conditions: RunConditions::detect(
                scale,
                Metric::NotCaptured(display),
                Metric::NotCaptured(display),
            ),
        }
    }
}

fn scale_milli(scale_factor: f32) -> u32 {
    (f64::from(scale_factor) * 1000.0).round() as u32
}

const fn build_profile() -> &'static str {
    if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    }
}

/// Whether this process counts allocations through `kui::alloc_counter`.
///
/// Probes with one boxed allocation: the counters only move when the binary
/// installed `SystemCountingAllocator` (the `dhat-heap` build does not).
pub fn detect_allocator_mode() -> AllocatorMode {
    let before = kui::alloc_counter::thread_snapshot();
    let probe = std::hint::black_box(Box::new(0_u64));
    drop(probe);
    if kui::alloc_counter::thread_snapshot()
        .delta_since(before)
        .allocs
        > 0
    {
        AllocatorMode::Counting
    } else {
        AllocatorMode::NotCounting
    }
}

/// Reduce an offscreen frame stream into a report.
pub fn aggregate(context: &ReportContext, samples: &[FrameSample]) -> AppReport {
    aggregate_with_present_submission_metrics(
        context,
        samples,
        None,
        Metric::NotCaptured(NotCapturedReason::NoWindowTask),
    )
}

/// Reduce frame samples, the post-warmup present-submission interval
/// (windowed) and the window's FrameTimings section into a report.
///
/// A windowed context without `present_submission` has no delivery counts,
/// so its `delivery` is `not_captured`, never zeros; the schema then
/// rejects the report, because a windowed run must report delivery.
pub fn aggregate_with_present_submission_metrics(
    context: &ReportContext,
    samples: &[FrameSample],
    present_submission: Option<&PresentSubmissionInterval>,
    frame_timings: Metric<FrameTimingsSection>,
) -> AppReport {
    let offscreen = context.mode == DriverMode::Offscreen;
    let counting = context.allocator == AllocatorMode::Counting;
    let split = |pick: fn(&FrameSample) -> u64| {
        if offscreen {
            per_frame(samples, pick)
        } else {
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        }
    };
    let allocation = |pick: fn(&FrameSample) -> u64| {
        if counting {
            per_frame(samples, pick)
        } else {
            Metric::NotCaptured(NotCapturedReason::AllocatorNotCounting)
        }
    };
    AppReport {
        schema_version: SCHEMA_VERSION,
        scene: context.scene.clone(),
        mode: context.mode,
        frames: samples.len() as u64,
        identity: context.identity.clone(),
        instrumentation: Instrumentation {
            allocator: context.allocator,
            frame_boundary: if offscreen {
                FrameBoundary::Exact
            } else {
                FrameBoundary::StoreLast
            },
        },
        conditions: context.conditions.clone(),
        wall_ns: per_frame(samples, |s| s.wall_ns),
        rebuild_ns: per_frame(samples, |s| s.rebuild_ns),
        layout_ns: per_frame(samples, |s| s.layout_ns),
        render_ns: per_frame(samples, |s| s.render_ns),
        render_cpu_ns: split(|s| s.render_cpu_ns),
        render_gpu_submit_ns: split(|s| s.render_gpu_submit_ns),
        render_readback_ns: split(|s| s.render_readback_ns),
        allocs_per_frame: allocation(|s| s.allocs),
        alloc_bytes_per_frame: allocation(|s| s.alloc_bytes),
        alloc_totals: alloc_totals(samples, offscreen, counting),
        render_primitives: per_frame(samples, |s| s.render_primitives),
        render_vertices: per_frame(samples, |s| s.render_vertices),
        caches: CacheTotals {
            layout_hits: total(samples, |s| s.layout_cache_hits),
            layout_misses: total(samples, |s| s.layout_cache_misses),
            atlas_hits: total(samples, |s| s.atlas_hits),
            atlas_misses: total(samples, |s| s.atlas_misses),
            text_hits: total(samples, |s| s.text_cache_hits),
            text_misses: total(samples, |s| s.text_cache_misses),
        },
        text: TextCounters {
            shape_invocations: total(samples, |s| s.shape_invocations),
            text_lock_acquisitions: total(samples, |s| s.text_lock_acquisitions),
        },
        animation: AnimationTotals {
            ticks: total(samples, |s| s.animator_ticks_fired),
            tween_samples: total(samples, |s| s.tween_samples),
            simulation_evals: total(samples, |s| s.simulation_evals),
            max_active_controllers: samples
                .iter()
                .map(|s| s.active_controllers)
                .max()
                .unwrap_or(0),
        },
        delivery: match (offscreen, present_submission) {
            (true, _) => Metric::NotCaptured(NotCapturedReason::OffscreenDriver),
            (false, Some(present)) => Metric::Measured(delivery_section(present)),
            (false, None) => Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        },
        frame_timings,
        compiles: compile_counts_now(),
        startup: if offscreen {
            Metric::NotCaptured(NotCapturedReason::OffscreenDriver)
        } else {
            startup_timeline_now()
        },
    }
}

/// kui's process totals of shader compiles and font-match scans now.
fn compile_counts_now() -> CompileCounts {
    compile_counts(PipelineCompiles::process(), FontMatchScans::process())
}

/// kui's compile and scan counts as the report's per-class fields.
const fn compile_counts(compiles: PipelineCompiles, scans: FontMatchScans) -> CompileCounts {
    CompileCounts {
        pipeline_compiles_frame_path: compiles.frame_path,
        pipeline_compiles_worker: compiles.worker,
        font_match_scans_ui_thread: scans.ui_thread,
        font_match_scans_render_thread: scans.render_thread,
        font_match_scans_worker: scans.worker,
    }
}

/// The process's startup timeline, or `StageNotStamped` before any stamp.
fn startup_timeline_now() -> Metric<StartupTimeline> {
    let stamps: Vec<StartupStamp> = kui::metrics::startup::StartupTimeline::global()
        .stamped()
        .map(|(stage, elapsed)| StartupStamp {
            stage: stage.name().to_owned(),
            since_start_ns: u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX),
        })
        .collect();
    if stamps.is_empty() {
        Metric::NotCaptured(NotCapturedReason::StageNotStamped)
    } else {
        Metric::Measured(StartupTimeline { stamps })
    }
}

fn per_frame(samples: &[FrameSample], pick: impl Fn(&FrameSample) -> u64) -> Metric<Distribution> {
    let values: Vec<u64> = samples.iter().map(pick).collect();
    Metric::from_option(
        Distribution::from_samples(&values),
        NotCapturedReason::NoFramesRecorded,
    )
}

fn total(samples: &[FrameSample], pick: impl Fn(&FrameSample) -> u64) -> u64 {
    samples.iter().map(pick).fold(0, u64::saturating_add)
}

fn alloc_totals(samples: &[FrameSample], offscreen: bool, counting: bool) -> Metric<AllocTotals> {
    if !counting {
        return Metric::NotCaptured(NotCapturedReason::AllocatorNotCounting);
    }
    if !offscreen {
        return Metric::NotCaptured(NotCapturedReason::StoreLastFrameBoundary);
    }
    if samples.is_empty() {
        return Metric::NotCaptured(NotCapturedReason::NoFramesRecorded);
    }
    Metric::Measured(AllocTotals {
        iters: samples.len() as u64,
        allocs: total(samples, |s| s.allocs),
        deallocs: total(samples, |s| s.deallocs),
        alloc_bytes: total(samples, |s| s.alloc_bytes),
        dealloc_bytes: total(samples, |s| s.dealloc_bytes),
    })
}

fn delivery_section(present: &PresentSubmissionInterval) -> DeliverySection {
    let publish_total_ns = duration_ns(present.publish_to_present_submission_total_time);
    let render_total_ns = duration_ns(present.render_thread_present_submission_total_time);
    let terminal = u128::from(present.mailbox_overwrite_count)
        + u128::from(present.present_submission_count)
        + u128::from(present.present_submission_failure_count);
    let delivery_ratio_ppm = u64::try_from(
        (u128::from(present.present_submission_count) * 1_000_000)
            .checked_div(terminal)
            .unwrap_or(0),
    )
    .unwrap_or(u64::MAX);
    DeliverySection {
        published_frame_count: present.published_frame_count,
        published_frame_id_span: present.published_frame_id_span,
        mailbox_overwrite_count: present.mailbox_overwrite_count,
        present_submission_count: present.present_submission_count,
        present_submission_failure_count: present.present_submission_failure_count,
        starting_inflight_frame_count: present.starting_inflight_frame_count,
        ending_inflight_frame_count: present.ending_inflight_frame_count,
        delivery_ratio_ppm,
        publish_to_present_submission_sample_count: present
            .publish_to_present_submission_sample_count,
        publish_to_present_submission_total_ns: publish_total_ns,
        publish_to_present_submission_ns: histogram_distribution(
            &present.publish_to_present_submission_histogram,
            publish_total_ns,
        ),
        render_thread_present_submission_total_ns: render_total_ns,
        render_thread_present_submission_ns: histogram_distribution(
            &present.render_thread_present_submission_histogram,
            render_total_ns,
        ),
        present_submission_writer_contentions: present.writer_contentions,
        sampler_missed_submission_count: 0,
    }
}

/// Conservative percentiles from a fixed histogram: percentiles and max are
/// bucket upper bounds, the mean is exact. An empty histogram is not
/// captured, never zeros.
fn histogram_distribution(
    histogram: &FrameLatencyHistogram,
    total_ns: u64,
) -> Metric<Distribution> {
    let samples = histogram.sample_count();
    if samples == 0 {
        return Metric::NotCaptured(NotCapturedReason::NoPresentedFrames);
    }
    Metric::Measured(Distribution {
        samples,
        p50: histogram.percentile_upper_bound_ns(50, 100),
        p95: histogram.percentile_upper_bound_ns(95, 100),
        p99: histogram.percentile_upper_bound_ns(99, 100),
        max: histogram.max_upper_bound_ns(),
        mean: total_ns / samples,
    })
}

/// Validate `report`, then write it atomically to `path`, or print it to
/// stdout when `path` is `None`.
pub fn write_report(report: &AppReport, path: Option<&Path>) -> Result<()> {
    report
        .validate()
        .context("refusing to write an invalid app report")?;
    match path {
        Some(path) => {
            write_json_atomic(path, report)
                .with_context(|| format!("writing report to {}", path.display()))?;
            eprintln!("kui-perf-harness: report written to {}", path.display());
        }
        None => println!("{}", serde_json::to_string_pretty(report)?),
    }
    Ok(())
}

/// A report context built from the schema's offscreen fixture (tests only).
#[cfg(test)]
pub(crate) fn test_context(mode: DriverMode, allocator: AllocatorMode) -> ReportContext {
    let fixture = kui_perf_schema::parse_app_report(include_str!(
        "../../kui-perf-schema/tests/fixtures/app_offscreen_valid.json"
    ))
    .expect("schema fixture parses");
    ReportContext {
        scene: "test".to_owned(),
        mode,
        identity: fixture.identity,
        allocator,
        conditions: fixture.conditions,
    }
}

/// Serialize a stream of `FrameSample`s to CSV at `path`, one row per frame.
///
/// Every `FrameSample` field is one column, named after the field and in
/// field order (a test pins this). Used by the harness binary's
/// `--timeline-out` flag.
///
/// Format choice: plain CSV (not JSONL or arrow) because the primary
/// consumer is the user opening it in a spreadsheet / `awk`-ing for
/// outliers. The aggregated `AppReport` JSON remains the
/// machine-comparable artifact; the CSV is for human diagnosis.
pub fn write_timeline_csv(samples: &[FrameSample], path: &std::path::Path) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    writeln!(
        file,
        "frame,wall_ns,rebuild_ns,layout_ns,render_ns,\
         render_cpu_ns,render_gpu_submit_ns,render_readback_ns,\
         allocs,alloc_bytes,deallocs,dealloc_bytes,\
         render_primitives,render_vertices,layout_cache_hits,layout_cache_misses,\
         atlas_hits,atlas_misses,text_cache_hits,text_cache_misses,\
         shape_invocations,text_lock_acquisitions,\
         tessellated_primitives,occlusion_culled,\
         effect_copies,effect_blur_passes,effect_composites,\
         active_controllers,animator_ticks_fired,tween_samples,simulation_evals"
    )?;
    for s in samples {
        writeln!(
            file,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            s.frame,
            s.wall_ns,
            s.rebuild_ns,
            s.layout_ns,
            s.render_ns,
            s.render_cpu_ns,
            s.render_gpu_submit_ns,
            s.render_readback_ns,
            s.allocs,
            s.alloc_bytes,
            s.deallocs,
            s.dealloc_bytes,
            s.render_primitives,
            s.render_vertices,
            s.layout_cache_hits,
            s.layout_cache_misses,
            s.atlas_hits,
            s.atlas_misses,
            s.text_cache_hits,
            s.text_cache_misses,
            s.shape_invocations,
            s.text_lock_acquisitions,
            s.tessellated_primitives,
            s.occlusion_culled,
            s.effect_copies,
            s.effect_blur_passes,
            s.effect_composites,
            s.active_controllers,
            s.animator_ticks_fired,
            s.tween_samples,
            s.simulation_evals,
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use kui_perf_schema::parse_app_report;

    use super::*;

    fn sample(frame: u64, allocs: u64) -> FrameSample {
        FrameSample::from_metrics(
            frame,
            Duration::from_micros(500 + frame),
            &FrameMetrics {
                frame_alloc_count: allocs,
                frame_alloc_bytes: allocs * 64,
                render_primitive_count: 10,
                ..FrameMetrics::default()
            },
        )
        .with_render_split(
            Duration::from_micros(100),
            Duration::from_micros(200),
            Duration::from_micros(300),
        )
        .with_dealloc_counts(allocs, allocs * 64)
    }

    fn samples() -> Vec<FrameSample> {
        (0..4).map(|frame| sample(frame, 10 + frame)).collect()
    }

    #[test]
    fn high_frequency_frame_sample_does_not_embed_latency_histograms() {
        assert!(
            std::mem::size_of::<FrameSample>() < std::mem::size_of::<FrameLatencyHistogram>(),
            "fixed histograms belong only to the baseline/final interval"
        );
    }

    #[test]
    fn an_offscreen_report_measures_every_frame_and_exact_totals() {
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::Counting),
            &samples(),
        );
        assert_eq!(report.frames, 4);
        assert_eq!(report.wall_ns.measured().expect("wall").samples, 4);
        assert_eq!(report.render_cpu_ns.measured().expect("cpu").p50, 100_000);
        assert_eq!(
            report.alloc_totals,
            Metric::Measured(AllocTotals {
                iters: 4,
                allocs: 46,
                deallocs: 46,
                alloc_bytes: 2_944,
                dealloc_bytes: 2_944,
            })
        );
        assert_eq!(
            report.delivery,
            Metric::NotCaptured(NotCapturedReason::OffscreenDriver)
        );
        assert_eq!(report.instrumentation.frame_boundary, FrameBoundary::Exact);
        report.validate().expect("valid offscreen report");
    }

    #[test]
    fn the_report_parses_back_through_the_schema() {
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::Counting),
            &samples(),
        );
        let json = serde_json::to_string(&report).expect("serializes");
        assert_eq!(parse_app_report(&json).expect("parses"), report);
    }

    #[test]
    fn a_non_counting_allocator_reports_allocations_as_not_captured() {
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::NotCounting),
            &samples(),
        );
        let absent = NotCapturedReason::AllocatorNotCounting;
        assert_eq!(report.allocs_per_frame, Metric::NotCaptured(absent));
        assert_eq!(report.alloc_bytes_per_frame, Metric::NotCaptured(absent));
        assert_eq!(report.alloc_totals, Metric::NotCaptured(absent));
        report
            .validate()
            .expect("a dhat run is valid but carries no allocations");
    }

    #[test]
    fn this_test_binary_does_not_count_allocations() {
        // Only kui's own lib tests and the harness/bench binaries install
        // `SystemCountingAllocator`; this test binary does not.
        assert_eq!(detect_allocator_mode(), AllocatorMode::NotCounting);
    }

    #[test]
    fn a_windowed_report_marks_the_render_split_not_captured() {
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &samples(),
            Some(&PresentSubmissionInterval::default()),
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );
        assert_eq!(
            report.render_cpu_ns,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        );
        assert_eq!(
            report.alloc_totals,
            Metric::NotCaptured(NotCapturedReason::StoreLastFrameBoundary)
        );
        assert!(report.allocs_per_frame.is_measured());
        assert!(report.delivery.is_measured());
        assert_eq!(
            report.instrumentation.frame_boundary,
            FrameBoundary::StoreLast
        );
    }

    #[test]
    fn a_windowed_run_without_a_present_interval_reports_no_delivery() {
        // Missing must never read as zero: without the interval there are no
        // delivery counts, so the section is not captured, and the schema
        // refuses a windowed report without delivery.
        let context = test_context(DriverMode::Windowed, AllocatorMode::Counting);
        for report in [
            aggregate_with_present_submission_metrics(
                &context,
                &samples(),
                None,
                Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
            ),
            aggregate(&context, &samples()),
        ] {
            assert_eq!(
                report.delivery,
                Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
            );
            let error = write_report(&report, None).unwrap_err();
            assert!(
                format!("{error:#}").contains("a windowed run must report delivery"),
                "{error:#}"
            );
        }
    }

    #[test]
    fn an_empty_present_interval_is_not_captured_rather_than_zero() {
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &[],
            Some(&PresentSubmissionInterval::default()),
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );
        let delivery = report.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.publish_to_present_submission_sample_count, 0);
        assert_eq!(
            delivery.publish_to_present_submission_ns,
            Metric::NotCaptured(NotCapturedReason::NoPresentedFrames)
        );
        assert_eq!(
            report.wall_ns,
            Metric::NotCaptured(NotCapturedReason::NoFramesRecorded)
        );
    }

    #[test]
    fn the_timeline_csv_has_one_column_per_sample_field_in_field_order() {
        let sample = sample(0, 10);
        let path = std::env::temp_dir().join(format!(
            "kui-perf-harness-timeline-{}.csv",
            std::process::id()
        ));
        write_timeline_csv(std::slice::from_ref(&sample), &path).expect("writes the CSV");
        let text = std::fs::read_to_string(&path).expect("reads the CSV");
        let _ = std::fs::remove_file(&path);
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().expect("a header").split(',').collect();
        let row: Vec<&str> = lines.next().expect("a row").split(',').collect();
        assert_eq!(row.len(), header.len());
        let json = serde_json::to_string(&sample).expect("serializes");
        let fields = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&json)
            .expect("an object")
            .len();
        assert_eq!(header.len(), fields, "one column per field: {header:?}");
        let positions: Vec<usize> = header
            .iter()
            .map(|name| {
                json.find(&format!("\"{name}\":"))
                    .unwrap_or_else(|| panic!("no field {name}"))
            })
            .collect();
        assert!(
            positions.windows(2).all(|pair| pair[0] < pair[1]),
            "columns follow the field order: {header:?}"
        );
        let deallocs = header
            .iter()
            .position(|name| *name == "deallocs")
            .expect("a deallocs column");
        assert_eq!(row[deallocs], "10");
    }

    #[test]
    fn cumulative_metrics_interval_rejects_present_burst_without_averaging() {
        let before = FrameMetrics {
            render_primitive_count: 10_000,
            render_vertex_count: 20_000,
            layout_cache_hits: 30_000,
            animator_ticks_fired: 40_000,
            ..FrameMetrics::default()
        };
        let after = FrameMetrics {
            render_primitive_count: 10_008,
            render_vertex_count: 20_016,
            layout_cache_hits: 30_006,
            animator_ticks_fired: 40_004,
            frame_alloc_count: 211,
            frame_alloc_bytes: 56_312,
            active_controllers: 3,
            ..FrameMetrics::default()
        };
        assert!(
            FrameSample::from_cumulative_metrics_interval(
                0,
                Duration::from_millis(16),
                &after,
                &before,
                2,
            )
            .is_none(),
            "two submissions in one polling interval cannot be split without averaging"
        );
        let sample = FrameSample::from_cumulative_metrics_interval(
            0,
            Duration::from_millis(16),
            &after,
            &before,
            1,
        )
        .expect("one-submission interval has a lossless cumulative delta");
        assert_eq!(sample.render_primitives, 8);
        assert_eq!(sample.render_vertices, 16);
        assert_eq!(sample.layout_cache_hits, 6);
        assert_eq!(sample.animator_ticks_fired, 4);
        assert_eq!(sample.allocs, 211, "store-last fields are not divided");
        assert_eq!(sample.alloc_bytes, 56_312);
        assert_eq!(sample.active_controllers, 3);
        assert!(
            FrameSample::from_cumulative_metrics_interval(0, Duration::ZERO, &before, &after, 1)
                .is_none(),
            "a reset/backwards epoch must not silently saturate to zero"
        );
    }

    #[test]
    fn report_uses_post_warmup_interval_histogram_without_double_counting() {
        let collector = kui::metrics::MetricsCollector::new();
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(100)),
            Some(Duration::from_millis(40)),
        );
        let warmup_baseline = collector.collect_present_submission_metrics();
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(10)),
            Some(Duration::from_millis(4)),
        );
        let first = FrameSample::from_metrics(0, Duration::ZERO, &collector.collect());
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(20)),
            Some(Duration::from_millis(7)),
        );
        let final_metrics = collector.collect_present_submission_metrics();
        let interval = final_metrics
            .checked_delta_since(&warmup_baseline)
            .expect("post-warmup interval");
        let second = FrameSample::from_metrics(1, Duration::ZERO, &collector.collect());

        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &[first, second],
            Some(&interval),
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );

        let delivery = report.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.publish_to_present_submission_sample_count, 2);
        assert_eq!(delivery.published_frame_count, 2);
        assert_eq!(delivery.present_submission_count, 2);
        assert_eq!(delivery.delivery_ratio_ppm, 1_000_000);
        assert_eq!(delivery.publish_to_present_submission_total_ns, 30_000_000);
        let publish = delivery
            .publish_to_present_submission_ns
            .measured()
            .expect("publish latency");
        assert_eq!(publish.samples, 2);
        assert!(publish.p50 >= 10_000_000);
        assert!(publish.p95 >= 20_000_000);
        assert!(publish.max >= 20_000_000 && publish.max < 100_000_000);
        assert_eq!(publish.mean, 15_000_000);
        assert_eq!(
            delivery.render_thread_present_submission_total_ns,
            11_000_000
        );
        let render = delivery
            .render_thread_present_submission_ns
            .measured()
            .expect("render latency");
        assert!(render.p95 >= 7_000_000);
        assert!(render.max >= 7_000_000 && render.max < 40_000_000);
        assert_eq!(render.mean, 5_500_000);
        report.validate().expect("valid windowed report");
    }

    #[test]
    fn report_exposes_independent_delivery_population_and_ratio() {
        let interval = PresentSubmissionInterval {
            published_frame_count: 100,
            published_frame_id_span: 100,
            mailbox_overwrite_count: 90,
            present_submission_count: 10,
            publish_to_present_submission_sample_count: 10,
            ..PresentSubmissionInterval::default()
        };
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &[],
            Some(&interval),
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );
        let delivery = report.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.published_frame_count, 100);
        assert_eq!(delivery.mailbox_overwrite_count, 90);
        assert_eq!(delivery.present_submission_count, 10);
        assert_eq!(delivery.publish_to_present_submission_sample_count, 10);
        assert_eq!(delivery.delivery_ratio_ppm, 100_000);
    }

    #[test]
    fn the_serialized_report_requires_the_sampler_loss_diagnostic() {
        let interval = PresentSubmissionInterval {
            writer_contentions: 3,
            ..PresentSubmissionInterval::default()
        };
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &samples(),
            Some(&interval),
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        );
        let delivery = report.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.present_submission_writer_contentions, 3);
        assert_eq!(delivery.sampler_missed_submission_count, 0);
        let mut serialized = serde_json::to_value(&report).expect("serializes");
        serialized["delivery"]["measured"]
            .as_object_mut()
            .expect("delivery object")
            .remove("sampler_missed_submission_count");
        assert!(
            parse_app_report(&serialized.to_string()).is_err(),
            "the schema must require the sampler-loss diagnostic"
        );
    }

    #[test]
    fn interval_cursor_rejects_backwards_or_saturated_epochs() {
        let collector = kui::metrics::MetricsCollector::new();
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(1)),
            Some(Duration::from_millis(1)),
        );
        let later = collector.collect_present_submission_metrics();
        let earlier = kui::metrics::PresentSubmissionMetrics::default();
        assert!(earlier.checked_delta_since(&later).is_none());
        let saturated = kui::metrics::PresentSubmissionMetrics {
            saturated: true,
            ..Default::default()
        };
        assert!(saturated.checked_delta_since(&earlier).is_none());
    }

    #[test]
    fn text_counters_total_over_the_run_and_split_per_present() {
        let mut samples = samples();
        for (index, sample) in samples.iter_mut().enumerate() {
            sample.shape_invocations = 300 + index as u64;
            sample.text_lock_acquisitions = 2;
        }
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::Counting),
            &samples,
        );
        assert_eq!(
            report.text,
            kui_perf_schema::TextCounters {
                shape_invocations: 1_206,
                text_lock_acquisitions: 8,
            }
        );

        let counters = |shapes, locks| FrameMetrics {
            text: kui::text::TextCounters {
                shape_invocations: shapes,
                text_lock_acquisitions: locks,
            },
            ..FrameMetrics::default()
        };
        let sample = FrameSample::from_cumulative_metrics_interval(
            0,
            Duration::from_millis(16),
            &counters(1_300, 40),
            &counters(1_000, 30),
            1,
        )
        .expect("one submission");
        assert_eq!(sample.shape_invocations, 300);
        assert_eq!(sample.text_lock_acquisitions, 10);

        let offscreen = FrameSample::from_metrics(0, Duration::ZERO, &counters(7, 3));
        assert_eq!(offscreen.shape_invocations, 7);
        assert_eq!(offscreen.text_lock_acquisitions, 3);
    }

    #[test]
    fn an_offscreen_report_has_no_startup_and_carries_compile_totals() {
        let before = kui::metrics::counters::PipelineCompiles::process();
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::Counting),
            &samples(),
        );
        assert_eq!(
            report.startup,
            Metric::NotCaptured(NotCapturedReason::OffscreenDriver)
        );
        assert!(report.compiles.pipeline_compiles_worker >= before.worker);
        assert!(report.compiles.pipeline_compiles_frame_path >= before.frame_path);
        report.validate().expect("valid offscreen report");
    }

    #[test]
    fn a_windowed_report_carries_the_process_startup_timeline() {
        kui::metrics::startup::StartupTimeline::global()
            .stamp(kui::metrics::startup::StartupStage::ProcessStart);
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::NotCounting),
            &samples(),
            None,
            Metric::NotCaptured(NotCapturedReason::NoWindowTask),
        );
        let timeline = report.startup.measured().expect("a stamped timeline");
        assert!(timeline.stamp("process_start").is_some());
    }

    #[test]
    fn the_startup_timeline_lists_every_process_stamp_in_nanoseconds() {
        use kui::metrics::startup::{StartupStage, StartupTimeline};
        let timeline = StartupTimeline::global();
        timeline.stamp(StartupStage::ProcessStart);
        // The origin is set by the time `stamp` returns, so a stamp 3 ms
        // after a later clock read is at least 3 ms after the origin.
        timeline.stamp_at(
            StartupStage::FirstPresent,
            std::time::Instant::now() + Duration::from_millis(3),
        );
        let report = aggregate_with_present_submission_metrics(
            &test_context(DriverMode::Windowed, AllocatorMode::NotCounting),
            &samples(),
            None,
            Metric::NotCaptured(NotCapturedReason::NoWindowTask),
        );
        let reported = report.startup.measured().expect("a stamped timeline");
        let listed: Vec<(&str, u64)> = reported
            .stamps
            .iter()
            .map(|stamp| (stamp.stage.as_str(), stamp.since_start_ns))
            .collect();
        let expected: Vec<(&str, u64)> = timeline
            .stamped()
            .map(|(stage, elapsed)| {
                let nanos = u64::try_from(elapsed.as_nanos()).expect("a startup fits in u64 ns");
                (stage.name(), nanos)
            })
            .collect();
        assert_eq!(listed, expected);
        assert!(reported.stamp("first_present").expect("stamped") >= 3_000_000);
    }

    #[test]
    fn compile_counts_map_each_thread_class_to_its_own_field() {
        let counts = compile_counts(
            PipelineCompiles {
                frame_path: 1,
                worker: 2,
            },
            FontMatchScans {
                ui_thread: 3,
                render_thread: 4,
                worker: 5,
            },
        );
        assert_eq!(
            counts,
            CompileCounts {
                pipeline_compiles_frame_path: 1,
                pipeline_compiles_worker: 2,
                font_match_scans_ui_thread: 3,
                font_match_scans_render_thread: 4,
                font_match_scans_worker: 5,
            }
        );
    }

    #[test]
    fn compile_counts_are_the_process_totals_not_the_calling_threads() {
        use kui::metrics::counters::FramePath;
        use kui::style::TextStyle;

        // A text system scans once per style it has not matched yet.
        fn scan(styles: &[TextStyle]) {
            let mut system = kui_test::fonts::text_system();
            for style in styles {
                let _ = system.create_buffer("scan", style, None);
            }
        }
        let styles = [
            TextStyle::default(),
            TextStyle::default().bold(),
            TextStyle::default().italic(),
        ];
        let before = FontMatchScans::process();
        // One scan on a UI thread, two on a render thread, three on a
        // worker, and none on this thread.
        std::thread::scope(|scope| {
            scope.spawn(|| {
                FramePath::Ui.mark_current_thread();
                scan(&styles[..1]);
            });
            scope.spawn(|| {
                FramePath::Render.mark_current_thread();
                scan(&styles[..2]);
            });
            scope.spawn(|| scan(&styles));
        });
        let report = aggregate(
            &test_context(DriverMode::Offscreen, AllocatorMode::Counting),
            &samples(),
        );
        let after = FontMatchScans::process();
        let counts = report.compiles;
        for (class, read, earlier, own, later) in [
            (
                "ui_thread",
                counts.font_match_scans_ui_thread,
                before.ui_thread,
                1,
                after.ui_thread,
            ),
            (
                "render_thread",
                counts.font_match_scans_render_thread,
                before.render_thread,
                2,
                after.render_thread,
            ),
            (
                "worker",
                counts.font_match_scans_worker,
                before.worker,
                3,
                after.worker,
            ),
        ] {
            assert!(
                (earlier + own..=later).contains(&read),
                "{class}: {read} is outside {earlier} + {own} ..= {later}"
            );
        }
    }

    /// `FrameMetrics` with the renderer's five work counters at distinct
    /// values: `base` plus 1, 2, 3, 4 and 5.
    fn render_work(base: u64) -> FrameMetrics {
        FrameMetrics {
            render_tessellated_primitives: base + 1,
            render_occlusion_culled: base + 2,
            render_effect_copies: base + 3,
            render_effect_blur_passes: base + 4,
            render_effect_composites: base + 5,
            ..FrameMetrics::default()
        }
    }

    /// The five counters of `sample`, in field order.
    const fn render_work_of(sample: &FrameSample) -> [u64; 5] {
        [
            sample.tessellated_primitives,
            sample.occlusion_culled,
            sample.effect_copies,
            sample.effect_blur_passes,
            sample.effect_composites,
        ]
    }

    #[test]
    fn render_work_counters_split_per_present() {
        let current = FrameMetrics {
            render_tessellated_primitives: 1_300,
            render_occlusion_culled: 500,
            render_effect_copies: 70,
            render_effect_blur_passes: 140,
            render_effect_composites: 210,
            ..FrameMetrics::default()
        };
        let sample = FrameSample::from_cumulative_metrics_interval(
            0,
            Duration::from_millis(16),
            &current,
            &render_work(0),
            1,
        )
        .expect("one submission");
        assert_eq!(render_work_of(&sample), [1_299, 498, 67, 136, 205]);

        let offscreen = FrameSample::from_metrics(0, Duration::ZERO, &render_work(10));
        assert_eq!(render_work_of(&offscreen), [11, 12, 13, 14, 15]);

        let mut backwards = render_work(10);
        backwards.render_effect_composites = 0;
        assert!(
            FrameSample::from_cumulative_metrics_interval(
                0,
                Duration::from_millis(16),
                &backwards,
                &render_work(10),
                1,
            )
            .is_none(),
            "a counter that moved backwards rejects the interval"
        );
    }

    #[test]
    fn the_timeline_csv_carries_the_render_work_counters() {
        let sample = FrameSample::from_metrics(0, Duration::ZERO, &render_work(100));
        let path = std::env::temp_dir().join(format!(
            "kui-perf-harness-render-work-{}.csv",
            std::process::id()
        ));
        write_timeline_csv(std::slice::from_ref(&sample), &path).expect("writes the CSV");
        let text = std::fs::read_to_string(&path).expect("reads the CSV");
        let _ = std::fs::remove_file(&path);
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().expect("a header").split(',').collect();
        let row: Vec<&str> = lines.next().expect("a row").split(',').collect();
        let column = |name: &str| {
            let index = header
                .iter()
                .position(|column| *column == name)
                .unwrap_or_else(|| panic!("no {name} column: {header:?}"));
            row[index]
        };
        assert_eq!(column("tessellated_primitives"), "101");
        assert_eq!(column("occlusion_culled"), "102");
        assert_eq!(column("effect_copies"), "103");
        assert_eq!(column("effect_blur_passes"), "104");
        assert_eq!(column("effect_composites"), "105");
    }
}
