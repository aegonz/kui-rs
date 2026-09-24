//! Test- and benchmark-gated transactional dependency diagnostics.
//!
//! Counters belong to an explicit recorder, never to the process or current
//! thread. Tests and benchmarks attach a recorder to the graph/storage object
//! whose work they measure; unrelated work therefore cannot contaminate an
//! exact assertion, even when it runs concurrently on the same thread pool.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Exact graph-work snapshot used by RED contracts and stable benchmarks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GraphDiagnosticsSnapshot {
    /// Tracked source reads attempted by reactive scopes.
    pub dependency_reads: u64,
    /// New publisher edges installed.
    pub edge_additions: u64,
    /// Direct token-checked detach attempts.
    pub detach_attempts: u64,
    /// Capture guards dropped without commit.
    pub capture_rollbacks: u64,
    /// Reactive-scope factories executed by the associated scope graph.
    pub scope_factory_runs: u64,
    /// Recorder-associated edge additions not yet paired with a detach.
    pub live_edges: u64,
    /// Maximum recorder-associated `live_edges` since capture construction.
    pub peak_live_edges: u64,
    /// Attempts by the associated graph to run a process-wide source census.
    /// The hard-cut architecture keeps this pinned at zero.
    pub source_census_passes: u64,
    /// State keys visited by owner teardown.
    pub state_key_removal_visits: u64,
}

#[derive(Debug, Default)]
struct GraphDiagnosticsCounters {
    dependency_reads: AtomicU64,
    edge_additions: AtomicU64,
    detach_attempts: AtomicU64,
    capture_rollbacks: AtomicU64,
    scope_factory_runs: AtomicU64,
    live_edges: AtomicU64,
    peak_live_edges: AtomicU64,
    source_census_passes: AtomicU64,
    state_key_removal_visits: AtomicU64,
}

/// Opaque, cloneable counter sink carried by one measured graph or storage.
///
/// Clones retain the capture identity across thread handoffs. Recording is
/// explicit: work that does not carry this recorder cannot affect its
/// snapshot.
#[derive(Clone, Debug)]
#[allow(
    dead_code,
    reason = "RED checkpoint: transactional graph/storage work sites wire this recorder next"
)]
pub struct GraphDiagnosticsRecorder {
    counters: Arc<GraphDiagnosticsCounters>,
}

/// Test-local diagnostic interval.
///
/// A capture reports only work explicitly recorded through its recorder. It
/// never subtracts process-global or thread-local counters. `live_edges`
/// starts at zero and `peak_live_edges` covers the recorder's lifetime.
/// Snapshot exactness is defined at a quiescent point after associated worker
/// threads have joined.
#[derive(Debug)]
pub struct GraphDiagnosticsCapture {
    counters: Arc<GraphDiagnosticsCounters>,
}

/// Begin one isolated diagnostic interval.
#[must_use]
pub fn capture() -> GraphDiagnosticsCapture {
    GraphDiagnosticsCapture {
        counters: Arc::new(GraphDiagnosticsCounters::default()),
    }
}

impl GraphDiagnosticsCapture {
    /// Return the opaque recorder to attach to the measured object.
    #[must_use]
    pub fn recorder(&self) -> GraphDiagnosticsRecorder {
        GraphDiagnosticsRecorder {
            counters: Arc::clone(&self.counters),
        }
    }

    /// Snapshot work attributed to this capture since construction.
    #[must_use]
    pub fn snapshot(&self) -> GraphDiagnosticsSnapshot {
        GraphDiagnosticsSnapshot {
            dependency_reads: self.counters.dependency_reads.load(Ordering::Acquire),
            edge_additions: self.counters.edge_additions.load(Ordering::Acquire),
            detach_attempts: self.counters.detach_attempts.load(Ordering::Acquire),
            capture_rollbacks: self.counters.capture_rollbacks.load(Ordering::Acquire),
            scope_factory_runs: self.counters.scope_factory_runs.load(Ordering::Acquire),
            live_edges: self.counters.live_edges.load(Ordering::Acquire),
            peak_live_edges: self.counters.peak_live_edges.load(Ordering::Acquire),
            source_census_passes: self.counters.source_census_passes.load(Ordering::Acquire),
            state_key_removal_visits: self
                .counters
                .state_key_removal_visits
                .load(Ordering::Acquire),
        }
    }
}

#[allow(
    dead_code,
    reason = "RED checkpoint: transactional graph/storage work sites wire these counters next"
)]
impl GraphDiagnosticsRecorder {
    #[inline]
    pub(crate) fn record_dependency_read(&self) {
        self.counters
            .dependency_reads
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_edge_addition(&self) {
        self.counters.edge_additions.fetch_add(1, Ordering::Relaxed);
        let live = self.counters.live_edges.fetch_add(1, Ordering::Relaxed) + 1;
        self.counters
            .peak_live_edges
            .fetch_max(live, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_detach_attempt(&self) {
        self.counters
            .detach_attempts
            .fetch_add(1, Ordering::Relaxed);
        self.counters
            .live_edges
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| {
                live.checked_sub(1)
            })
            .expect("diagnostic detach must pair with one recorded live edge");
    }

    #[inline]
    pub(crate) fn record_capture_rollback(&self) {
        self.counters
            .capture_rollbacks
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_scope_factory_run(&self) {
        self.counters
            .scope_factory_runs
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_source_census_pass(&self) {
        self.counters
            .source_census_passes
            .fetch_add(1, Ordering::Relaxed);
    }

    #[inline]
    pub(crate) fn record_state_key_removal_visit(&self) {
        self.counters
            .state_key_removal_visits
            .fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier};

    use super::capture;

    #[test]
    fn recorders_are_capture_local_and_live_peak_follow_edges_across_threads() {
        let observed = capture();
        let unrelated = capture();
        let observed_recorder = observed.recorder();
        let unrelated_recorder = unrelated.recorder();
        let start = Arc::new(Barrier::new(3));

        let observed_worker = {
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                observed_recorder.record_dependency_read();
                for _ in 0..3 {
                    observed_recorder.record_edge_addition();
                    observed_recorder.record_state_key_removal_visit();
                }
                observed_recorder.record_capture_rollback();
                observed_recorder.record_detach_attempt();
                observed_recorder
            })
        };
        let unrelated_worker = {
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                for _ in 0..256 {
                    unrelated_recorder.record_dependency_read();
                    unrelated_recorder.record_edge_addition();
                    unrelated_recorder.record_state_key_removal_visit();
                    unrelated_recorder.record_detach_attempt();
                }
                unrelated_recorder.record_source_census_pass();
            })
        };

        start.wait();
        let observed_recorder = observed_worker.join().expect("observed diagnostics worker");
        unrelated_worker
            .join()
            .expect("unrelated diagnostics worker");

        assert_eq!(
            observed.snapshot(),
            super::GraphDiagnosticsSnapshot {
                dependency_reads: 1,
                edge_additions: 3,
                detach_attempts: 1,
                capture_rollbacks: 1,
                scope_factory_runs: 0,
                live_edges: 2,
                peak_live_edges: 3,
                source_census_passes: 0,
                state_key_removal_visits: 3,
            },
            "unrelated concurrent work must not enter this capture"
        );
        assert_eq!(
            unrelated.snapshot(),
            super::GraphDiagnosticsSnapshot {
                dependency_reads: 256,
                edge_additions: 256,
                detach_attempts: 256,
                capture_rollbacks: 0,
                scope_factory_runs: 0,
                live_edges: 0,
                peak_live_edges: 1,
                source_census_passes: 1,
                state_key_removal_visits: 256,
            }
        );

        observed_recorder.record_detach_attempt();
        observed_recorder.record_detach_attempt();
        let after_teardown = observed.snapshot();
        assert_eq!(after_teardown.detach_attempts, 3);
        assert_eq!(after_teardown.live_edges, 0);
        assert_eq!(after_teardown.peak_live_edges, 3);
    }
}
