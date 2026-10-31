//! Per-frame metric snapshot returned by [`MetricsCollector::collect`].

use std::time::Duration;

use super::reasons::LayoutCacheMissReason;

/// Per-frame performance metrics.
///
/// Tracks rebuild, layout, and render statistics for a single frame. The
/// render-thread present-submission summary is the exception: it is cumulative
/// for the collector lifetime so asynchronous submissions cannot race independent
/// UI-frame resets.
#[derive(Debug, Clone, Default)]
pub struct FrameMetrics {
    /// Number of elements that were rebuilt this frame.
    pub rebuild_count: u64,
    /// Number of layout cache hits (proposal matched, used cached size).
    pub layout_cache_hits: u64,
    /// Number of layout cache misses (had to recompute).
    pub layout_cache_misses: u64,
    /// Bitset of layout cache miss reasons observed this frame.
    pub layout_cache_miss_reason_bits: u64,
    /// Per-reason layout cache miss counts indexed by
    /// [`LayoutCacheMissReason::index`].
    ///
    /// Sum may exceed `layout_cache_misses` when a single miss attributes to
    /// multiple reasons (e.g. `Dirty` + `ProposalChanged` simultaneously).
    /// This array tells you *which* reason dominates a frame, where the
    /// bitset only tells you *which* were observed at least once.
    pub layout_cache_miss_reason_counts: [u64; LayoutCacheMissReason::COUNT],
    /// Number of memo skips (view unchanged, skipped rebuild).
    pub memo_skips: u64,
    /// Number of memo rebuilds (view changed, had to rebuild).
    pub memo_rebuilds: u64,
    /// Number of ForEach child reuses (existing element updated).
    pub foreach_reuses: u64,
    /// Number of ForEach child creates (new element built).
    pub foreach_creates: u64,
    /// Number of dirty subtrees skipped entirely.
    pub dirty_skips: u64,
    /// Number of dirty element marks recorded before reconciliation.
    pub dirty_mark_count: u64,
    /// Number of dirty-registry drain passes.
    pub dirty_drain_count: u64,
    /// Number of dirty element IDs drained for reconciliation.
    pub dirty_drained_ids: u64,
    /// Number of dirty IDs resolved through the element path index.
    pub dirty_path_hits: u64,
    /// Number of dirty IDs that required tree-walk fallback.
    pub dirty_path_misses: u64,
    /// Number of dirty-path index rebuilds.
    pub dirty_path_rebuild_count: u64,
    /// Number of element-id entries loaded into the dirty-path index.
    pub dirty_path_rebuild_entries: u64,
    /// Number of full-viewport damage marks.
    pub full_damage_count: u64,
    /// Bitset of full-damage reasons observed this frame.
    pub full_damage_reason_bits: u64,
    /// Number of logical damage rectangles submitted this frame.
    pub damage_rect_count: u64,
    /// Number of damage rectangles coalesced by the accumulator.
    pub damage_coalesced_count: u64,
    /// Sparse damage area in logical pixels after coalescing.
    pub damage_sparse_area: u64,
    /// Bounding damage area in logical pixels after coalescing.
    pub damage_bounding_area: u64,
    /// Number of final renderer damage scissors applied this frame.
    pub render_damage_scissor_count: u64,
    /// Number of spatial-index rebuilds.
    pub spatial_rebuild_count: u64,
    /// Number of spatial entries bulk-loaded into the index.
    pub spatial_rebuild_entries: u64,
    /// Number of raw window events drained this frame.
    pub event_input_count: u64,
    /// Number of window events processed after coalescing.
    pub event_output_count: u64,
    /// Number of replaceable window events coalesced away.
    pub event_coalesced_count: u64,
    /// Bitset of framework invalidation kinds requested by event handlers.
    pub event_invalidation_bits: u64,
    /// Number of events dropped before reaching the window task.
    pub event_dropped_count: u64,
    /// Maximum observed bounded event queue depth for the frame.
    pub event_queue_depth: u64,
    /// Number of top-level render primitives submitted.
    pub render_primitive_count: u64,
    /// Number of vertices uploaded for rendering.
    pub render_vertex_count: u64,
    /// Number of indices uploaded for rendering.
    pub render_index_count: u64,
    /// Bytes uploaded to GPU buffers for rendering.
    pub render_upload_bytes: u64,
    /// Number of GPU draw calls (`draw_indexed` + `draw`) issued this
    /// frame across the unified main pass(es) and all composite
    /// dispatches (blur, static graphic, shader paint/effect, raster
    /// cache, backdrop blur).
    ///
    /// Tracks the effectiveness of `DrawBatch::push`'s contiguous
    /// coalescer (`crates/kui/src/render/gpu/unified/support.rs`):
    /// adjacent same-`(pipeline, scissor)` batches with contiguous
    /// index ranges merge into one draw call. Fewer draws at the same
    /// primitive count means less per-call wgpu queue work. See Phase
    /// 4 of the sub-ms frame budget plan.
    ///
    /// For workloads with genuine pipeline alternation (e.g. candle
    /// wick `LineAA` → body `Unified` → wick `LineAA` → ...), the
    /// per-batch coalescer cannot merge across the alternation without
    /// breaking painter's-algorithm correctness — the metric will
    /// approach 1 draw per primitive in those cases.
    pub render_draw_calls: u64,
    /// Primitives the unified renderer handed to its tessellator this
    /// frame, whether or not they emitted geometry
    /// ([`RenderWorkCounts::tessellated_primitives`](crate::render::RenderWorkCounts::tessellated_primitives)).
    pub render_tessellated_primitives: u64,
    /// Top-level primitives the unified renderer's occlusion pass dropped
    /// this frame
    /// ([`RenderWorkCounts::occlusion_culled`](crate::render::RenderWorkCounts::occlusion_culled)).
    pub render_occlusion_culled: u64,
    /// Effect source fills the unified renderer ran this frame
    /// ([`RenderWorkCounts::effect_copies`](crate::render::RenderWorkCounts::effect_copies)).
    pub render_effect_copies: u64,
    /// Separable blur passes the unified renderer ran this frame
    /// ([`RenderWorkCounts::effect_blur_passes`](crate::render::RenderWorkCounts::effect_blur_passes)).
    pub render_effect_blur_passes: u64,
    /// Effect composite draws the unified renderer issued this frame
    /// ([`RenderWorkCounts::effect_composites`](crate::render::RenderWorkCounts::effect_composites)).
    pub render_effect_composites: u64,
    /// Uniform buffer writes the unified renderer made this frame
    /// ([`RenderWorkCounts::uniform_writes`](crate::render::RenderWorkCounts::uniform_writes)).
    pub render_uniform_writes: u64,
    /// Bind groups the unified renderer made this frame
    /// ([`RenderWorkCounts::bind_groups_created`](crate::render::RenderWorkCounts::bind_groups_created)).
    pub render_bind_groups_created: u64,
    /// Shaped-text cache hits: every lookup (layout, damage, atlas
    /// preparation, tessellation) that found a shape.
    pub text_cache_hits: u64,
    /// Shaped-text cache misses: every lookup that shaped.
    pub text_cache_misses: u64,
    /// Text work this frame: shape requests and text-lock acquisitions
    /// (see [`crate::text::TextCounters`]). Zero without `metrics`.
    pub text: crate::text::TextCounters,
    /// Glyph atlas hits.
    pub atlas_hits: u64,
    /// Glyph atlas misses.
    pub atlas_misses: u64,
    /// Number of allocations recorded by the [`alloc_counter`] wrapper
    /// during this frame.
    ///
    /// Zero whenever the wrapping global allocator is not installed (the
    /// default for shipping builds). See
    /// [`crate::alloc_counter`] for how to wire it up.
    pub frame_alloc_count: u64,
    /// Number of deallocations recorded by the [`alloc_counter`] wrapper
    /// during this frame.
    pub frame_dealloc_count: u64,
    /// Sum of bytes allocated during this frame.
    pub frame_alloc_bytes: u64,
    /// Sum of bytes deallocated during this frame.
    pub frame_dealloc_bytes: u64,
    /// Time spent in rebuild phase.
    pub rebuild_time: Duration,
    /// Time spent in layout phase.
    pub layout_time: Duration,
    /// Time spent in render phase.
    pub render_time: Duration,
    /// Total frame time.
    pub total_time: Duration,
    /// Cumulative snapshots published into render mailboxes.
    pub published_frame_count: u64,
    /// Cumulative sum of per-mailbox forward frame-id advances.
    pub published_frame_id_span: u64,
    /// Cumulative snapshots displaced by latest-wins mailbox overwrite.
    pub mailbox_overwrite_count: u64,
    /// Cumulative snapshots for which [`wgpu::Queue::present`] returned after
    /// scheduling the acquired surface texture.
    ///
    /// WGPU exposes no portable display-completion feedback. This does not
    /// mean the frame reached the compositor, scan-out, or photons.
    pub present_submission_count: u64,
    /// Cumulative dequeued snapshots that did not reach `Queue::present`:
    /// surface failures, (V1-D14) empty-damage skips and (A9) checked
    /// frames a newer publication replaced after the acquire.
    pub present_submission_failure_count: u64,
    /// Present submissions carrying valid monotonic latency samples.
    pub publish_to_present_submission_sample_count: u64,
    /// Sum of producer publish → `Queue::present` return latency across
    /// `publish_to_present_submission_sample_count` samples.
    pub publish_to_present_submission_total_time: Duration,
    /// Largest producer publish → `Queue::present` return latency observed.
    pub publish_to_present_submission_max_time: Duration,
    /// Sum of render-thread dequeue → `Queue::present` return time across the
    /// same sampled submissions. The dequeue is the thread's wake for the
    /// slot, before its acquire. On a frame taken in place of the one it
    /// woke for, that wake precedes the frame's publish, so this time
    /// exceeds that frame's publish → present latency.
    pub render_thread_present_submission_total_time: Duration,
    /// Largest render-thread dequeue → `Queue::present` return time observed.
    pub render_thread_present_submission_max_time: Duration,
    /// Published snapshots that do not yet have a terminal submission,
    /// overwrite, or submission-failure outcome.
    pub inflight_frame_count: u64,
    /// `true` once the collector-lifetime submission epoch can no longer
    /// represent exact interval deltas because a counter or bucket saturated.
    pub present_submission_saturated: bool,
    /// Number of submission-metric writers that found another writer inside
    /// the collector's serialized critical section.
    ///
    /// This cumulative diagnostic makes multi-window contention observable;
    /// This is an integrity diagnostic, not a latency population.
    pub present_submission_writer_contentions: u64,
    /// Render loops currently alive across all windows in this process.
    ///
    /// This collector-lifetime gauge reaches zero only after each render
    /// mailbox has drained and its loop has exited. It is not cleared by a
    /// UI-frame metrics reset.
    pub active_render_threads: u64,
    /// Number of frame registrations active in this frame's
    /// `SchedulerBinding::fire` pass, animation controllers among them. Set
    /// (not incremented) so the value reflects the steady-state population,
    /// not a cumulative count.
    pub active_controllers: u64,
    /// Number of registration closures `FrameRegistry::fire` ran this
    /// frame. A registration runs at most once per frame, and not at all
    /// while it is paused, waits for a deadline, or is held or rate-capped
    /// by the activity policy.
    pub animator_ticks_fired: u64,
    /// Number of `Tween<T>::lerp` evaluations this frame. Each
    /// `TweenSimulation` sample produces one lerp; a controller running
    /// a Tween of size N values samples N times per frame.
    pub tween_samples: u64,
    /// Number of simulation evaluations this frame across all
    /// simulation kinds (`TweenSimulation::x`, `SpringSimulation::x`,
    /// `FrictionSimulation::x`, `KeyframeSimulation::x`). One increment
    /// per `tick_controller` call.
    pub simulation_evals: u64,
}

impl FrameMetrics {
    /// Create new zeroed metrics.
    pub fn new() -> Self {
        Self::default()
    }

    /// Look up the count for a specific layout cache miss reason.
    #[inline]
    #[must_use]
    pub const fn layout_cache_misses_for(&self, reason: LayoutCacheMissReason) -> u64 {
        self.layout_cache_miss_reason_counts[reason.index()]
    }

    /// Get layout cache hit rate as a percentage (0.0 - 100.0).
    pub fn layout_cache_hit_rate(&self) -> f64 {
        let total = self.layout_cache_hits + self.layout_cache_misses;
        if total == 0 {
            return 100.0;
        }
        (self.layout_cache_hits as f64 / total as f64) * 100.0
    }

    /// Get memo skip rate as a percentage (0.0 - 100.0).
    pub fn memo_skip_rate(&self) -> f64 {
        let total = self.memo_skips + self.memo_rebuilds;
        if total == 0 {
            return 100.0;
        }
        (self.memo_skips as f64 / total as f64) * 100.0
    }
}
