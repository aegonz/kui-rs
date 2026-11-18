//! Process-global metric collector with atomic counters.
//!
//! Mirror impls (`#[cfg(feature = "metrics")]` vs the no-op variant) live
//! side-by-side so the gated path stays in lock-step with the no-op path.

#[cfg(feature = "metrics")]
use std::sync::OnceLock;
#[cfg(feature = "metrics")]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, fence};

use std::time::Duration;

use super::frame_metrics::FrameMetrics;
#[cfg(feature = "metrics")]
use super::latency_histogram::{
    FRAME_LATENCY_HISTOGRAM_BUCKETS, FrameLatencyHistogram, PresentSubmissionMetrics,
    latency_bucket_index,
};
use super::reasons::{LayoutCacheMissReason, LayoutCacheMissReasons};
#[cfg(feature = "metrics")]
use kui_text::internal::FrameTextCounters;

#[cfg(feature = "metrics")]
static NEXT_PRESENT_SUBMISSION_EPOCH: AtomicU64 = AtomicU64::new(1);

#[cfg(feature = "metrics")]
fn allocate_present_submission_epoch() -> u64 {
    NEXT_PRESENT_SUBMISSION_EPOCH
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
            next.checked_add(1)
        })
        .unwrap_or(0)
}

/// Global atomic counters for thread-safe metric collection.
///
/// These are updated by various components during the frame and
/// collected into [`FrameMetrics`] at frame end.
///
/// When the `metrics` feature is disabled, this is a zero-size struct
/// and all methods are no-ops.
#[cfg(feature = "metrics")]
pub struct MetricsCollector {
    rebuild_count: AtomicU64,
    layout_cache_hits: AtomicU64,
    layout_cache_misses: AtomicU64,
    layout_cache_miss_reason_bits: AtomicU64,
    layout_cache_miss_reason_counts: [AtomicU64; LayoutCacheMissReason::COUNT],
    memo_skips: AtomicU64,
    memo_rebuilds: AtomicU64,
    foreach_reuses: AtomicU64,
    foreach_creates: AtomicU64,
    dirty_skips: AtomicU64,
    dirty_mark_count: AtomicU64,
    dirty_drain_count: AtomicU64,
    dirty_drained_ids: AtomicU64,
    dirty_path_hits: AtomicU64,
    dirty_path_misses: AtomicU64,
    dirty_path_rebuild_count: AtomicU64,
    dirty_path_rebuild_entries: AtomicU64,
    full_damage_count: AtomicU64,
    full_damage_reason_bits: AtomicU64,
    damage_rect_count: AtomicU64,
    damage_coalesced_count: AtomicU64,
    damage_sparse_area: AtomicU64,
    damage_bounding_area: AtomicU64,
    render_damage_scissor_count: AtomicU64,
    spatial_rebuild_count: AtomicU64,
    spatial_rebuild_entries: AtomicU64,
    event_input_count: AtomicU64,
    event_output_count: AtomicU64,
    event_coalesced_count: AtomicU64,
    event_invalidation_bits: AtomicU64,
    event_dropped_count: AtomicU64,
    event_queue_depth: AtomicU64,
    render_primitive_count: AtomicU64,
    render_vertex_count: AtomicU64,
    render_index_count: AtomicU64,
    render_upload_bytes: AtomicU64,
    render_draw_calls: AtomicU64,
    render_tessellated_primitives: AtomicU64,
    render_occlusion_culled: AtomicU64,
    render_effect_copies: AtomicU64,
    render_effect_blur_passes: AtomicU64,
    render_effect_composites: AtomicU64,
    render_uniform_writes: AtomicU64,
    render_bind_groups_created: AtomicU64,
    /// The global collector's text counts: kui-text's
    /// `FRAME_TEXT_COUNTERS`, which the text engine bumps. `None` for any
    /// other collector, which counts into `own_text`.
    shared_text: Option<&'static FrameTextCounters>,
    own_text: FrameTextCounters,
    atlas_hits: AtomicU64,
    atlas_misses: AtomicU64,
    frame_alloc_count: AtomicU64,
    frame_dealloc_count: AtomicU64,
    frame_alloc_bytes: AtomicU64,
    frame_dealloc_bytes: AtomicU64,
    rebuild_time_ns: AtomicU64,
    layout_time_ns: AtomicU64,
    render_time_ns: AtomicU64,
    total_time_ns: AtomicU64,
    published_frame_count: AtomicU64,
    published_frame_id_span: AtomicU64,
    mailbox_overwrite_count: AtomicU64,
    present_submission_count: AtomicU64,
    present_submission_failure_count: AtomicU64,
    publish_to_present_submission_sample_count: AtomicU64,
    publish_to_present_submission_total_time_ns: AtomicU64,
    publish_to_present_submission_max_time_ns: AtomicU64,
    render_thread_present_submission_total_time_ns: AtomicU64,
    render_thread_present_submission_max_time_ns: AtomicU64,
    publish_to_present_submission_histogram: [AtomicU64; FRAME_LATENCY_HISTOGRAM_BUCKETS],
    render_thread_present_submission_histogram: [AtomicU64; FRAME_LATENCY_HISTOGRAM_BUCKETS],
    present_submission_epoch: OnceLock<u64>,
    present_submission_writer: AtomicBool,
    present_submission_sequence: AtomicU64,
    present_submission_writer_contentions: AtomicU64,
    active_render_threads: AtomicU64,
    active_controllers: AtomicU64,
    animator_ticks_fired: AtomicU64,
    tween_samples: AtomicU64,
    simulation_evals: AtomicU64,
}

#[cfg(not(feature = "metrics"))]
pub struct MetricsCollector;

#[cfg(feature = "metrics")]
struct PresentSubmissionSummary {
    published_frame_count: u64,
    published_frame_id_span: u64,
    mailbox_overwrite_count: u64,
    present_submission_count: u64,
    present_submission_failure_count: u64,
    sample_count: u64,
    inflight_frame_count: u64,
    publish_total_ns: u64,
    publish_max_ns: u64,
    render_total_ns: u64,
    render_max_ns: u64,
    writer_contentions: u64,
    saturated: bool,
}

#[cfg(feature = "metrics")]
struct PresentSubmissionWriteGuard<'a> {
    writer: &'a AtomicBool,
    sequence: &'a AtomicU64,
}

#[cfg(feature = "metrics")]
impl<'a> PresentSubmissionWriteGuard<'a> {
    fn acquire(writer: &'a AtomicBool, sequence: &'a AtomicU64, contentions: &AtomicU64) -> Self {
        Self::acquire_with_contention_hook(writer, sequence, contentions, || {})
    }

    fn acquire_with_contention_hook(
        writer: &'a AtomicBool,
        sequence: &'a AtomicU64,
        contentions: &AtomicU64,
        on_contention: impl FnOnce(),
    ) -> Self {
        let contended = if writer
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            on_contention();
            while writer
                .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                std::hint::spin_loop();
            }
            true
        } else {
            false
        };
        let guard = Self { writer, sequence };
        let previous = sequence.fetch_add(1, Ordering::AcqRel);
        debug_assert_eq!(
            previous & 1,
            0,
            "present-submission writer sequence was odd"
        );
        if contended {
            let _ = contentions.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_add(1))
            });
        }
        guard
    }
}

#[cfg(feature = "metrics")]
impl Drop for PresentSubmissionWriteGuard<'_> {
    fn drop(&mut self) {
        self.sequence.fetch_add(1, Ordering::Release);
        self.writer.store(false, Ordering::Release);
    }
}

#[cfg(feature = "metrics")]
#[inline]
fn saturating_atomic_add(counter: &AtomicU64, value: u64) {
    let _ = counter.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
        Some(current.saturating_add(value))
    });
}

#[cfg(feature = "metrics")]
impl MetricsCollector {
    /// Create a new metrics collector with all counters at zero.
    pub const fn new() -> Self {
        Self::with_shared_text(None)
    }

    /// The process-wide collector behind [`metrics`]. Its text counts are
    /// kui-text's, which the text engine bumps without depending on kui.
    const fn new_global() -> Self {
        Self::with_shared_text(Some(&kui_text::internal::FRAME_TEXT_COUNTERS))
    }

    /// A collector with all counters at zero, reporting `shared_text` as
    /// its text counts when given.
    const fn with_shared_text(shared_text: Option<&'static FrameTextCounters>) -> Self {
        Self {
            rebuild_count: AtomicU64::new(0),
            layout_cache_hits: AtomicU64::new(0),
            layout_cache_misses: AtomicU64::new(0),
            layout_cache_miss_reason_bits: AtomicU64::new(0),
            layout_cache_miss_reason_counts: [
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ],
            memo_skips: AtomicU64::new(0),
            memo_rebuilds: AtomicU64::new(0),
            foreach_reuses: AtomicU64::new(0),
            foreach_creates: AtomicU64::new(0),
            dirty_skips: AtomicU64::new(0),
            dirty_mark_count: AtomicU64::new(0),
            dirty_drain_count: AtomicU64::new(0),
            dirty_drained_ids: AtomicU64::new(0),
            dirty_path_hits: AtomicU64::new(0),
            dirty_path_misses: AtomicU64::new(0),
            dirty_path_rebuild_count: AtomicU64::new(0),
            dirty_path_rebuild_entries: AtomicU64::new(0),
            full_damage_count: AtomicU64::new(0),
            full_damage_reason_bits: AtomicU64::new(0),
            damage_rect_count: AtomicU64::new(0),
            damage_coalesced_count: AtomicU64::new(0),
            damage_sparse_area: AtomicU64::new(0),
            damage_bounding_area: AtomicU64::new(0),
            render_damage_scissor_count: AtomicU64::new(0),
            spatial_rebuild_count: AtomicU64::new(0),
            spatial_rebuild_entries: AtomicU64::new(0),
            event_input_count: AtomicU64::new(0),
            event_output_count: AtomicU64::new(0),
            event_coalesced_count: AtomicU64::new(0),
            event_invalidation_bits: AtomicU64::new(0),
            event_dropped_count: AtomicU64::new(0),
            event_queue_depth: AtomicU64::new(0),
            render_primitive_count: AtomicU64::new(0),
            render_vertex_count: AtomicU64::new(0),
            render_index_count: AtomicU64::new(0),
            render_upload_bytes: AtomicU64::new(0),
            render_draw_calls: AtomicU64::new(0),
            render_tessellated_primitives: AtomicU64::new(0),
            render_occlusion_culled: AtomicU64::new(0),
            render_effect_copies: AtomicU64::new(0),
            render_effect_blur_passes: AtomicU64::new(0),
            render_effect_composites: AtomicU64::new(0),
            render_uniform_writes: AtomicU64::new(0),
            render_bind_groups_created: AtomicU64::new(0),
            shared_text,
            own_text: FrameTextCounters::new(),
            atlas_hits: AtomicU64::new(0),
            atlas_misses: AtomicU64::new(0),
            frame_alloc_count: AtomicU64::new(0),
            frame_dealloc_count: AtomicU64::new(0),
            frame_alloc_bytes: AtomicU64::new(0),
            frame_dealloc_bytes: AtomicU64::new(0),
            rebuild_time_ns: AtomicU64::new(0),
            layout_time_ns: AtomicU64::new(0),
            render_time_ns: AtomicU64::new(0),
            total_time_ns: AtomicU64::new(0),
            published_frame_count: AtomicU64::new(0),
            published_frame_id_span: AtomicU64::new(0),
            mailbox_overwrite_count: AtomicU64::new(0),
            present_submission_count: AtomicU64::new(0),
            present_submission_failure_count: AtomicU64::new(0),
            publish_to_present_submission_sample_count: AtomicU64::new(0),
            publish_to_present_submission_total_time_ns: AtomicU64::new(0),
            publish_to_present_submission_max_time_ns: AtomicU64::new(0),
            render_thread_present_submission_total_time_ns: AtomicU64::new(0),
            render_thread_present_submission_max_time_ns: AtomicU64::new(0),
            publish_to_present_submission_histogram: [const { AtomicU64::new(0) };
                FRAME_LATENCY_HISTOGRAM_BUCKETS],
            render_thread_present_submission_histogram: [const { AtomicU64::new(0) };
                FRAME_LATENCY_HISTOGRAM_BUCKETS],
            present_submission_epoch: OnceLock::new(),
            present_submission_writer: AtomicBool::new(false),
            present_submission_sequence: AtomicU64::new(0),
            present_submission_writer_contentions: AtomicU64::new(0),
            active_render_threads: AtomicU64::new(0),
            active_controllers: AtomicU64::new(0),
            animator_ticks_fired: AtomicU64::new(0),
            tween_samples: AtomicU64::new(0),
            simulation_evals: AtomicU64::new(0),
        }
    }

    /// The text counts this collector reports.
    #[inline]
    fn text_counters(&self) -> &FrameTextCounters {
        match self.shared_text {
            Some(shared) => shared,
            None => &self.own_text,
        }
    }

    /// Reset UI-frame counters to zero.
    ///
    /// The coherent render-thread present-submission epoch intentionally survives;
    /// interval consumers subtract dedicated cumulative snapshots instead of
    /// racing an asynchronous writer with independent counter resets.
    pub fn reset(&self) {
        self.rebuild_count.store(0, Ordering::Relaxed);
        self.layout_cache_hits.store(0, Ordering::Relaxed);
        self.layout_cache_misses.store(0, Ordering::Relaxed);
        self.layout_cache_miss_reason_bits
            .store(0, Ordering::Relaxed);
        for counter in &self.layout_cache_miss_reason_counts {
            counter.store(0, Ordering::Relaxed);
        }
        self.memo_skips.store(0, Ordering::Relaxed);
        self.memo_rebuilds.store(0, Ordering::Relaxed);
        self.foreach_reuses.store(0, Ordering::Relaxed);
        self.foreach_creates.store(0, Ordering::Relaxed);
        self.dirty_skips.store(0, Ordering::Relaxed);
        self.dirty_mark_count.store(0, Ordering::Relaxed);
        self.dirty_drain_count.store(0, Ordering::Relaxed);
        self.dirty_drained_ids.store(0, Ordering::Relaxed);
        self.dirty_path_hits.store(0, Ordering::Relaxed);
        self.dirty_path_misses.store(0, Ordering::Relaxed);
        self.dirty_path_rebuild_count.store(0, Ordering::Relaxed);
        self.dirty_path_rebuild_entries.store(0, Ordering::Relaxed);
        self.full_damage_count.store(0, Ordering::Relaxed);
        self.full_damage_reason_bits.store(0, Ordering::Relaxed);
        self.damage_rect_count.store(0, Ordering::Relaxed);
        self.damage_coalesced_count.store(0, Ordering::Relaxed);
        self.damage_sparse_area.store(0, Ordering::Relaxed);
        self.damage_bounding_area.store(0, Ordering::Relaxed);
        self.render_damage_scissor_count.store(0, Ordering::Relaxed);
        self.spatial_rebuild_count.store(0, Ordering::Relaxed);
        self.spatial_rebuild_entries.store(0, Ordering::Relaxed);
        self.event_input_count.store(0, Ordering::Relaxed);
        self.event_output_count.store(0, Ordering::Relaxed);
        self.event_coalesced_count.store(0, Ordering::Relaxed);
        self.event_invalidation_bits.store(0, Ordering::Relaxed);
        self.event_dropped_count.store(0, Ordering::Relaxed);
        self.event_queue_depth.store(0, Ordering::Relaxed);
        self.render_primitive_count.store(0, Ordering::Relaxed);
        self.render_vertex_count.store(0, Ordering::Relaxed);
        self.render_index_count.store(0, Ordering::Relaxed);
        self.render_upload_bytes.store(0, Ordering::Relaxed);
        self.render_draw_calls.store(0, Ordering::Relaxed);
        self.render_tessellated_primitives
            .store(0, Ordering::Relaxed);
        self.render_occlusion_culled.store(0, Ordering::Relaxed);
        self.render_effect_copies.store(0, Ordering::Relaxed);
        self.render_effect_blur_passes.store(0, Ordering::Relaxed);
        self.render_effect_composites.store(0, Ordering::Relaxed);
        self.render_uniform_writes.store(0, Ordering::Relaxed);
        self.render_bind_groups_created.store(0, Ordering::Relaxed);
        self.text_counters().reset();
        self.atlas_hits.store(0, Ordering::Relaxed);
        self.atlas_misses.store(0, Ordering::Relaxed);
        self.frame_alloc_count.store(0, Ordering::Relaxed);
        self.frame_dealloc_count.store(0, Ordering::Relaxed);
        self.frame_alloc_bytes.store(0, Ordering::Relaxed);
        self.frame_dealloc_bytes.store(0, Ordering::Relaxed);
        self.rebuild_time_ns.store(0, Ordering::Relaxed);
        self.layout_time_ns.store(0, Ordering::Relaxed);
        self.render_time_ns.store(0, Ordering::Relaxed);
        self.total_time_ns.store(0, Ordering::Relaxed);
        // Render-thread present-submission metrics form a collector-lifetime epoch. UI
        // frame resets intentionally do not touch its coherent cumulative
        // tuple; consumers take interval deltas between two snapshots.
        self.active_controllers.store(0, Ordering::Relaxed);
        self.animator_ticks_fired.store(0, Ordering::Relaxed);
        self.tween_samples.store(0, Ordering::Relaxed);
        self.simulation_evals.store(0, Ordering::Relaxed);
    }

    /// Collect current counter values into a FrameMetrics struct.
    pub fn collect(&self) -> FrameMetrics {
        let present = self.collect_present_submission_summary();
        FrameMetrics {
            rebuild_count: self.rebuild_count.load(Ordering::Relaxed),
            layout_cache_hits: self.layout_cache_hits.load(Ordering::Relaxed),
            layout_cache_misses: self.layout_cache_misses.load(Ordering::Relaxed),
            layout_cache_miss_reason_bits: self
                .layout_cache_miss_reason_bits
                .load(Ordering::Relaxed),
            layout_cache_miss_reason_counts: {
                let mut out = [0u64; LayoutCacheMissReason::COUNT];
                for (i, counter) in self.layout_cache_miss_reason_counts.iter().enumerate() {
                    out[i] = counter.load(Ordering::Relaxed);
                }
                out
            },
            memo_skips: self.memo_skips.load(Ordering::Relaxed),
            memo_rebuilds: self.memo_rebuilds.load(Ordering::Relaxed),
            foreach_reuses: self.foreach_reuses.load(Ordering::Relaxed),
            foreach_creates: self.foreach_creates.load(Ordering::Relaxed),
            dirty_skips: self.dirty_skips.load(Ordering::Relaxed),
            dirty_mark_count: self.dirty_mark_count.load(Ordering::Relaxed),
            dirty_drain_count: self.dirty_drain_count.load(Ordering::Relaxed),
            dirty_drained_ids: self.dirty_drained_ids.load(Ordering::Relaxed),
            dirty_path_hits: self.dirty_path_hits.load(Ordering::Relaxed),
            dirty_path_misses: self.dirty_path_misses.load(Ordering::Relaxed),
            dirty_path_rebuild_count: self.dirty_path_rebuild_count.load(Ordering::Relaxed),
            dirty_path_rebuild_entries: self.dirty_path_rebuild_entries.load(Ordering::Relaxed),
            full_damage_count: self.full_damage_count.load(Ordering::Relaxed),
            full_damage_reason_bits: self.full_damage_reason_bits.load(Ordering::Relaxed),
            damage_rect_count: self.damage_rect_count.load(Ordering::Relaxed),
            damage_coalesced_count: self.damage_coalesced_count.load(Ordering::Relaxed),
            damage_sparse_area: self.damage_sparse_area.load(Ordering::Relaxed),
            damage_bounding_area: self.damage_bounding_area.load(Ordering::Relaxed),
            render_damage_scissor_count: self.render_damage_scissor_count.load(Ordering::Relaxed),
            spatial_rebuild_count: self.spatial_rebuild_count.load(Ordering::Relaxed),
            spatial_rebuild_entries: self.spatial_rebuild_entries.load(Ordering::Relaxed),
            event_input_count: self.event_input_count.load(Ordering::Relaxed),
            event_output_count: self.event_output_count.load(Ordering::Relaxed),
            event_coalesced_count: self.event_coalesced_count.load(Ordering::Relaxed),
            event_invalidation_bits: self.event_invalidation_bits.load(Ordering::Relaxed),
            event_dropped_count: self.event_dropped_count.load(Ordering::Relaxed),
            event_queue_depth: self.event_queue_depth.load(Ordering::Relaxed),
            render_primitive_count: self.render_primitive_count.load(Ordering::Relaxed),
            render_vertex_count: self.render_vertex_count.load(Ordering::Relaxed),
            render_index_count: self.render_index_count.load(Ordering::Relaxed),
            render_upload_bytes: self.render_upload_bytes.load(Ordering::Relaxed),
            render_draw_calls: self.render_draw_calls.load(Ordering::Relaxed),
            render_tessellated_primitives: self
                .render_tessellated_primitives
                .load(Ordering::Relaxed),
            render_occlusion_culled: self.render_occlusion_culled.load(Ordering::Relaxed),
            render_effect_copies: self.render_effect_copies.load(Ordering::Relaxed),
            render_effect_blur_passes: self.render_effect_blur_passes.load(Ordering::Relaxed),
            render_effect_composites: self.render_effect_composites.load(Ordering::Relaxed),
            render_uniform_writes: self.render_uniform_writes.load(Ordering::Relaxed),
            render_bind_groups_created: self.render_bind_groups_created.load(Ordering::Relaxed),
            text_cache_hits: self.text_counters().text_cache_hits(),
            text_cache_misses: self.text_counters().text_cache_misses(),
            text: self.text_counters().text(),
            atlas_hits: self.atlas_hits.load(Ordering::Relaxed),
            atlas_misses: self.atlas_misses.load(Ordering::Relaxed),
            frame_alloc_count: self.frame_alloc_count.load(Ordering::Relaxed),
            frame_dealloc_count: self.frame_dealloc_count.load(Ordering::Relaxed),
            frame_alloc_bytes: self.frame_alloc_bytes.load(Ordering::Relaxed),
            frame_dealloc_bytes: self.frame_dealloc_bytes.load(Ordering::Relaxed),
            rebuild_time: Duration::from_nanos(self.rebuild_time_ns.load(Ordering::Relaxed)),
            layout_time: Duration::from_nanos(self.layout_time_ns.load(Ordering::Relaxed)),
            render_time: Duration::from_nanos(self.render_time_ns.load(Ordering::Relaxed)),
            total_time: Duration::from_nanos(self.total_time_ns.load(Ordering::Relaxed)),
            published_frame_count: present.published_frame_count,
            published_frame_id_span: present.published_frame_id_span,
            mailbox_overwrite_count: present.mailbox_overwrite_count,
            present_submission_count: present.present_submission_count,
            present_submission_failure_count: present.present_submission_failure_count,
            publish_to_present_submission_sample_count: present.sample_count,
            publish_to_present_submission_total_time: Duration::from_nanos(
                present.publish_total_ns,
            ),
            publish_to_present_submission_max_time: Duration::from_nanos(present.publish_max_ns),
            render_thread_present_submission_total_time: Duration::from_nanos(
                present.render_total_ns,
            ),
            render_thread_present_submission_max_time: Duration::from_nanos(present.render_max_ns),
            inflight_frame_count: present.inflight_frame_count,
            present_submission_saturated: present.saturated,
            present_submission_writer_contentions: present.writer_contentions,
            active_render_threads: self.active_render_threads.load(Ordering::Acquire),
            active_controllers: self.active_controllers.load(Ordering::Relaxed),
            animator_ticks_fired: self.animator_ticks_fired.load(Ordering::Relaxed),
            tween_samples: self.tween_samples.load(Ordering::Relaxed),
            simulation_evals: self.simulation_evals.load(Ordering::Relaxed),
        }
    }

    fn collect_present_submission_summary(&self) -> PresentSubmissionSummary {
        loop {
            let sequence_before = self.present_submission_sequence.load(Ordering::Acquire);
            if sequence_before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }

            let published_frame_count = self.published_frame_count.load(Ordering::Relaxed);
            let published_frame_id_span = self.published_frame_id_span.load(Ordering::Relaxed);
            let mailbox_overwrite_count = self.mailbox_overwrite_count.load(Ordering::Relaxed);
            let present_submission_count = self.present_submission_count.load(Ordering::Relaxed);
            let present_submission_failure_count = self
                .present_submission_failure_count
                .load(Ordering::Relaxed);
            let sample_count = self
                .publish_to_present_submission_sample_count
                .load(Ordering::Relaxed);
            let publish_total_ns = self
                .publish_to_present_submission_total_time_ns
                .load(Ordering::Relaxed);
            let publish_max_ns = self
                .publish_to_present_submission_max_time_ns
                .load(Ordering::Relaxed);
            let render_total_ns = self
                .render_thread_present_submission_total_time_ns
                .load(Ordering::Relaxed);
            let render_max_ns = self
                .render_thread_present_submission_max_time_ns
                .load(Ordering::Relaxed);
            let writer_contentions = self
                .present_submission_writer_contentions
                .load(Ordering::Relaxed);

            // Seqlock read barrier: keep every payload load between the two
            // sequence observations. An acquire load alone at the end does
            // not stop preceding relaxed loads from moving past it.
            fence(Ordering::Acquire);
            let sequence_after = self.present_submission_sequence.load(Ordering::Relaxed);
            let writer_active = self.present_submission_writer.load(Ordering::Acquire);
            if sequence_before == sequence_after && !writer_active {
                let terminal_count = mailbox_overwrite_count
                    .checked_add(present_submission_count)
                    .and_then(|count| count.checked_add(present_submission_failure_count));
                let inflight_frame_count =
                    terminal_count.and_then(|count| published_frame_count.checked_sub(count));
                return PresentSubmissionSummary {
                    published_frame_count,
                    published_frame_id_span,
                    mailbox_overwrite_count,
                    present_submission_count,
                    present_submission_failure_count,
                    sample_count,
                    inflight_frame_count: inflight_frame_count.unwrap_or(u64::MAX),
                    publish_total_ns,
                    publish_max_ns,
                    render_total_ns,
                    render_max_ns,
                    writer_contentions,
                    saturated: inflight_frame_count.is_none()
                        || published_frame_count == u64::MAX
                        || published_frame_id_span == u64::MAX
                        || mailbox_overwrite_count == u64::MAX
                        || present_submission_count == u64::MAX
                        || present_submission_failure_count == u64::MAX
                        || sample_count == u64::MAX
                        || publish_total_ns == u64::MAX
                        || render_total_ns == u64::MAX
                        || writer_contentions == u64::MAX,
                };
            }
            std::hint::spin_loop();
        }
    }

    /// Capture the coherent cumulative present-submission epoch, including fixed
    /// histograms. This scans the histogram atomics and is intended for
    /// interval boundaries (for example post-warmup and final), not a 1ms
    /// sampling loop. [`Self::collect`] reads only the lightweight scalars.
    pub fn collect_present_submission_metrics(&self) -> PresentSubmissionMetrics {
        let collector_epoch = *self
            .present_submission_epoch
            .get_or_init(allocate_present_submission_epoch);
        loop {
            let sequence_before = self.present_submission_sequence.load(Ordering::Acquire);
            if sequence_before & 1 != 0 {
                std::hint::spin_loop();
                continue;
            }

            let published_frame_count = self.published_frame_count.load(Ordering::Relaxed);
            let published_frame_id_span = self.published_frame_id_span.load(Ordering::Relaxed);
            let mailbox_overwrite_count = self.mailbox_overwrite_count.load(Ordering::Relaxed);
            let present_submission_count = self.present_submission_count.load(Ordering::Relaxed);
            let present_submission_failure_count = self
                .present_submission_failure_count
                .load(Ordering::Relaxed);
            let sample_count = self
                .publish_to_present_submission_sample_count
                .load(Ordering::Relaxed);
            let publish_total_ns = self
                .publish_to_present_submission_total_time_ns
                .load(Ordering::Relaxed);
            let publish_max_ns = self
                .publish_to_present_submission_max_time_ns
                .load(Ordering::Relaxed);
            let render_total_ns = self
                .render_thread_present_submission_total_time_ns
                .load(Ordering::Relaxed);
            let render_max_ns = self
                .render_thread_present_submission_max_time_ns
                .load(Ordering::Relaxed);
            let writer_contentions = self
                .present_submission_writer_contentions
                .load(Ordering::Relaxed);
            let active_render_threads = self.active_render_threads.load(Ordering::Acquire);
            let mut publish_buckets = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
            let mut render_buckets = [0; FRAME_LATENCY_HISTOGRAM_BUCKETS];
            for index in 0..FRAME_LATENCY_HISTOGRAM_BUCKETS {
                publish_buckets[index] =
                    self.publish_to_present_submission_histogram[index].load(Ordering::Relaxed);
                render_buckets[index] =
                    self.render_thread_present_submission_histogram[index].load(Ordering::Relaxed);
            }

            fence(Ordering::Acquire);
            let sequence_after = self.present_submission_sequence.load(Ordering::Relaxed);
            let writer_active = self.present_submission_writer.load(Ordering::Acquire);
            if sequence_before == sequence_after && !writer_active {
                let publish_histogram = FrameLatencyHistogram {
                    buckets: publish_buckets,
                };
                let render_histogram = FrameLatencyHistogram {
                    buckets: render_buckets,
                };
                let terminal_count = mailbox_overwrite_count
                    .checked_add(present_submission_count)
                    .and_then(|count| count.checked_add(present_submission_failure_count));
                let inflight_frame_count =
                    terminal_count.and_then(|count| published_frame_count.checked_sub(count));
                return PresentSubmissionMetrics {
                    collector_epoch,
                    published_frame_count,
                    published_frame_id_span,
                    mailbox_overwrite_count,
                    present_submission_count,
                    present_submission_failure_count,
                    publish_to_present_submission_sample_count: sample_count,
                    publish_to_present_submission_total_time: Duration::from_nanos(
                        publish_total_ns,
                    ),
                    publish_to_present_submission_max_time: Duration::from_nanos(publish_max_ns),
                    render_thread_present_submission_total_time: Duration::from_nanos(
                        render_total_ns,
                    ),
                    render_thread_present_submission_max_time: Duration::from_nanos(render_max_ns),
                    writer_contentions,
                    active_render_threads,
                    inflight_frame_count: inflight_frame_count.unwrap_or(u64::MAX),
                    saturated: inflight_frame_count.is_none()
                        || published_frame_count == u64::MAX
                        || published_frame_id_span == u64::MAX
                        || mailbox_overwrite_count == u64::MAX
                        || present_submission_count == u64::MAX
                        || present_submission_failure_count == u64::MAX
                        || sample_count == u64::MAX
                        || publish_total_ns == u64::MAX
                        || render_total_ns == u64::MAX
                        || writer_contentions == u64::MAX
                        || publish_histogram.is_saturated()
                        || render_histogram.is_saturated(),
                    publish_to_present_submission_histogram: publish_histogram,
                    render_thread_present_submission_histogram: render_histogram,
                };
            }
            std::hint::spin_loop();
        }
    }

    /// Increment rebuild count.
    #[inline]
    pub fn inc_rebuild(&self) {
        self.rebuild_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment layout cache hit count.
    #[inline]
    pub fn inc_layout_cache_hit(&self) {
        self.layout_cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment layout cache miss count.
    #[inline]
    pub fn inc_layout_cache_miss(&self) {
        self.record_layout_cache_miss(LayoutCacheMissReason::Unspecified);
    }

    /// Increment layout cache miss count with a reason.
    #[inline]
    pub fn record_layout_cache_miss(&self, reason: LayoutCacheMissReason) {
        self.record_layout_cache_miss_reasons(LayoutCacheMissReasons::one(reason));
    }

    /// Increment layout cache miss count with a reason set.
    ///
    /// `layout_cache_misses` is bumped exactly once per call, while every
    /// reason in the set increments its own per-reason counter. The bitset
    /// is `OR`d so the union of reasons observed this frame is preserved.
    #[inline]
    pub fn record_layout_cache_miss_reasons(&self, reasons: LayoutCacheMissReasons) {
        self.layout_cache_misses.fetch_add(1, Ordering::Relaxed);
        self.layout_cache_miss_reason_bits
            .fetch_or(reasons.bits(), Ordering::Relaxed);
        for reason in LayoutCacheMissReason::all() {
            if reasons.contains(reason) {
                self.layout_cache_miss_reason_counts[reason.index()]
                    .fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Increment memo skip count.
    #[inline]
    pub fn inc_memo_skip(&self) {
        self.memo_skips.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment memo rebuild count.
    #[inline]
    pub fn inc_memo_rebuild(&self) {
        self.memo_rebuilds.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment ForEach reuse count.
    #[inline]
    pub fn inc_foreach_reuse(&self) {
        self.foreach_reuses.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment ForEach create count.
    #[inline]
    pub fn inc_foreach_create(&self) {
        self.foreach_creates.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment dirty skip count.
    #[inline]
    pub fn inc_dirty_skip(&self) {
        self.dirty_skips.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment dirty mark count.
    #[inline]
    pub fn inc_dirty_mark(&self) {
        self.dirty_mark_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one dirty-registry drain pass.
    #[inline]
    pub fn record_dirty_drain(&self, drained_ids: u64) {
        self.dirty_drain_count.fetch_add(1, Ordering::Relaxed);
        self.dirty_drained_ids
            .fetch_add(drained_ids, Ordering::Relaxed);
    }

    /// Record a dirty-path index hit.
    #[inline]
    pub fn inc_dirty_path_hit(&self) {
        self.dirty_path_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Record a dirty-path index miss.
    #[inline]
    pub fn inc_dirty_path_miss(&self) {
        self.dirty_path_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Record one dirty-path index rebuild.
    #[inline]
    pub fn record_dirty_path_rebuild(&self, entries: u64) {
        self.dirty_path_rebuild_count
            .fetch_add(1, Ordering::Relaxed);
        self.dirty_path_rebuild_entries
            .fetch_add(entries, Ordering::Relaxed);
    }

    /// Increment full-damage count.
    #[inline]
    pub fn inc_full_damage(&self, reason: crate::damage::FullDamageReason) {
        self.full_damage_count.fetch_add(1, Ordering::Relaxed);
        self.full_damage_reason_bits.fetch_or(
            crate::damage::FullDamageReasons::one(reason).bits(),
            Ordering::Relaxed,
        );
    }

    /// Record damage-region diagnostics for the frame.
    #[inline]
    pub fn record_damage_region(
        &self,
        rect_count: u64,
        coalesced_count: u64,
        sparse_area: u64,
        bounding_area: u64,
    ) {
        self.damage_rect_count
            .fetch_add(rect_count, Ordering::Relaxed);
        self.damage_coalesced_count
            .fetch_add(coalesced_count, Ordering::Relaxed);
        self.damage_sparse_area
            .fetch_add(sparse_area, Ordering::Relaxed);
        self.damage_bounding_area
            .fetch_add(bounding_area, Ordering::Relaxed);
    }

    /// Record final renderer damage scissor count.
    #[inline]
    pub fn record_render_damage_scissors(&self, scissor_count: u64) {
        self.render_damage_scissor_count
            .fetch_add(scissor_count, Ordering::Relaxed);
    }

    /// Record one spatial-index rebuild.
    #[inline]
    pub fn record_spatial_rebuild(&self, entries: u64) {
        self.spatial_rebuild_count.fetch_add(1, Ordering::Relaxed);
        self.spatial_rebuild_entries
            .fetch_add(entries, Ordering::Relaxed);
    }

    /// Record one event drain pass.
    #[inline]
    pub fn record_event_drain(&self, input_count: u64, output_count: u64, coalesced_count: u64) {
        self.event_input_count
            .fetch_add(input_count, Ordering::Relaxed);
        self.event_output_count
            .fetch_add(output_count, Ordering::Relaxed);
        self.event_coalesced_count
            .fetch_add(coalesced_count, Ordering::Relaxed);
    }

    /// Record framework invalidation bits requested by event handling.
    #[inline]
    pub fn record_event_invalidation_bits(&self, bits: u64) {
        self.event_invalidation_bits
            .fetch_or(bits, Ordering::Relaxed);
    }

    /// Record an event dropped by a bounded queue.
    #[inline]
    pub fn inc_event_dropped(&self) {
        self.event_dropped_count.fetch_add(1, Ordering::Relaxed);
    }

    /// Record the current bounded event queue depth.
    #[inline]
    pub fn record_event_queue_depth(&self, depth: u64) {
        self.event_queue_depth.fetch_max(depth, Ordering::Relaxed);
    }

    /// Record render upload statistics.
    #[inline]
    pub fn record_render(
        &self,
        primitive_count: u64,
        vertex_count: u64,
        index_count: u64,
        upload_bytes: u64,
    ) {
        self.render_primitive_count
            .fetch_add(primitive_count, Ordering::Relaxed);
        self.render_vertex_count
            .fetch_add(vertex_count, Ordering::Relaxed);
        self.render_index_count
            .fetch_add(index_count, Ordering::Relaxed);
        self.render_upload_bytes
            .fetch_add(upload_bytes, Ordering::Relaxed);
    }

    /// Record one GPU draw call (`draw_indexed` or `draw`) issued by
    /// the renderer this frame. The unified renderer increments once
    /// per `draw_indexed`/`draw` in the main pass; composite dispatches
    /// (blur, static graphic, shader paint/effect, raster cache,
    /// backdrop blur) each contribute as well.
    ///
    /// Used to track the effectiveness of pipeline-state batching:
    /// fewer draws at the same primitive count means less per-call
    /// wgpu queue work. See Phase 4 of the sub-ms frame budget plan.
    #[inline]
    pub fn inc_render_draw_calls(&self, count: u64) {
        self.render_draw_calls.fetch_add(count, Ordering::Relaxed);
    }

    /// Record one frame's prep work in the unified renderer: the
    /// primitives it tessellated and the top-level primitives occlusion
    /// dropped (see [`crate::render::RenderWorkCounts`]). The renderer
    /// calls it once per frame.
    #[inline]
    pub fn record_render_prep(&self, tessellated_primitives: u64, occlusion_culled: u64) {
        self.render_tessellated_primitives
            .fetch_add(tessellated_primitives, Ordering::Relaxed);
        self.render_occlusion_culled
            .fetch_add(occlusion_culled, Ordering::Relaxed);
    }

    /// Record one frame's effect work in the unified renderer: its
    /// source fills, blur passes and effect composite draws (see
    /// [`crate::render::RenderWorkCounts`]). The renderer calls it once
    /// per frame.
    #[inline]
    pub fn record_effect_work(&self, copies: u64, blur_passes: u64, composites: u64) {
        self.render_effect_copies
            .fetch_add(copies, Ordering::Relaxed);
        self.render_effect_blur_passes
            .fetch_add(blur_passes, Ordering::Relaxed);
        self.render_effect_composites
            .fetch_add(composites, Ordering::Relaxed);
    }

    /// Record one frame's uniform bindings in the unified renderer: the
    /// uniform buffer writes it made and the bind groups it created (see
    /// [`crate::render::RenderWorkCounts`]). The renderer calls it once per
    /// frame.
    #[inline]
    pub fn record_render_bindings(&self, uniform_writes: u64, bind_groups_created: u64) {
        self.render_uniform_writes
            .fetch_add(uniform_writes, Ordering::Relaxed);
        self.render_bind_groups_created
            .fetch_add(bind_groups_created, Ordering::Relaxed);
    }

    /// Count one shaped-text cache hit.
    #[inline]
    pub fn inc_text_cache_hit(&self) {
        self.text_counters().inc_text_cache_hit();
    }

    /// Count one shaped-text cache miss.
    #[inline]
    pub fn inc_text_cache_miss(&self) {
        self.text_counters().inc_text_cache_miss();
    }

    /// Count one shape request (`TextBuffer::new`).
    #[inline]
    pub fn inc_shape_invocation(&self) {
        self.text_counters().inc_shape_invocation();
    }

    /// Count one acquisition of the shared `Mutex<TextSystem>`.
    #[inline]
    pub fn inc_text_lock_acquisition(&self) {
        self.text_counters().inc_text_lock_acquisition();
    }

    /// Increment glyph atlas hit count.
    #[inline]
    pub fn inc_atlas_hit(&self) {
        self.atlas_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment glyph atlas miss count.
    #[inline]
    pub fn inc_atlas_miss(&self) {
        self.atlas_misses.fetch_add(1, Ordering::Relaxed);
    }

    /// Record per-frame phase durations.
    ///
    /// Stores nanoseconds (saturating to `u64::MAX`) so a `collect()` snapshot
    /// surfaces them as `Duration` fields. Called once per frame from the
    /// window task render loop.
    #[inline]
    pub fn record_frame_phase_times(
        &self,
        rebuild: Duration,
        layout: Duration,
        render: Duration,
        total: Duration,
    ) {
        let to_ns = |d: Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        self.rebuild_time_ns
            .store(to_ns(rebuild), Ordering::Relaxed);
        self.layout_time_ns.store(to_ns(layout), Ordering::Relaxed);
        self.render_time_ns.store(to_ns(render), Ordering::Relaxed);
        self.total_time_ns.store(to_ns(total), Ordering::Relaxed);
    }

    /// Record one publication before the snapshot becomes visible to the
    /// render thread.
    ///
    /// `frame_id_advance` is computed per mailbox and `overwrote` reports the
    /// displaced slot, so publication and overwrite become one coherent
    /// allocation-free event rather than two counters that a reader could tear.
    #[inline]
    pub fn record_frame_publication(&self, frame_id_advance: u64, overwrote: bool) {
        let _write = PresentSubmissionWriteGuard::acquire(
            &self.present_submission_writer,
            &self.present_submission_sequence,
            &self.present_submission_writer_contentions,
        );
        saturating_atomic_add(&self.published_frame_count, 1);
        saturating_atomic_add(&self.published_frame_id_span, frame_id_advance);
        if overwrote {
            saturating_atomic_add(&self.mailbox_overwrite_count, 1);
        }
    }

    /// Record one frame whose call to [`wgpu::Queue::present`] returned.
    ///
    /// WGPU defines this boundary as scheduling presentation; it does not expose
    /// portable compositor/display-completion feedback. The independent
    /// submission counter is always incremented. Latency histograms are updated
    /// only when both monotonic durations are present, allowing gates to detect
    /// a missing sample instead of silently treating it as delivery.
    ///
    /// The collector is shared by render threads from every window. Contended
    /// acquisitions are counted in
    /// [`FrameMetrics::present_submission_writer_contentions`] so deployments can
    /// measure the collision rate instead of assuming it is negligible.
    #[inline]
    pub fn record_present_submission(
        &self,
        publish_to_present_submission: Option<Duration>,
        render_thread_present_submission: Option<Duration>,
    ) {
        let _write = PresentSubmissionWriteGuard::acquire(
            &self.present_submission_writer,
            &self.present_submission_sequence,
            &self.present_submission_writer_contentions,
        );
        saturating_atomic_add(&self.present_submission_count, 1);
        if let (Some(publish), Some(render)) = (
            publish_to_present_submission,
            render_thread_present_submission,
        ) {
            let to_ns = |duration: Duration| u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX);
            let publish_ns = to_ns(publish);
            let render_ns = to_ns(render);
            saturating_atomic_add(
                &self.publish_to_present_submission_total_time_ns,
                publish_ns,
            );
            self.publish_to_present_submission_max_time_ns
                .fetch_max(publish_ns, Ordering::Relaxed);
            saturating_atomic_add(
                &self.render_thread_present_submission_total_time_ns,
                render_ns,
            );
            self.render_thread_present_submission_max_time_ns
                .fetch_max(render_ns, Ordering::Relaxed);
            saturating_atomic_add(
                &self.publish_to_present_submission_histogram[latency_bucket_index(publish_ns)],
                1,
            );
            saturating_atomic_add(
                &self.render_thread_present_submission_histogram[latency_bucket_index(render_ns)],
                1,
            );
            saturating_atomic_add(&self.publish_to_present_submission_sample_count, 1);
        } else {
            debug_assert!(
                publish_to_present_submission.is_none()
                    && render_thread_present_submission.is_none(),
                "present-submission latency durations must be both present or both absent",
            );
        }
    }

    /// Record one dequeued snapshot that did not reach `Queue::present`:
    /// a surface failure, (V1-D14) an empty-damage skip, or (A9) a checked
    /// frame a newer publication replaced after the acquire. Counting all
    /// three here keeps every publication terminal.
    #[inline]
    pub fn record_present_submission_failure(&self) {
        let _write = PresentSubmissionWriteGuard::acquire(
            &self.present_submission_writer,
            &self.present_submission_sequence,
            &self.present_submission_writer_contentions,
        );
        saturating_atomic_add(&self.present_submission_failure_count, 1);
    }

    /// Mark one render loop active for shutdown-boundary diagnostics.
    ///
    /// This collector-lifetime gauge is intentionally independent of UI-frame
    /// resets. `AcqRel` RMWs form the lifecycle hand-off used by the windowed
    /// harness: observing zero with `Acquire` happens after every exiting
    /// render loop's final latency publication.
    #[inline]
    pub(crate) fn inc_active_render_threads(&self) {
        self.active_render_threads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_add(1)
            })
            .expect("active render-thread metric overflow");
    }

    /// Mark one render loop inactive after its mailbox has drained and the
    /// loop has recorded its final terminal present-submission outcome.
    #[inline]
    pub(crate) fn dec_active_render_threads(&self) {
        self.active_render_threads
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                current.checked_sub(1)
            })
            .expect("active render-thread metric underflow");
    }

    /// Record per-frame allocation deltas from the
    /// [`alloc_counter`](crate::alloc_counter) wrapper.
    ///
    /// Stores rather than accumulates so each frame overwrites the previous
    /// reading; callers compute the snapshot delta on their side and pass it
    /// in. Counters are clamped to `u64::MAX` when the host platform's
    /// `usize` exceeds the storage width.
    #[inline]
    pub fn record_frame_allocs(&self, delta: crate::alloc_counter::AllocSnapshot) {
        let to_u64 = |v: usize| u64::try_from(v).unwrap_or(u64::MAX);
        self.frame_alloc_count
            .store(to_u64(delta.allocs), Ordering::Relaxed);
        self.frame_dealloc_count
            .store(to_u64(delta.deallocs), Ordering::Relaxed);
        self.frame_alloc_bytes
            .store(to_u64(delta.alloc_bytes), Ordering::Relaxed);
        self.frame_dealloc_bytes
            .store(to_u64(delta.dealloc_bytes), Ordering::Relaxed);
    }

    /// Set the count of frame registrations active in this frame's
    /// `SchedulerBinding::fire` pass, animation controllers among them.
    /// Stored (not accumulated) so the value reflects the steady-state
    /// population.
    #[inline]
    pub fn set_active_controllers(&self, count: u64) {
        self.active_controllers.store(count, Ordering::Relaxed);
    }

    /// Increment the count of registration closures run this frame.
    /// Called once per closure that `FrameRegistry::fire` runs.
    #[inline]
    pub fn inc_animator_tick(&self) {
        self.animator_ticks_fired.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the count of `Tween<T>::lerp` evaluations this frame.
    /// One increment per lerp call across any active tween simulation.
    #[inline]
    pub fn inc_tween_sample(&self) {
        self.tween_samples.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the count of simulation evaluations this frame.
    /// Called once per `tick_controller` invocation regardless of
    /// simulation kind (Tween / Spring / Friction / Keyframe).
    #[inline]
    pub fn inc_simulation_eval(&self) {
        self.simulation_evals.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(not(feature = "metrics"))]
impl MetricsCollector {
    /// Create a new metrics collector (no-op without `metrics` feature).
    pub const fn new() -> Self {
        Self
    }

    /// Reset all counters (no-op without `metrics` feature).
    #[inline]
    pub fn reset(&self) {}

    /// Collect current counter values (returns zeroed metrics without `metrics` feature).
    #[inline]
    pub fn collect(&self) -> FrameMetrics {
        FrameMetrics::default()
    }

    /// Collect the present-submission epoch (zeroed without `metrics`).
    #[inline]
    pub fn collect_present_submission_metrics(
        &self,
    ) -> super::latency_histogram::PresentSubmissionMetrics {
        super::latency_histogram::PresentSubmissionMetrics::default()
    }

    /// Increment rebuild count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_rebuild(&self) {}

    /// Increment layout cache hit count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_layout_cache_hit(&self) {}

    /// Increment layout cache miss count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_layout_cache_miss(&self) {}

    /// Increment layout cache miss count with a reason (no-op without `metrics` feature).
    #[inline]
    pub fn record_layout_cache_miss(&self, _reason: LayoutCacheMissReason) {}

    /// Increment layout cache miss count with reason bits (no-op without `metrics` feature).
    #[inline]
    pub fn record_layout_cache_miss_reasons(&self, _reasons: LayoutCacheMissReasons) {}

    /// Increment memo skip count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_memo_skip(&self) {}

    /// Increment memo rebuild count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_memo_rebuild(&self) {}

    /// Increment ForEach reuse count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_foreach_reuse(&self) {}

    /// Increment ForEach create count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_foreach_create(&self) {}

    /// Increment dirty skip count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_dirty_skip(&self) {}

    /// Increment dirty mark count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_dirty_mark(&self) {}

    /// Record one dirty-registry drain pass (no-op without `metrics` feature).
    #[inline]
    pub fn record_dirty_drain(&self, _drained_ids: u64) {}

    #[inline]
    pub fn inc_dirty_path_hit(&self) {}

    #[inline]
    pub fn inc_dirty_path_miss(&self) {}

    /// Record one dirty-path index rebuild (no-op without `metrics` feature).
    #[inline]
    pub fn record_dirty_path_rebuild(&self, _entries: u64) {}

    /// Increment full-damage count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_full_damage(&self, _reason: crate::damage::FullDamageReason) {}

    /// Record damage-region diagnostics (no-op without `metrics` feature).
    #[inline]
    pub fn record_damage_region(
        &self,
        _rect_count: u64,
        _coalesced_count: u64,
        _sparse_area: u64,
        _bounding_area: u64,
    ) {
    }

    /// Record final renderer damage scissor count (no-op without `metrics` feature).
    #[inline]
    pub fn record_render_damage_scissors(&self, _scissor_count: u64) {}

    /// Record one spatial-index rebuild (no-op without `metrics` feature).
    #[inline]
    pub fn record_spatial_rebuild(&self, _entries: u64) {}

    /// Record one event drain pass (no-op without `metrics` feature).
    #[inline]
    pub fn record_event_drain(&self, _input_count: u64, _output_count: u64, _coalesced_count: u64) {
    }

    /// Record framework invalidation bits requested by event handling.
    #[inline]
    pub fn record_event_invalidation_bits(&self, _bits: u64) {}

    /// Record an event dropped by a bounded queue (no-op without `metrics` feature).
    #[inline]
    pub fn inc_event_dropped(&self) {}

    /// Record the current bounded event queue depth (no-op without `metrics` feature).
    #[inline]
    pub fn record_event_queue_depth(&self, _depth: u64) {}

    /// Record render upload statistics (no-op without `metrics` feature).
    #[inline]
    pub fn record_render(
        &self,
        _primitive_count: u64,
        _vertex_count: u64,
        _index_count: u64,
        _upload_bytes: u64,
    ) {
    }

    /// Record one GPU draw call (no-op without `metrics` feature).
    #[inline]
    pub fn inc_render_draw_calls(&self, _count: u64) {}

    /// Record one frame's prep work (no-op without `metrics` feature).
    #[inline]
    pub fn record_render_prep(&self, _tessellated_primitives: u64, _occlusion_culled: u64) {}

    /// Record one frame's effect work (no-op without `metrics` feature).
    #[inline]
    pub fn record_effect_work(&self, _copies: u64, _blur_passes: u64, _composites: u64) {}

    /// Record one frame's uniform bindings (no-op without `metrics` feature).
    #[inline]
    pub fn record_render_bindings(&self, _uniform_writes: u64, _bind_groups_created: u64) {}

    /// Count one shaped-text cache hit (no-op without `metrics` feature).
    #[inline]
    pub fn inc_text_cache_hit(&self) {}

    /// Count one shaped-text cache miss (no-op without `metrics` feature).
    #[inline]
    pub fn inc_text_cache_miss(&self) {}

    /// Count one shape request (no-op without `metrics` feature).
    #[inline]
    pub fn inc_shape_invocation(&self) {}

    /// Count one text-lock acquisition (no-op without `metrics` feature).
    #[inline]
    pub fn inc_text_lock_acquisition(&self) {}

    /// Increment glyph atlas hit count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_atlas_hit(&self) {}

    /// Increment glyph atlas miss count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_atlas_miss(&self) {}

    /// Record per-frame phase durations (no-op without `metrics` feature).
    #[inline]
    pub fn record_frame_phase_times(
        &self,
        _rebuild: Duration,
        _layout: Duration,
        _render: Duration,
        _total: Duration,
    ) {
    }

    /// Record a frame publication (no-op without `metrics`).
    #[inline]
    pub fn record_frame_publication(&self, _frame_id_advance: u64, _overwrote: bool) {}

    /// Record one returned present submission (no-op without `metrics`).
    #[inline]
    pub fn record_present_submission(
        &self,
        _publish_to_present_submission: Option<Duration>,
        _render_thread_present_submission: Option<Duration>,
    ) {
    }

    /// Record one dequeued snapshot that did not reach `Queue::present`
    /// (no-op without `metrics`): a surface failure, or (V1-D14) an
    /// empty-damage skip. Counting both here keeps every publication
    /// terminal.
    #[inline]
    pub fn record_present_submission_failure(&self) {}

    #[inline]
    pub(crate) fn inc_active_render_threads(&self) {}

    #[inline]
    pub(crate) fn dec_active_render_threads(&self) {}

    /// Record per-frame allocation deltas (no-op without `metrics` feature).
    #[inline]
    pub fn record_frame_allocs(&self, _delta: crate::alloc_counter::AllocSnapshot) {}

    /// Set active animation controllers (no-op without `metrics` feature).
    #[inline]
    pub fn set_active_controllers(&self, _count: u64) {}

    /// Increment animator tick count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_animator_tick(&self) {}

    /// Increment Tween::lerp sample count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_tween_sample(&self) {}

    /// Increment simulation evaluation count (no-op without `metrics` feature).
    #[inline]
    pub fn inc_simulation_eval(&self) {}
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// Global metrics collector instance.
///
/// This is used by various components to record metrics during frame processing.
/// Access via `metrics()` function.
#[cfg(feature = "metrics")]
static GLOBAL_METRICS: MetricsCollector = MetricsCollector::new_global();
#[cfg(not(feature = "metrics"))]
static GLOBAL_METRICS: MetricsCollector = MetricsCollector::new();

/// Get a reference to the global metrics collector.
#[inline]
pub fn metrics() -> &'static MetricsCollector {
    &GLOBAL_METRICS
}

/// Reset global UI-frame metrics (call at frame start).
///
/// Render-thread present-submission metrics remain cumulative for the process
/// collector lifetime; use [`collect_present_submission_metrics`] at interval
/// boundaries.
#[inline]
pub fn reset_metrics() {
    GLOBAL_METRICS.reset();
}

/// Collect current metrics into a FrameMetrics struct.
#[inline]
pub fn collect_metrics() -> FrameMetrics {
    GLOBAL_METRICS.collect()
}

/// Collect a coherent cumulative render-thread present-submission epoch.
///
/// This includes fixed histograms. Use it at interval boundaries rather than
/// high-frequency polling; [`collect_metrics`] exposes the lightweight scalar
/// summary.
#[inline]
pub fn collect_present_submission_metrics() -> super::latency_histogram::PresentSubmissionMetrics {
    GLOBAL_METRICS.collect_present_submission_metrics()
}

#[cfg(all(test, feature = "metrics"))]
mod present_submission_writer_tests {
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::thread;

    use super::{MetricsCollector, PresentSubmissionWriteGuard};

    #[test]
    #[should_panic(expected = "active render-thread metric overflow")]
    fn active_render_thread_gauge_never_wraps_to_false_zero() {
        let collector = MetricsCollector::new();
        collector
            .active_render_threads
            .store(u64::MAX, Ordering::Relaxed);
        collector.inc_active_render_threads();
    }

    #[test]
    fn full_latency_cursor_does_not_cross_the_writer_lock_sequence_window() {
        let collector = Arc::new(MetricsCollector::new());
        // Model the small acquisition/release interval where the writer lock is
        // held but the even sequence value has not changed yet (or has just
        // changed back). A full interval cursor must not treat that as quiescent.
        collector
            .present_submission_writer
            .store(true, Ordering::Release);
        let (tx, rx) = mpsc::channel();
        let reader = {
            let collector = Arc::clone(&collector);
            thread::spawn(move || {
                tx.send(collector.collect_present_submission_metrics())
                    .expect("reader alive");
            })
        };

        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(50))
                .is_err(),
            "cursor must wait until the writer lock is quiescent"
        );
        collector
            .present_submission_writer
            .store(false, Ordering::Release);
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("cursor resumes after writer unlock");
        reader.join().expect("latency cursor reader");
    }

    #[test]
    fn serialized_present_writer_reports_a_contended_acquisition() {
        let collector = Arc::new(MetricsCollector::new());
        let baseline = collector.collect_present_submission_metrics();
        let held = PresentSubmissionWriteGuard::acquire(
            &collector.present_submission_writer,
            &collector.present_submission_sequence,
            &collector.present_submission_writer_contentions,
        );
        let (contended_tx, contended_rx) = mpsc::channel();
        let contender = {
            let collector = Arc::clone(&collector);
            thread::spawn(move || {
                let _guard = PresentSubmissionWriteGuard::acquire_with_contention_hook(
                    &collector.present_submission_writer,
                    &collector.present_submission_sequence,
                    &collector.present_submission_writer_contentions,
                    || contended_tx.send(()).expect("contention observer alive"),
                );
            })
        };

        contended_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("contending writer observed the held lock");
        assert_eq!(
            collector
                .present_submission_writer_contentions
                .load(Ordering::Acquire),
            0,
            "contention must not publish before its odd-sequence critical section"
        );
        drop(held);
        contender.join().expect("contending present writer");

        assert_eq!(collector.collect().present_submission_writer_contentions, 1);
        let final_metrics = collector.collect_present_submission_metrics();
        assert_eq!(final_metrics.writer_contentions, 1);
        assert_eq!(
            final_metrics
                .checked_delta_since(&baseline)
                .expect("same-collector present-submission interval")
                .writer_contentions,
            1,
        );
    }
}
