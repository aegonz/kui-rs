//! What the B scenes count, and how the counts become readings.
//!
//! The dense chart, the feeds and the replay group add to one
//! [`WorkloadCounters`] per scene, from any thread.

use std::sync::atomic::{AtomicU64, Ordering};

/// Running totals of one scene's workload, shared by its charts and sources.
#[derive(Debug, Default)]
pub struct WorkloadCounters {
    /// Primitives the dense charts emitted.
    pub chart_primitives: AtomicU64,
    /// Text runs among them.
    pub text_runs: AtomicU64,
    /// ChartModel-sized clones made.
    pub model_clones: AtomicU64,
    /// Heap bytes those clones copied.
    pub clone_bytes: AtomicU64,
    /// Prints that found a slot in a 64-slot channel.
    pub prints_published: AtomicU64,
    /// Prints a full channel refused.
    pub prints_dropped: AtomicU64,
    /// 500-bar snapshot replacements published.
    pub snapshots_published: AtomicU64,
    /// Pointer and gesture events the charts handled.
    pub input_events: AtomicU64,
    /// Heap bytes cloned while handling them.
    pub input_clone_bytes: AtomicU64,
    /// Bars playback created (B3, B4).
    pub new_bars: AtomicU64,
    /// Publications a chart applied.
    pub publications: AtomicU64,
    /// Updates a chart applied in the same sample as another (coalesced).
    pub publications_coalesced: AtomicU64,
    /// Frames in which the scrub track checked the group (B3, B4).
    pub group_frames: AtomicU64,
    /// Those in which every chart showed the track's publication.
    pub group_consistent_frames: AtomicU64,
    /// Backfill pages and acquisition results that landed (B2, B4).
    pub landings: AtomicU64,
}

/// Add `by` to `counter`.
pub fn bump(counter: &AtomicU64, by: u64) {
    counter.fetch_add(by, Ordering::Relaxed);
}

/// Read `counter`.
pub fn read(counter: &AtomicU64) -> u64 {
    counter.load(Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[test]
    fn counters_add_from_any_thread() {
        let counters = Arc::new(WorkloadCounters::default());
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let counters = Arc::clone(&counters);
                std::thread::spawn(move || {
                    for _ in 0..1_000 {
                        bump(&counters.chart_primitives, 1);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker");
        }
        assert_eq!(read(&counters.chart_primitives), 4_000);
    }
}
