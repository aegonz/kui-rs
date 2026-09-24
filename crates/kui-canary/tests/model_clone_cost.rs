//! MR-21: a per-paint clone of the replica model costs what client-app's does.

use kui::alloc_counter::{SystemCountingAllocator, thread_snapshot};
use kui_canary::chart::model::ChartModelReplica;
use kui_canary::weights::ReplicaWeights;

#[global_allocator]
static ALLOCATOR: SystemCountingAllocator = SystemCountingAllocator::system();

#[test]
fn a_per_paint_clone_costs_about_614_allocations_and_1_16_mb() {
    let model = ChartModelReplica::synthetic(&ReplicaWeights::default());
    let before = thread_snapshot();
    let clone = std::hint::black_box(model.clone());
    let delta = thread_snapshot().delta_since(before);
    drop(clone);
    assert_eq!(delta.allocs, 614);
    assert!(
        (1_150_000..=1_200_000).contains(&delta.alloc_bytes),
        "clone bytes {}",
        delta.alloc_bytes
    );
}
