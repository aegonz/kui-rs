//! Regression: when an observable update forces a layout pass, the
//! per-element layout cache on each `LifecycleElement` must absorb
//! the work for every subtree whose content did not change. Only the
//! dirty subtree should miss; siblings stay quiet.
//!
//! samply attributed 50.2% of `render_frame` inclusive to
//! `StackElement::compute_layout`. Most of that propagation runs over
//! unchanged subtrees. Phase 2 of the sub-ms frame budget plan adds a
//! per-element memo on `LifecycleElement` keyed on
//! `(BoxConstraints, content_version)`. A focused state write that
//! invalidates one leaf must NOT cause every sibling's layout to be
//! recomputed too.
//!
//! This test pins three properties of the cache:
//!
//! 1. **Initial mount populates**: the first layout produces at least
//!    one miss per element — the cache starts empty and the first pass
//!    must populate it.
//! 2. **State write produces some hits**: when an observable update
//!    triggers a layout pass over a tree whose siblings are unchanged,
//!    SOME `LifecycleElement::layout` calls must hit the cache. The
//!    exact ratio depends on how the dirty mark propagates, but a
//!    strictly-zero hit count means the cache never fires.
//! 3. **Container short-circuit interaction**: in steady state with no
//!    pending work, `ViewContainer::layout` returns early without
//!    invoking the per-element layout pass at all. The cache is
//!    invisible on those frames — neither miss nor hit deltas. That
//!    short-circuit is the FAST path; the cache is the slow-path
//!    optimization for frames that DO run layout but where most of the
//!    tree is unchanged.
//!
//! See ADR-020 for the design.

use std::sync::{Arc, Mutex};

use kui::component::AnyView;
use kui::component::layout::cache::{cache_hit_count, cache_miss_count, reset_cache_stats};
use kui::component::layout::{HStack, VStack};
use kui::component::primitives::TextView;
use kui::state::Observable;
use kui::{Reactive, ReactiveContext};
use kui_test::Harness;

/// The layout-cache hit/miss counters are process-global. Both tests in this
/// binary `reset_cache_stats()` and read deltas, so they must not interleave
/// under the parallel runner — serialize them on this lock. (`unwrap_or_else`
/// ignores poisoning so one test's panic doesn't cascade into the other.)
static COUNTER_LOCK: Mutex<()> = Mutex::new(());

// layout-engine-v2 Phase 6: the container's incremental driver keeps the owner
// cache warm across content frames and re-lays only the changed subtrees'
// relayout boundaries, so a partial-rebuild frame produces cache hits for the
// unchanged siblings — restoring the property this test pins.
#[test]
fn layout_cache_hits_on_unchanged_view() {
    let _serial = COUNTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Process-wide counters; reset to isolate this test's deltas
    // from any prior counter accumulation.
    reset_cache_stats();

    // An observable that we'll update mid-test. This test deliberately owns
    // the dependency at the whole-description scope so it covers cache reuse
    // while the complete retained description is regenerated. The focused
    // leaf case has separate coverage below.
    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);

    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        let counter = Arc::clone(&counter_view);
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let value = ctx.read(counter.as_ref());
            // Multi-layer tree: VStack > HStack > three sibling TextViews.
            VStack::new((HStack::new((
                TextView::new(format!("counter={value}")),
                TextView::new("alpha".to_string()),
                TextView::new("beta".to_string()),
            )),))
        }))
    });
    h.pump_until_idle();

    // After initial mount + layout, the cache should have populated.
    let misses_after_mount = cache_miss_count();
    assert!(
        misses_after_mount > 0,
        "expected at least one miss during initial mount + layout — \
         every `LifecycleElement` whose inner element opts into dirty \
         tracking should populate its cache slot. \
         misses_after_mount={misses_after_mount}; hits={}. Zero \
         misses means `LifecycleElement::layout` never routed through \
         the cache path.",
        cache_hit_count()
    );

    // Snapshot hit/miss BEFORE the state write, AFTER any
    // pump_until_idle settling work.
    let hits_before = cache_hit_count();
    let misses_before = cache_miss_count();

    // State write — invalidates the whole-description scope. Reconciliation
    // regenerates its children while layout caches still reuse unchanged
    // retained subtrees.
    counter.set(1);
    h.pump_until_idle();

    let hits_after = cache_hit_count();
    let misses_after = cache_miss_count();

    let hit_delta = hits_after - hits_before;
    let miss_delta = misses_after - misses_before;

    eprintln!(
        "[layout_cache] mount_misses={misses_after_mount}, \
         before(hits={hits_before}, misses={misses_before}), \
         after(hits={hits_after}, misses={misses_after}), \
         delta(hits={hit_delta}, misses={miss_delta})"
    );

    // The dirty leaf must miss (it actually changed). The siblings
    // and outer container's children that didn't change should hit.
    // Concretely: at least one hit must register. (The exact count
    // depends on dirty propagation choices that may change; the
    // contract this regression pins is "the cache fires AT ALL on
    // a partial-rebuild frame".)
    assert!(
        hit_delta > 0,
        "an observable update on a single leaf produced ZERO new \
         layout cache hits. That means every `LifecycleElement::layout` \
         on the partial-rebuild frame missed — the cache is not firing \
         for subtrees whose content_version stayed put. \
         before: hits={hits_before} misses={misses_before}; \
         after: hits={hits_after} misses={misses_after}; \
         hit_delta={hit_delta} miss_delta={miss_delta}. Check that \
         `dirty_flags().any_rebuild_dirty()` is the right gate for the \
         clean-subtree case."
    );
}

/// Stronger contract: when the dynamic state is scoped to ONE leaf (via
/// `Reactive::scope`, so the root view does NOT rebuild), a focused update
/// must re-measure only that leaf + its short ancestor spine. The many
/// static siblings must HIT the layout cache, not be re-measured.
///
/// This is the per-frame-cost contract the profile cares about: a live
/// chart tick (or crosshair move) marks one subtree dirty, and the cost
/// must be O(changed) not O(tree-size). The earlier
/// `layout_cache_hits_on_unchanged_view` test only pins `hit_delta > 0`
/// (cache fires at all); its small tree and lack of a miss budget cannot
/// expose a full-tree remeasure. The larger static sibling set here makes
/// that regression visible.
// layout-engine-v2 Phase 6: a focused single-leaf update marks only that leaf
// (registry dirty id) and its short ancestor spine; the incremental driver
// re-lays only that boundary, so the many static siblings are absorbed by the
// owner's container-boundary cache hit rather than re-measured.
#[test]
fn focused_leaf_update_skips_static_siblings() {
    use kui::component::ForEach;
    let _serial = COUNTER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    reset_cache_stats();

    const STATIC_ROWS: usize = 40;
    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);

    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        let counter = Arc::clone(&counter_view);
        Box::new(VStack::new((
            // 40 static sibling rows — never change.
            ForEach::new(
                (0..STATIC_ROWS as u32).collect::<Vec<_>>(),
                |&i| i,
                |&i| TextView::new(format!("row {i}")),
            ),
            // The ONLY dynamic element. `Reactive::scope` scopes the
            // subscription to this subtree, so `counter.set()` dirties
            // just this leaf — the root view does not rebuild.
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let n = ctx.read(counter.as_ref());
                TextView::new(format!("dynamic {n}"))
            }),
        )))
    });
    h.pump_until_idle();

    let hits_before = cache_hit_count();
    let misses_before = cache_miss_count();

    counter.set(1);
    h.pump_until_idle();

    let hit_delta = cache_hit_count() - hits_before;
    let miss_delta = cache_miss_count() - misses_before;

    eprintln!(
        "[focused_leaf] static_rows={STATIC_ROWS} hit_delta={hit_delta} miss_delta={miss_delta}"
    );

    // Core contract: only the dynamic leaf + its short ancestor spine
    // (Reactive scope, VStack, and the multi-pass measurement of those) may MISS.
    // The static subtree must not be re-measured — its `ForEach` container
    // hits the layout cache and returns early WITHOUT recursing, so the 40
    // rows are skipped wholesale (better than each hitting individually).
    // A generous spine budget of 12 still fails hard (was 44, the whole
    // tree) if the per-element `needs_layout` is never cleared.
    assert!(
        miss_delta <= 12,
        "a focused single-leaf update re-measured {miss_delta} elements — \
         only the dynamic leaf + its short ancestor spine should miss; the \
         {STATIC_ROWS} static siblings must be skipped at their container \
         boundary. hit_delta={hit_delta}. A miss count near the tree size \
         means the per-element `needs_layout` is never cleared, so every \
         element invalidates its layout memo on every pass."
    );
    // The static subtree is skipped at the container boundary, so SOME
    // cache hit must fire (the boundary container) — proving the memo is
    // active rather than the whole tree being re-measured.
    assert!(
        hit_delta >= 1,
        "expected the static subtree to be absorbed by a layout-cache hit \
         at its container boundary, got hit_delta={hit_delta} \
         (miss_delta={miss_delta})."
    );
}
