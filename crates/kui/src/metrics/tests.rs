use super::*;
#[cfg(feature = "metrics")]
use std::time::Duration;
#[cfg(feature = "metrics")]
use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

#[test]
fn test_frame_metrics_default() {
    let metrics = FrameMetrics::new();
    assert_eq!(metrics.rebuild_count, 0);
    assert_eq!(metrics.layout_cache_hits, 0);
    assert_eq!(metrics.layout_cache_miss_reason_bits, 0);
    assert_eq!(metrics.memo_skips, 0);
    assert_eq!(metrics.dirty_mark_count, 0);
    assert_eq!(metrics.dirty_drain_count, 0);
    assert_eq!(metrics.dirty_drained_ids, 0);
    assert_eq!(metrics.dirty_path_hits, 0);
    assert_eq!(metrics.dirty_path_misses, 0);
    assert_eq!(metrics.dirty_path_rebuild_count, 0);
    assert_eq!(metrics.dirty_path_rebuild_entries, 0);
    assert_eq!(metrics.full_damage_count, 0);
    assert_eq!(metrics.full_damage_reason_bits, 0);
    assert_eq!(metrics.damage_rect_count, 0);
    assert_eq!(metrics.damage_coalesced_count, 0);
    assert_eq!(metrics.damage_sparse_area, 0);
    assert_eq!(metrics.damage_bounding_area, 0);
    assert_eq!(metrics.render_damage_scissor_count, 0);
    assert_eq!(metrics.spatial_rebuild_count, 0);
    assert_eq!(metrics.spatial_rebuild_entries, 0);
    assert_eq!(metrics.event_invalidation_bits, 0);
    assert_eq!(metrics.published_frame_count, 0);
    assert_eq!(metrics.published_frame_id_span, 0);
    assert_eq!(metrics.mailbox_overwrite_count, 0);
    assert_eq!(metrics.present_submission_count, 0);
    assert_eq!(metrics.present_submission_failure_count, 0);
    assert_eq!(metrics.publish_to_present_submission_sample_count, 0);
    assert_eq!(metrics.inflight_frame_count, 0);
    assert_eq!(
        metrics.publish_to_present_submission_total_time,
        std::time::Duration::ZERO
    );
    assert_eq!(
        metrics.publish_to_present_submission_max_time,
        std::time::Duration::ZERO
    );
    assert_eq!(
        metrics.render_thread_present_submission_total_time,
        std::time::Duration::ZERO
    );
    assert_eq!(
        metrics.render_thread_present_submission_max_time,
        std::time::Duration::ZERO
    );
}

#[test]
fn frame_metrics_stays_lightweight_and_does_not_embed_latency_histograms() {
    assert!(
        std::mem::size_of::<FrameMetrics>() < std::mem::size_of::<super::FrameLatencyHistogram>(),
        "the high-frequency FrameMetrics snapshot must not copy fixed histograms"
    );
}

#[test]
fn test_layout_cache_hit_rate() {
    let mut metrics = FrameMetrics::new();
    metrics.layout_cache_hits = 80;
    metrics.layout_cache_misses = 20;
    assert!((metrics.layout_cache_hit_rate() - 80.0).abs() < 0.001);
}

#[test]
fn test_layout_cache_hit_rate_zero() {
    let metrics = FrameMetrics::new();
    assert_eq!(metrics.layout_cache_hit_rate(), 100.0);
}

#[test]
fn test_memo_skip_rate() {
    let mut metrics = FrameMetrics::new();
    metrics.memo_skips = 9;
    metrics.memo_rebuilds = 1;
    assert!((metrics.memo_skip_rate() - 90.0).abs() < 0.001);
}

#[test]
#[cfg(feature = "metrics")]
fn test_metrics_collector_increment() {
    let collector = MetricsCollector::new();
    collector.inc_rebuild();
    collector.inc_rebuild();
    collector.inc_layout_cache_hit();
    collector.record_layout_cache_miss(LayoutCacheMissReason::Dirty);
    collector.inc_dirty_mark();
    collector.record_dirty_drain(3);
    collector.inc_dirty_path_hit();
    collector.inc_dirty_path_miss();
    collector.record_dirty_path_rebuild(7);
    collector.inc_full_damage(crate::damage::FullDamageReason::Layout);
    collector.record_damage_region(3, 2, 120, 180);
    collector.record_render_damage_scissors(4);
    collector.record_spatial_rebuild(11);
    collector.record_event_drain(10, 4, 6);
    collector.record_event_invalidation_bits(0b101);
    collector.record_render(7, 100, 150, 4096);
    collector.inc_render_draw_calls(5);
    collector.inc_render_draw_calls(2);
    collector.inc_text_cache_hit();
    collector.inc_text_cache_miss();
    collector.inc_atlas_hit();
    collector.inc_atlas_miss();

    let metrics = collector.collect();
    assert_eq!(metrics.rebuild_count, 2);
    assert_eq!(metrics.layout_cache_hits, 1);
    assert_eq!(metrics.layout_cache_misses, 1);
    assert!(
        LayoutCacheMissReasons {
            bits: metrics.layout_cache_miss_reason_bits,
        }
        .contains(LayoutCacheMissReason::Dirty)
    );
    assert_eq!(metrics.dirty_mark_count, 1);
    assert_eq!(metrics.dirty_drain_count, 1);
    assert_eq!(metrics.dirty_drained_ids, 3);
    assert_eq!(metrics.dirty_path_hits, 1);
    assert_eq!(metrics.dirty_path_misses, 1);
    assert_eq!(metrics.dirty_path_rebuild_count, 1);
    assert_eq!(metrics.dirty_path_rebuild_entries, 7);
    assert_eq!(metrics.full_damage_count, 1);
    assert!(
        metrics.full_damage_reason_bits
            & crate::damage::FullDamageReasons::one(crate::damage::FullDamageReason::Layout).bits()
            != 0
    );
    assert_eq!(metrics.damage_rect_count, 3);
    assert_eq!(metrics.damage_coalesced_count, 2);
    assert_eq!(metrics.damage_sparse_area, 120);
    assert_eq!(metrics.damage_bounding_area, 180);
    assert_eq!(metrics.render_damage_scissor_count, 4);
    assert_eq!(metrics.spatial_rebuild_count, 1);
    assert_eq!(metrics.spatial_rebuild_entries, 11);
    assert_eq!(metrics.event_input_count, 10);
    assert_eq!(metrics.event_output_count, 4);
    assert_eq!(metrics.event_coalesced_count, 6);
    assert_eq!(metrics.event_invalidation_bits, 0b101);
    assert_eq!(metrics.event_dropped_count, 0);
    assert_eq!(metrics.event_queue_depth, 0);
    assert_eq!(metrics.render_primitive_count, 7);
    assert_eq!(metrics.render_vertex_count, 100);
    assert_eq!(metrics.render_index_count, 150);
    assert_eq!(metrics.render_upload_bytes, 4096);
    assert_eq!(metrics.render_draw_calls, 7);
    assert_eq!(metrics.text_cache_hits, 1);
    assert_eq!(metrics.text_cache_misses, 1);
    assert_eq!(metrics.atlas_hits, 1);
    assert_eq!(metrics.atlas_misses, 1);
}

#[test]
#[cfg(feature = "metrics")]
fn per_reason_layout_cache_miss_counts_track_each_reason_separately() {
    let collector = MetricsCollector::new();
    collector.record_layout_cache_miss(LayoutCacheMissReason::Dirty);
    collector.record_layout_cache_miss(LayoutCacheMissReason::Dirty);
    collector.record_layout_cache_miss(LayoutCacheMissReason::ProposalChanged);

    let m = collector.collect();
    assert_eq!(m.layout_cache_misses, 3);
    assert_eq!(m.layout_cache_misses_for(LayoutCacheMissReason::Dirty), 2);
    assert_eq!(
        m.layout_cache_misses_for(LayoutCacheMissReason::ProposalChanged),
        1
    );
    assert_eq!(
        m.layout_cache_misses_for(LayoutCacheMissReason::VersionChanged),
        0
    );
}

#[test]
#[cfg(feature = "metrics")]
fn miss_with_multiple_reasons_increments_each() {
    let collector = MetricsCollector::new();
    let mut reasons = LayoutCacheMissReasons::EMPTY;
    reasons.insert(LayoutCacheMissReason::Dirty);
    reasons.insert(LayoutCacheMissReason::ProposalChanged);
    collector.record_layout_cache_miss_reasons(reasons);

    let m = collector.collect();
    // One miss event, but two reasons each get +1 count.
    assert_eq!(m.layout_cache_misses, 1);
    assert_eq!(m.layout_cache_misses_for(LayoutCacheMissReason::Dirty), 1);
    assert_eq!(
        m.layout_cache_misses_for(LayoutCacheMissReason::ProposalChanged),
        1
    );
}

#[test]
fn reason_index_is_unique_and_in_range() {
    let mut seen = [false; LayoutCacheMissReason::COUNT];
    for reason in LayoutCacheMissReason::all() {
        let idx = reason.index();
        assert!(idx < LayoutCacheMissReason::COUNT);
        assert!(!seen[idx], "duplicate index for {reason:?}");
        seen[idx] = true;
    }
    assert!(seen.iter().all(|&v| v));
}

#[test]
#[cfg(feature = "metrics")]
fn test_metrics_collector_reset() {
    let collector = MetricsCollector::new();
    collector.inc_rebuild();
    collector.record_layout_cache_miss_reasons({
        let mut reasons = LayoutCacheMissReasons::EMPTY;
        reasons.insert(LayoutCacheMissReason::ProposalChanged);
        reasons.insert(LayoutCacheMissReason::VersionChanged);
        reasons
    });
    collector.inc_memo_skip();
    collector.inc_dirty_mark();
    collector.record_dirty_drain(2);
    collector.inc_dirty_path_hit();
    collector.inc_dirty_path_miss();
    collector.record_dirty_path_rebuild(9);
    collector.inc_full_damage(crate::damage::FullDamageReason::Resize);
    collector.record_spatial_rebuild(5);
    collector.record_event_drain(2, 1, 1);
    collector.record_event_invalidation_bits(0b10);
    collector.inc_event_dropped();
    collector.record_event_queue_depth(3);
    collector.record_event_queue_depth(2);
    collector.record_render(1, 4, 6, 128);

    let metrics = collector.collect();
    assert!(
        LayoutCacheMissReasons {
            bits: metrics.layout_cache_miss_reason_bits,
        }
        .contains(LayoutCacheMissReason::ProposalChanged)
    );
    assert!(
        LayoutCacheMissReasons {
            bits: metrics.layout_cache_miss_reason_bits,
        }
        .contains(LayoutCacheMissReason::VersionChanged)
    );
    assert_eq!(metrics.event_dropped_count, 1);
    assert_eq!(metrics.event_queue_depth, 3);

    collector.reset();

    let metrics = collector.collect();
    assert_eq!(metrics.rebuild_count, 0);
    assert_eq!(metrics.layout_cache_miss_reason_bits, 0);
    assert_eq!(
        metrics.layout_cache_miss_reason_counts,
        [0u64; LayoutCacheMissReason::COUNT]
    );
    assert_eq!(metrics.memo_skips, 0);
    assert_eq!(metrics.dirty_mark_count, 0);
    assert_eq!(metrics.dirty_drain_count, 0);
    assert_eq!(metrics.dirty_path_hits, 0);
    assert_eq!(metrics.dirty_path_misses, 0);
    assert_eq!(metrics.dirty_path_rebuild_count, 0);
    assert_eq!(metrics.dirty_path_rebuild_entries, 0);
    assert_eq!(metrics.full_damage_count, 0);
    assert_eq!(metrics.full_damage_reason_bits, 0);
    assert_eq!(metrics.spatial_rebuild_count, 0);
    assert_eq!(metrics.event_input_count, 0);
    assert_eq!(metrics.event_invalidation_bits, 0);
    assert_eq!(metrics.render_vertex_count, 0);
}

#[test]
#[cfg(feature = "metrics")]
fn record_frame_allocs_stores_delta_and_resets_to_zero() {
    use crate::alloc_counter::AllocSnapshot;
    let collector = MetricsCollector::new();
    collector.record_frame_allocs(AllocSnapshot {
        allocs: 12,
        deallocs: 8,
        alloc_bytes: 4096,
        dealloc_bytes: 2048,
    });

    let snapshot = collector.collect();
    assert_eq!(snapshot.frame_alloc_count, 12);
    assert_eq!(snapshot.frame_dealloc_count, 8);
    assert_eq!(snapshot.frame_alloc_bytes, 4096);
    assert_eq!(snapshot.frame_dealloc_bytes, 2048);

    // Store-not-add semantics: a second call overwrites the first.
    collector.record_frame_allocs(AllocSnapshot {
        allocs: 3,
        deallocs: 1,
        alloc_bytes: 64,
        dealloc_bytes: 0,
    });
    let snapshot = collector.collect();
    assert_eq!(snapshot.frame_alloc_count, 3);
    assert_eq!(snapshot.frame_dealloc_count, 1);
    assert_eq!(snapshot.frame_alloc_bytes, 64);
    assert_eq!(snapshot.frame_dealloc_bytes, 0);

    collector.reset();
    let snapshot = collector.collect();
    assert_eq!(snapshot.frame_alloc_count, 0);
    assert_eq!(snapshot.frame_dealloc_count, 0);
    assert_eq!(snapshot.frame_alloc_bytes, 0);
    assert_eq!(snapshot.frame_dealloc_bytes, 0);
}

#[test]
#[cfg(feature = "metrics")]
fn record_frame_phase_times_surfaces_durations_through_collect() {
    let collector = MetricsCollector::new();
    collector.record_frame_phase_times(
        Duration::from_micros(500),
        Duration::from_micros(750),
        Duration::from_millis(2),
        Duration::from_millis(3),
    );

    let snapshot = collector.collect();
    assert_eq!(snapshot.rebuild_time, Duration::from_micros(500));
    assert_eq!(snapshot.layout_time, Duration::from_micros(750));
    assert_eq!(snapshot.render_time, Duration::from_millis(2));
    assert_eq!(snapshot.total_time, Duration::from_millis(3));

    collector.reset();
    let snapshot = collector.collect();
    assert_eq!(snapshot.rebuild_time, Duration::ZERO);
    assert_eq!(snapshot.layout_time, Duration::ZERO);
    assert_eq!(snapshot.render_time, Duration::ZERO);
    assert_eq!(snapshot.total_time, Duration::ZERO);
}

#[test]
#[cfg(feature = "metrics")]
fn present_submission_latency_accumulates_count_total_and_max() {
    let collector = MetricsCollector::new();
    collector.record_frame_publication(1, false);
    collector.record_present_submission(
        Some(Duration::from_millis(10)),
        Some(Duration::from_millis(4)),
    );
    collector.record_frame_publication(1, false);
    collector.record_present_submission(
        Some(Duration::from_millis(25)),
        Some(Duration::from_millis(7)),
    );

    let snapshot = collector.collect();
    assert_eq!(snapshot.publish_to_present_submission_sample_count, 2);
    assert_eq!(snapshot.published_frame_count, 2);
    assert_eq!(snapshot.present_submission_count, 2);
    assert_eq!(snapshot.inflight_frame_count, 0);
    assert_eq!(
        snapshot.publish_to_present_submission_total_time,
        Duration::from_millis(35)
    );
    assert_eq!(
        snapshot.publish_to_present_submission_max_time,
        Duration::from_millis(25)
    );
    assert_eq!(
        snapshot.render_thread_present_submission_total_time,
        Duration::from_millis(11)
    );
    assert_eq!(
        snapshot.render_thread_present_submission_max_time,
        Duration::from_millis(7)
    );

    collector.reset();
    let after_ui_frame_reset = collector.collect();
    assert_eq!(
        after_ui_frame_reset.publish_to_present_submission_sample_count,
        2
    );
    assert_eq!(
        after_ui_frame_reset.publish_to_present_submission_total_time,
        Duration::from_millis(35)
    );
    assert_eq!(
        after_ui_frame_reset.publish_to_present_submission_max_time,
        Duration::from_millis(25)
    );
    assert_eq!(
        after_ui_frame_reset.render_thread_present_submission_total_time,
        Duration::from_millis(11)
    );
    assert_eq!(
        after_ui_frame_reset.render_thread_present_submission_max_time,
        Duration::from_millis(7)
    );
    let full = collector.collect_present_submission_metrics();
    assert_eq!(
        full.publish_to_present_submission_histogram.sample_count(),
        2
    );
    assert_eq!(
        full.render_thread_present_submission_histogram
            .sample_count(),
        2
    );
}

#[test]
#[cfg(feature = "metrics")]
fn present_submission_epoch_reconciles_independent_publication_and_terminal_outcomes() {
    let collector = MetricsCollector::new();
    let baseline = collector.collect_present_submission_metrics();

    collector.record_frame_publication(1, false);
    collector.record_frame_publication(2, true);
    collector.record_present_submission(
        Some(Duration::from_millis(9)),
        Some(Duration::from_millis(3)),
    );
    collector.record_frame_publication(1, false);
    collector.record_present_submission_failure();

    let final_metrics = collector.collect_present_submission_metrics();
    let interval = final_metrics
        .checked_delta_since(&baseline)
        .expect("one coherent publication-to-terminal interval");

    assert_eq!(interval.published_frame_count, 3);
    assert_eq!(interval.published_frame_id_span, 4);
    assert_eq!(interval.mailbox_overwrite_count, 1);
    assert_eq!(interval.present_submission_count, 1);
    assert_eq!(interval.present_submission_failure_count, 1);
    assert_eq!(interval.publish_to_present_submission_sample_count, 1);
    assert_eq!(interval.starting_inflight_frame_count, 0);
    assert_eq!(interval.ending_inflight_frame_count, 0);
    assert_eq!(
        interval
            .publish_to_present_submission_histogram
            .sample_count(),
        interval.publish_to_present_submission_sample_count,
    );
}

#[test]
#[cfg(feature = "metrics")]
fn missing_timestamp_is_visible_as_submission_without_latency_sample() {
    let collector = MetricsCollector::new();
    let baseline = collector.collect_present_submission_metrics();
    collector.record_frame_publication(1, false);
    collector.record_present_submission(None, None);

    let interval = collector
        .collect_present_submission_metrics()
        .checked_delta_since(&baseline)
        .expect("terminal accounting remains coherent without a latency stamp");

    assert_eq!(interval.present_submission_count, 1);
    assert_eq!(interval.publish_to_present_submission_sample_count, 0);
    assert_eq!(
        interval
            .publish_to_present_submission_histogram
            .sample_count(),
        0,
    );
}

#[test]
#[cfg(feature = "metrics")]
fn active_render_thread_lifetime_is_visible_and_not_cleared_by_frame_reset() {
    let collector = MetricsCollector::new();
    assert_eq!(
        collector
            .collect_present_submission_metrics()
            .active_render_threads,
        0
    );

    collector.inc_active_render_threads();
    assert_eq!(
        collector
            .collect_present_submission_metrics()
            .active_render_threads,
        1
    );
    collector.reset();
    assert_eq!(
        collector
            .collect_present_submission_metrics()
            .active_render_threads,
        1,
        "a UI-frame reset must not hide a live render thread"
    );

    collector.dec_active_render_threads();
    assert_eq!(
        collector
            .collect_present_submission_metrics()
            .active_render_threads,
        0
    );
}

#[test]
#[cfg(feature = "metrics")]
fn present_submission_delta_rejects_snapshots_from_distinct_collectors() {
    let left = MetricsCollector::new();
    let right = MetricsCollector::new();
    left.record_frame_publication(1, false);
    left.record_present_submission(
        Some(Duration::from_millis(10)),
        Some(Duration::from_millis(4)),
    );
    right.record_frame_publication(1, false);
    right.record_present_submission(
        Some(Duration::from_millis(10)),
        Some(Duration::from_millis(4)),
    );

    let left_snapshot = left.collect_present_submission_metrics();
    let right_snapshot = right.collect_present_submission_metrics();

    assert!(
        right_snapshot.checked_delta_since(&left_snapshot).is_none(),
        "numeric monotonicity cannot prove that cursors share a collector epoch"
    );
}

#[test]
#[cfg(feature = "metrics")]
fn concurrent_present_writers_resets_and_reads_keep_coherent_lifetime_tuple() {
    const WRITERS: usize = 4;
    const SAMPLES_PER_WRITER: usize = 500;
    let collector = Arc::new(MetricsCollector::new());
    let start = Arc::new(Barrier::new(WRITERS + 2));
    let completed = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::new();

    for _ in 0..WRITERS {
        let collector = Arc::clone(&collector);
        let start = Arc::clone(&start);
        let completed = Arc::clone(&completed);
        handles.push(thread::spawn(move || {
            start.wait();
            for _ in 0..SAMPLES_PER_WRITER {
                collector.record_frame_publication(1, false);
                collector.record_present_submission(
                    Some(Duration::from_micros(10)),
                    Some(Duration::from_micros(4)),
                );
            }
            completed.fetch_add(1, Ordering::Release);
        }));
    }

    let reset_collector = Arc::clone(&collector);
    let reset_start = Arc::clone(&start);
    let reset_completed = Arc::clone(&completed);
    let resetter = thread::spawn(move || {
        reset_start.wait();
        while reset_completed.load(Ordering::Acquire) != WRITERS {
            reset_collector.reset();
            std::hint::spin_loop();
        }
    });

    start.wait();
    while completed.load(Ordering::Acquire) != WRITERS {
        let snapshot = collector.collect();
        let count = snapshot.publish_to_present_submission_sample_count;
        assert_eq!(
            snapshot.publish_to_present_submission_total_time,
            Duration::from_micros(count.saturating_mul(10))
        );
        assert_eq!(
            snapshot.render_thread_present_submission_total_time,
            Duration::from_micros(count.saturating_mul(4))
        );
        if count != 0 {
            assert_eq!(
                snapshot.publish_to_present_submission_max_time,
                Duration::from_micros(10)
            );
            assert_eq!(
                snapshot.render_thread_present_submission_max_time,
                Duration::from_micros(4)
            );
        }

        let full = collector.collect_present_submission_metrics();
        let full_count = full.publish_to_present_submission_sample_count;
        assert_eq!(
            full.publish_to_present_submission_histogram.sample_count(),
            full_count
        );
        assert_eq!(
            full.render_thread_present_submission_histogram
                .sample_count(),
            full_count
        );
        assert_eq!(
            full.publish_to_present_submission_total_time,
            Duration::from_micros(full_count.saturating_mul(10))
        );
        assert_eq!(
            full.render_thread_present_submission_total_time,
            Duration::from_micros(full_count.saturating_mul(4))
        );
    }

    for handle in handles {
        handle.join().expect("present writer");
    }
    resetter.join().expect("metrics resetter");
    let final_snapshot = collector.collect_present_submission_metrics();
    let expected = (WRITERS * SAMPLES_PER_WRITER) as u64;
    assert_eq!(
        final_snapshot.publish_to_present_submission_sample_count,
        expected
    );
    assert_eq!(final_snapshot.published_frame_count, expected);
    assert_eq!(final_snapshot.present_submission_count, expected);
    assert_eq!(final_snapshot.inflight_frame_count, 0);
    assert_eq!(
        final_snapshot
            .publish_to_present_submission_histogram
            .sample_count(),
        expected
    );
    assert_eq!(
        final_snapshot
            .render_thread_present_submission_histogram
            .sample_count(),
        expected
    );
}

#[test]
#[cfg(feature = "metrics")]
fn present_submission_record_and_collect_are_allocation_free_after_warmup() {
    let collector = MetricsCollector::new();
    collector.record_frame_publication(1, false);
    collector.record_present_submission(
        Some(Duration::from_micros(10)),
        Some(Duration::from_micros(4)),
    );
    std::hint::black_box(collector.collect());
    std::hint::black_box(collector.collect_present_submission_metrics());

    let before = crate::alloc_counter::thread_snapshot();
    for _ in 0..256 {
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_micros(10)),
            Some(Duration::from_micros(4)),
        );
    }
    std::hint::black_box(collector.collect());
    std::hint::black_box(collector.collect_present_submission_metrics());
    let delta = crate::alloc_counter::thread_snapshot().delta_since(before);

    assert_eq!(delta.allocs, 0, "present metrics must not allocate");
    assert_eq!(delta.deallocs, 0, "present metrics must not deallocate");
}

#[test]
#[cfg(feature = "metrics")]
fn test_global_metrics() {
    reset_metrics();
    metrics().inc_rebuild();
    let m = collect_metrics();
    assert_eq!(m.rebuild_count, 1);
}

#[test]
#[cfg(not(feature = "metrics"))]
fn test_metrics_noop_without_feature() {
    // Verify no-op behavior compiles and runs
    assert_eq!(
        std::mem::size_of::<MetricsCollector>(),
        0,
        "the disabled collector must remain a zero-sized type",
    );
    let collector = MetricsCollector::new();
    collector.inc_rebuild();
    collector.inc_dirty_mark();
    collector.record_dirty_drain(2);
    collector.inc_full_damage(crate::damage::FullDamageReason::Resize);
    collector.record_spatial_rebuild(5);
    collector.record_frame_publication(1, false);
    collector.record_present_submission(
        Some(std::time::Duration::from_millis(5)),
        Some(std::time::Duration::from_millis(2)),
    );
    collector.reset();
    let metrics = collector.collect();
    assert_eq!(metrics.rebuild_count, 0); // Always zero without feature
    assert_eq!(metrics.dirty_mark_count, 0);
    assert_eq!(metrics.dirty_drain_count, 0);
    assert_eq!(metrics.full_damage_count, 0);
    assert_eq!(metrics.full_damage_reason_bits, 0);
    assert_eq!(metrics.spatial_rebuild_count, 0);
    assert_eq!(metrics.publish_to_present_submission_sample_count, 0);
    assert_eq!(metrics.present_submission_writer_contentions, 0);
    assert_eq!(
        metrics.publish_to_present_submission_total_time,
        std::time::Duration::ZERO
    );
}

#[test]
#[cfg(feature = "metrics")]
fn text_counters_are_collected_and_reset() {
    let collector = MetricsCollector::new();
    collector.inc_shape_invocation();
    collector.inc_shape_invocation();
    collector.inc_text_lock_acquisition();

    assert_eq!(
        collector.collect().text,
        crate::text::TextCounters {
            shape_invocations: 2,
            text_lock_acquisitions: 1,
        }
    );
    collector.reset();
    assert_eq!(
        collector.collect().text,
        crate::text::TextCounters::default()
    );
}

#[test]
#[cfg(feature = "metrics")]
fn record_render_prep_accumulates_until_reset() {
    let collector = MetricsCollector::new();
    collector.record_render_prep(13, 5);
    collector.record_render_prep(1, 0);

    let metrics = collector.collect();
    assert_eq!(metrics.render_tessellated_primitives, 14);
    assert_eq!(metrics.render_occlusion_culled, 5);
    collector.reset();
    let metrics = collector.collect();
    assert_eq!(metrics.render_tessellated_primitives, 0);
    assert_eq!(metrics.render_occlusion_culled, 0);
}

#[test]
#[cfg(feature = "metrics")]
fn record_effect_work_accumulates_until_reset() {
    let collector = MetricsCollector::new();
    collector.record_effect_work(3, 6, 3);
    collector.record_effect_work(1, 2, 4);

    let metrics = collector.collect();
    assert_eq!(metrics.render_effect_copies, 4);
    assert_eq!(metrics.render_effect_blur_passes, 8);
    assert_eq!(metrics.render_effect_composites, 7);
    collector.reset();
    let metrics = collector.collect();
    assert_eq!(metrics.render_effect_copies, 0);
    assert_eq!(metrics.render_effect_blur_passes, 0);
    assert_eq!(metrics.render_effect_composites, 0);
}

#[test]
#[cfg(feature = "metrics")]
fn record_render_bindings_accumulates_until_reset() {
    let collector = MetricsCollector::new();
    collector.record_render_bindings(5, 3);
    collector.record_render_bindings(1, 0);

    let metrics = collector.collect();
    assert_eq!(metrics.render_uniform_writes, 6);
    assert_eq!(metrics.render_bind_groups_created, 3);
    collector.reset();
    let metrics = collector.collect();
    assert_eq!(metrics.render_uniform_writes, 0);
    assert_eq!(metrics.render_bind_groups_created, 0);
}

/// `App::new` stamps the process start on the host's global startup
/// timeline.
#[test]
fn the_app_stamps_process_start_on_the_global_timeline() {
    use crate::metrics::startup::{StartupStage, StartupTimeline};
    let _app = crate::App::new();
    assert!(
        StartupTimeline::global()
            .elapsed(StartupStage::ProcessStart)
            .is_some()
    );
    assert!(std::ptr::eq(
        StartupTimeline::global(),
        StartupTimeline::global()
    ));
}
