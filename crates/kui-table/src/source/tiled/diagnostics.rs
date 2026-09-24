use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TiledSourceDiagnostics {
    pub cache_hits: u64,
    pub cache_misses: u64,
    pub stale_hits: u64,
    pub evictions: u64,
    /// Current-cache quota usage: declared payload bytes plus framework
    /// resolved-index authorization. This is not allocator RSS. Generic
    /// map/key heap is bounded separately, and older immutable snapshots may
    /// retain evicted payload Arcs outside this value until they are dropped.
    pub current_accounted_bytes: usize,
    /// Sum of loader-declared deep retained payload bytes in the current cache.
    /// Older immutable snapshots are intentionally excluded.
    pub current_declared_payload_bytes: usize,
    /// Framework authorization for current resolved indexes plus their private
    /// rebuild/candidate copy. Generic map/key allocator overhead is excluded.
    pub current_framework_structural_bytes: usize,
    pub current_tiles: usize,
    pub desired_tiles: usize,
    pub pinned_tiles: usize,
    pub request_starts: u64,
    pub tiles_requested: u64,
    pub deduplicated_requests: u64,
    pub coalesced_requests: u64,
    pub mailbox_coalesces: u64,
    pub queued_high_water: usize,
    pub planning_yields: u64,
    pub planning_projection_visits: u64,
    pub planning_commit_steps: u64,
    pub budget_index_steps: u64,
    pub manual_retry_steps: u64,
    pub admission_steps: u64,
    pub retired_queue_steps: u64,
    pub queued_drain_steps: u64,
    pub batch_start_steps: u64,
    pub completion_steps: u64,
    pub completion_yields: u64,
    pub completion_validation_visits: u64,
    pub budget_rejections: u64,
    pub terminal_failures: u64,
    pub canceled_requests: u64,
    pub retries: u64,
    pub in_flight: usize,
    pub in_flight_high_water: usize,
}

#[derive(Default)]
pub(super) struct AtomicTiledSourceDiagnostics {
    pub(super) cache_hits: AtomicU64,
    pub(super) cache_misses: AtomicU64,
    pub(super) stale_hits: AtomicU64,
    pub(super) evictions: AtomicU64,
    pub(super) current_accounted_bytes: AtomicUsize,
    pub(super) current_declared_payload_bytes: AtomicUsize,
    pub(super) current_framework_structural_bytes: AtomicUsize,
    pub(super) current_tiles: AtomicUsize,
    pub(super) desired_tiles: AtomicUsize,
    pub(super) pinned_tiles: AtomicUsize,
    pub(super) request_starts: AtomicU64,
    pub(super) tiles_requested: AtomicU64,
    pub(super) deduplicated_requests: AtomicU64,
    pub(super) coalesced_requests: AtomicU64,
    pub(super) mailbox_coalesces: AtomicU64,
    pub(super) queued_high_water: AtomicUsize,
    pub(super) planning_yields: AtomicU64,
    pub(super) planning_projection_visits: Arc<AtomicU64>,
    pub(super) planning_commit_steps: AtomicU64,
    pub(super) budget_index_steps: AtomicU64,
    pub(super) manual_retry_steps: AtomicU64,
    pub(super) admission_steps: AtomicU64,
    pub(super) retired_queue_steps: AtomicU64,
    pub(super) queued_drain_steps: AtomicU64,
    pub(super) batch_start_steps: AtomicU64,
    pub(super) completion_steps: AtomicU64,
    pub(super) completion_yields: AtomicU64,
    pub(super) completion_validation_visits: AtomicU64,
    pub(super) budget_rejections: AtomicU64,
    pub(super) terminal_failures: AtomicU64,
    pub(super) canceled_requests: AtomicU64,
    pub(super) retries: AtomicU64,
    pub(super) in_flight: AtomicUsize,
    pub(super) in_flight_high_water: AtomicUsize,
    #[cfg(feature = "test-introspection")]
    pub(super) stale_reuse_probes: AtomicU64,
    #[cfg(feature = "test-introspection")]
    pub(super) stale_reuse_origins: AtomicUsize,
    #[cfg(feature = "test-introspection")]
    pub(super) blocked_relay_reserves: AtomicU64,
    #[cfg(feature = "test-introspection")]
    pub(super) relayed_demand_epoch: AtomicU64,
    #[cfg(feature = "test-introspection")]
    pub(super) completion_send_waiters: AtomicUsize,
    #[cfg(feature = "test-introspection")]
    pub(super) active_mutation_steps: AtomicU64,
}

impl AtomicTiledSourceDiagnostics {
    pub(super) fn snapshot(&self) -> TiledSourceDiagnostics {
        TiledSourceDiagnostics {
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            cache_misses: self.cache_misses.load(Ordering::Relaxed),
            stale_hits: self.stale_hits.load(Ordering::Relaxed),
            evictions: self.evictions.load(Ordering::Relaxed),
            current_accounted_bytes: self.current_accounted_bytes.load(Ordering::Relaxed),
            current_declared_payload_bytes: self
                .current_declared_payload_bytes
                .load(Ordering::Relaxed),
            current_framework_structural_bytes: self
                .current_framework_structural_bytes
                .load(Ordering::Relaxed),
            current_tiles: self.current_tiles.load(Ordering::Relaxed),
            desired_tiles: self.desired_tiles.load(Ordering::Relaxed),
            pinned_tiles: self.pinned_tiles.load(Ordering::Relaxed),
            request_starts: self.request_starts.load(Ordering::Relaxed),
            tiles_requested: self.tiles_requested.load(Ordering::Relaxed),
            deduplicated_requests: self.deduplicated_requests.load(Ordering::Relaxed),
            coalesced_requests: self.coalesced_requests.load(Ordering::Relaxed),
            mailbox_coalesces: self.mailbox_coalesces.load(Ordering::Relaxed),
            queued_high_water: self.queued_high_water.load(Ordering::Relaxed),
            planning_yields: self.planning_yields.load(Ordering::Relaxed),
            planning_projection_visits: self.planning_projection_visits.load(Ordering::Relaxed),
            planning_commit_steps: self.planning_commit_steps.load(Ordering::Relaxed),
            budget_index_steps: self.budget_index_steps.load(Ordering::Relaxed),
            manual_retry_steps: self.manual_retry_steps.load(Ordering::Relaxed),
            admission_steps: self.admission_steps.load(Ordering::Relaxed),
            retired_queue_steps: self.retired_queue_steps.load(Ordering::Relaxed),
            queued_drain_steps: self.queued_drain_steps.load(Ordering::Relaxed),
            batch_start_steps: self.batch_start_steps.load(Ordering::Relaxed),
            completion_steps: self.completion_steps.load(Ordering::Relaxed),
            completion_yields: self.completion_yields.load(Ordering::Relaxed),
            completion_validation_visits: self.completion_validation_visits.load(Ordering::Relaxed),
            budget_rejections: self.budget_rejections.load(Ordering::Relaxed),
            terminal_failures: self.terminal_failures.load(Ordering::Relaxed),
            canceled_requests: self.canceled_requests.load(Ordering::Relaxed),
            retries: self.retries.load(Ordering::Relaxed),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            in_flight_high_water: self.in_flight_high_water.load(Ordering::Relaxed),
        }
    }

    pub(super) fn update_high_water(target: &AtomicUsize, value: usize) {
        target.fetch_max(value, Ordering::Relaxed);
    }
}
