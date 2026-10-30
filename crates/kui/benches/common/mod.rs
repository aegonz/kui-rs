//! Shared helpers for the bench files in `crates/kui/benches/`.
//!
//! Each `[[bench]]` target compiles independently, but they can all import
//! this module via `mod common;` (Rust's standard `common/mod.rs` pattern
//! for shared bench / test fixtures). Files under sub-directories of
//! `benches/` are NOT picked up as bench targets by Cargo, which is why
//! this lives at `benches/common/mod.rs` rather than `benches/common.rs`.

use std::collections::HashSet;
use std::hint::black_box;
use std::sync::Arc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use criterion::Bencher;
use kui::alloc_counter::AllocSnapshot;
use kui::animation::SystemAnimationClock;
use kui::component::VStack;
use kui::layout::Size;
use kui::lifecycle::MountContext;
use kui::scheduler::SchedulerBinding;
use kui::{AnyView, ViewContainer, ViewFactory};

const DEFAULT_ALLOCATION_SAMPLE_ITERS: u64 = 128;

static REPORTED_ALLOC_BUDGETS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

/// One phase of a fixed-sample benchmark iteration.
///
/// `Prepare` is outside both the allocation and wall-time windows. `Measure`
/// is the operation whose aggregate allocation delta and elapsed time are
/// reported. `After` is also outside both windows and owns observer reads,
/// validation, and iteration bookkeeping. Keeping all three phases in one
/// closure lets stateful workloads share mutable state without contaminating
/// the production operation's measurements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BenchIterationPhase {
    Prepare,
    Measure,
    After,
}

/// Build a single-thread Tokio runtime + an `MountContext` over a dummy
/// redraw channel. The runtime is dropped at function return; if a bench
/// needs a long-lived runtime use [`build_view_container`] instead.
#[allow(dead_code)]
pub fn test_mount_context() -> MountContext {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let tx = kui::app::wake::WakeSlot::new();
    let clock = Arc::new(SystemAnimationClock) as Arc<dyn kui::animation::AnimationClock>;
    let scheduler = SchedulerBinding::new(clock, tx);
    MountContext::new(runtime.handle().clone(), scheduler)
}

/// Construct a [`ViewContainer`] hosting `view_factory`, alongside the
/// owning Tokio runtime so the bench scope keeps it alive.
///
/// `ViewContainer::new` requires a `tokio::runtime::Handle` plus the
/// window's wake slot; we hand out the handle and pin the runtime in
/// the returned tuple so the caller can park it for the duration of the
/// benchmark.
#[allow(dead_code)]
pub fn build_view_container(
    view_factory: ViewFactory,
    size: Size,
) -> (tokio::runtime::Runtime, ViewContainer) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let tx = kui::app::wake::WakeSlot::new();
    let mut container = ViewContainer::new(view_factory, runtime.handle().clone(), tx);
    container.resize(size);
    container.rebuild();
    container.layout();
    (runtime, container)
}

/// Build a nested `VStack` tree `depth` levels deep around `leaf`.
#[allow(dead_code)]
pub fn nest_vstack(depth: usize, leaf: Box<dyn AnyView>) -> Box<dyn AnyView> {
    let mut node = leaf;
    for _ in 0..depth {
        let children: Vec<Box<dyn AnyView>> = vec![node];
        node = Box::new(VStack::new(children));
    }
    node
}

/// Print one exact `[alloc-totals]` record for a bench, in the format
/// `kui_perf_schema::parse_alloc_totals_line` reads (QA-03).
///
/// `name` MUST match the full criterion benchmark id including the group
/// prefix (e.g. `"frame_steady_state/reconcile_unchanged_1000"`, not just
/// `"reconcile_unchanged_1000"`) so that the perfcheck driver merges the
/// stdout wall-time entry with the stderr allocation record into a
/// single baseline entry. Totals stay integers; perfcheck compares rates
/// by cross-multiplying with `iters`.
#[allow(dead_code)]
pub fn report_alloc_budget(name: &str, total: AllocSnapshot, iters: u64) {
    if iters == 0 {
        return;
    }
    let totals = kui_perf_schema::AllocTotals {
        iters,
        allocs: total.allocs as u64,
        deallocs: total.deallocs as u64,
        alloc_bytes: total.alloc_bytes as u64,
        dealloc_bytes: total.dealloc_bytes as u64,
    };
    eprintln!(
        "{}",
        kui_perf_schema::format_alloc_totals_line(name, &totals)
    );
}

/// Accumulate a per-iter `AllocSnapshot` delta into a running `total`.
/// The caller chooses the allocator scope; canonical framework benchmarks
/// pass deltas from `AllocSnapshot::current_thread()`.
#[allow(dead_code)]
pub fn add_alloc_delta(total: &mut AllocSnapshot, delta: AllocSnapshot) {
    *total = AllocSnapshot {
        allocs: total.allocs + delta.allocs,
        deallocs: total.deallocs + delta.deallocs,
        alloc_bytes: total.alloc_bytes + delta.alloc_bytes,
        dealloc_bytes: total.dealloc_bytes + delta.dealloc_bytes,
    };
}

/// Drive a `Bencher` with a warmed fixed current-thread allocation sample,
/// emit exactly one `[alloc-totals] {full_bench_id}: …` record, then run
/// Criterion's whole-loop `iter_custom` sampling without mixing timer
/// calibration into the allocation aggregate. Stateless whole-loop callers use
/// one timer around the complete loop, so per-iteration `Instant` overhead is
/// not charged to their workload.
///
/// `full_bench_id` MUST be the criterion benchmark id with its group
/// prefix; see [`report_alloc_budget`].
#[allow(dead_code)]
pub fn iter_custom_tracked<F, R>(b: &mut Bencher<'_>, full_bench_id: &str, mut work: F)
where
    F: FnMut() -> R,
{
    let _ = black_box(work());
    let should_report = REPORTED_ALLOC_BUDGETS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .expect("allocation-budget registry poisoned")
        .insert(full_bench_id.to_owned());
    if should_report {
        let mut total = AllocSnapshot::default();
        for _ in 0..DEFAULT_ALLOCATION_SAMPLE_ITERS {
            let before = AllocSnapshot::current_thread();
            let _ = black_box(work());
            add_alloc_delta(
                &mut total,
                AllocSnapshot::current_thread().delta_since(before),
            );
        }
        report_alloc_budget(full_bench_id, total, DEFAULT_ALLOCATION_SAMPLE_ITERS);
    }

    b.iter_custom(|iters| {
        let start = Instant::now();
        for _ in 0..iters {
            let _ = black_box(work());
        }
        start.elapsed()
    });
}

/// Untimed, unsampled iterations before the fixed allocation sample. Eight,
/// not one: other retained state settles only on the second pass, and the
/// sample must start after it. The allocation baselines are seeded with
/// eight (`docs/perf/v2-baseline-seed.md`), so changing it re-seeds them.
///
/// Two `ElementId`-keyed maps (the layout owner's node map and the hit-test
/// id-to-path map) also grow once under whole-window churn, at a pass set by
/// the id values they see: their hasher is fixed. Ids come from one
/// process-wide counter, so that pass would otherwise move with whatever
/// minted ids earlier in the process, and a timed run, a `--test` run and a
/// filtered run of the same binary would disagree. The four churn rows
/// (`table` and `virtual_grid`, `deep_jump` and `active_scrollbar_drag`)
/// therefore start their ids at a fixed value
/// (`ElementId::advance_unique_ids_to`), which fixes the pass in every mode.
/// With eight warm-ups it falls inside the sample for all four, so each
/// holds one doubling per map. A change to the ids those rows mint can move
/// it into or out of the sample, by exactly two allocations and the
/// doubling's bytes.
const FIXED_SAMPLE_WARMUP_ITERS: usize = 8;

/// Run a stateful benchmark with untimed setup, eight untimed warm-up
/// iterations and one canonical allocation record for the complete fixed
/// sample.
///
/// Criterion may invoke a benchmark routine repeatedly while calibrating and
/// sampling. A per-routine `eprintln!` therefore emits duplicate
/// `[alloc-totals]` records that perfcheck must reject. This helper reserves
/// `full_bench_id` in a process-local registry and emits exactly once, while
/// still aggregating every allocation/deallocation in the fixed sample.
/// Only `Measure` is observed; `Prepare` and `After` are excluded from both
/// the allocation snapshot and each iteration's elapsed duration.
#[allow(dead_code)]
pub fn iter_custom_with_fixed_alloc_sample<F>(
    b: &mut Bencher<'_>,
    full_bench_id: &str,
    allocation_sample_iters: u64,
    mut iteration: F,
) where
    F: FnMut(BenchIterationPhase),
{
    for _ in 0..FIXED_SAMPLE_WARMUP_ITERS {
        iteration(BenchIterationPhase::Prepare);
        iteration(BenchIterationPhase::Measure);
        iteration(BenchIterationPhase::After);
    }

    let should_report = REPORTED_ALLOC_BUDGETS
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .expect("allocation-budget registry poisoned")
        .insert(full_bench_id.to_owned());
    if should_report {
        let mut total = AllocSnapshot::default();
        for _ in 0..allocation_sample_iters {
            iteration(BenchIterationPhase::Prepare);
            let before = AllocSnapshot::current_thread();
            iteration(BenchIterationPhase::Measure);
            let delta = AllocSnapshot::current_thread().delta_since(before);
            iteration(BenchIterationPhase::After);
            add_alloc_delta(&mut total, delta);
        }
        report_alloc_budget(full_bench_id, total, allocation_sample_iters);
    }

    b.iter_custom(|iters| {
        let mut elapsed = Duration::ZERO;
        for _ in 0..iters {
            iteration(BenchIterationPhase::Prepare);
            let start = Instant::now();
            iteration(BenchIterationPhase::Measure);
            elapsed = elapsed.saturating_add(start.elapsed());
            iteration(BenchIterationPhase::After);
        }
        elapsed
    });
}
