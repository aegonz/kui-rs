//! Per-element memoization of layout results.
//!
//! Each Element opts in via its `LifecycleElement` wrapper; the
//! wrapper consults the cache before calling the inner Element's
//! `layout`. The cache key is `(BoxConstraints, content_version)`;
//! `content_version` bumps on any dirty mark this element or its
//! descendants flag.
//!
//! samply attributed 50.2% of `render_frame` inclusive to
//! `StackElement::compute_layout`. Most constraint-solver runs propagate
//! through unchanged subtrees that produced the same result as the
//! previous frame — re-solving them every frame is wasted work. A
//! per-element memo keyed on `(constraints, content_version)` short-circuits
//! the propagation for the steady-state quiet-frame case.
//!
//! See ADR-020.
//!
//! **Status (ADR-027 / layout-engine-v2):** the per-element memo was removed;
//! this module is dormant. The `LayoutCache` type and the global hit/miss
//! counters are retained as Phase-6 scaffolding (see the note on the counters
//! below); the single-pass engine does not consult this cache.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::layout::{BoxConstraints, Size};

/// Process-wide aggregate of per-element layout-cache hits across every
/// `LifecycleElement`. Mirrors `text::shape_cache::ShapeCache::hit_count`:
/// always-on (no feature gate), so kui-test regression tests can read it
/// without the `metrics` feature enabled. The optional `metrics`
/// feature additionally bumps
/// `FrameMetrics::layout_cache_hits` via
/// `MetricsCollector::inc_layout_cache_hit`, so the two readbacks stay
/// in lock-step.
static LAYOUT_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
/// Process-wide aggregate of per-element layout-cache misses. Symmetric
/// counterpart of [`LAYOUT_CACHE_HITS`]; same always-on contract.
static LAYOUT_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[cfg(test)]
thread_local! {
    /// Misses recorded on this thread. The test harness runs each test on
    /// its own thread, so a difference of this count holds only the layouts
    /// the reading test ran itself, whatever the tests beside it lay out.
    static THREAD_CACHE_MISSES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Read the current global hit count. Monotonically increasing across
/// the process lifetime; useful for steady-state regression tests that
/// compare a before/after delta.
#[inline]
#[must_use]
pub fn cache_hit_count() -> u64 {
    LAYOUT_CACHE_HITS.load(Ordering::Relaxed)
}

/// Read the current global miss count. See [`cache_hit_count`].
#[inline]
#[must_use]
pub fn cache_miss_count() -> u64 {
    LAYOUT_CACHE_MISSES.load(Ordering::Relaxed)
}

/// Misses recorded on the calling thread. See [`THREAD_CACHE_MISSES`].
#[cfg(test)]
pub(crate) fn thread_cache_miss_count() -> u64 {
    THREAD_CACHE_MISSES.get()
}

/// Reset the global hit/miss counters. Test-only convenience for
/// isolating one test's deltas from another's.
#[inline]
pub fn reset_cache_stats() {
    LAYOUT_CACHE_HITS.store(0, Ordering::Relaxed);
    LAYOUT_CACHE_MISSES.store(0, Ordering::Relaxed);
}

/// Record a `LayoutOwner` cache hit.
///
/// A hit is a `LayoutCtx::layout_child` that returned a stored size without
/// recursing into the child's subtree. Bumps the always-on global counter
/// (read by `cache_hit_count`) and, under the `metrics` feature,
/// `FrameMetrics::layout_cache_hits` (a no-op stub otherwise, so this is
/// always safe to call).
///
/// Re-armed in Phase 6 (layout-engine-v2 / ADR-027): the per-element ADR-020
/// memo that originally drove these counters was removed, and the single-pass
/// engine now increments them from the owner cache in `layout_child` instead.
#[inline]
pub fn record_cache_hit() {
    LAYOUT_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
    crate::metrics::metrics().inc_layout_cache_hit();
}

/// Record a `LayoutOwner` cache miss — a `layout_child` that recursed because
/// the child was dirty or its constraints changed. Symmetric counterpart of
/// [`record_cache_hit`].
#[inline]
pub fn record_cache_miss() {
    LAYOUT_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
    #[cfg(test)]
    THREAD_CACHE_MISSES.set(THREAD_CACHE_MISSES.get() + 1);
    crate::metrics::metrics().inc_layout_cache_miss();
}

// NOTE (layout-engine-v2 / ADR-027): the `LayoutCache` type below is the old
// per-element ADR-020 memo and is dormant — the single-pass engine caches in
// the `LayoutOwner` per-node record, not here. It is retained only because its
// unit tests still pin the epsilon-`PartialEq` contract; remove it once a
// replacement covers that.

#[derive(Debug, Clone, Copy)]
struct LayoutCacheEntry {
    constraints: BoxConstraints,
    result: Size,
    content_version: u64,
}

/// Single-entry memo of an Element's most recent layout result.
///
/// Holds at most one `(constraints, content_version) -> Size` slot. A hit
/// short-circuits the inner `Element::layout` call (and, via
/// `LifecycleElement::layout`, skips recursing into the subtree); a miss
/// recomputes and overwrites the slot. The single-entry shape is
/// deliberate: most UI subtrees see one stable constraints frame after frame,
/// and the memo only pays off once the per-element `needs_layout` is
/// cleared after layout (see `LifecycleElement::layout`) — without that
/// clear the slot is invalidated every frame regardless of width.
///
/// `BoxConstraints` carries floats and is `PartialEq` (with epsilon
/// equality, see `LAYOUT_EPSILON` in `crate::layout::box_constraints`); the
/// single-entry comparison stays in that contract — there is no hashing or
/// `Eq` requirement.
#[derive(Debug, Default)]
pub struct LayoutCache {
    entry: Option<LayoutCacheEntry>,
}

impl LayoutCache {
    /// Create an empty cache.
    #[inline]
    pub const fn new() -> Self {
        Self { entry: None }
    }

    /// Return the cached size if the stored entry matches both the constraints
    /// (via `BoxConstraints`'s epsilon `PartialEq`) and the supplied
    /// `content_version`. A mismatch on either axis returns `None` and the
    /// caller must recompute.
    #[inline]
    pub fn get(&self, constraints: BoxConstraints, content_version: u64) -> Option<Size> {
        let e = self.entry?;
        if e.constraints == constraints && e.content_version == content_version {
            Some(e.result)
        } else {
            None
        }
    }

    /// Store the result of a fresh layout pass. Overwrites any prior entry;
    /// the cache only holds one slot.
    #[inline]
    pub fn insert(&mut self, constraints: BoxConstraints, content_version: u64, result: Size) {
        self.entry = Some(LayoutCacheEntry {
            constraints,
            result,
            content_version,
        });
    }

    /// Drop the cached entry. Callers invalidate explicitly when they
    /// observe a dirty mark that the `content_version` check would miss
    /// (e.g., a structural mutation that bumps the version BEFORE the next
    /// layout pass observes it).
    #[inline]
    pub fn invalidate(&mut self) {
        self.entry = None;
    }

    /// Whether the cache currently holds an entry. Useful for tests.
    #[inline]
    pub fn is_populated(&self) -> bool {
        self.entry.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{BoxConstraints, Size};

    #[test]
    fn empty_cache_misses() {
        let cache = LayoutCache::new();
        assert!(!cache.is_populated());
        assert!(
            cache
                .get(BoxConstraints::tight(Size::new(100.0, 50.0)), 0)
                .is_none(),
            "empty cache should miss"
        );
    }

    #[test]
    fn insert_then_get_same_key_hits() {
        let mut cache = LayoutCache::new();
        let constraints = BoxConstraints::tight(Size::new(120.0, 80.0));
        cache.insert(constraints, 7, Size::new(120.0, 80.0));
        assert!(cache.is_populated());
        let hit = cache.get(constraints, 7);
        assert_eq!(hit, Some(Size::new(120.0, 80.0)));
    }

    #[test]
    fn different_content_version_misses() {
        let mut cache = LayoutCache::new();
        let constraints = BoxConstraints::tight(Size::new(120.0, 80.0));
        cache.insert(constraints, 7, Size::new(120.0, 80.0));
        assert!(
            cache.get(constraints, 8).is_none(),
            "version bump should miss"
        );
    }

    #[test]
    fn different_proposal_misses() {
        let mut cache = LayoutCache::new();
        cache.insert(
            BoxConstraints::tight(Size::new(120.0, 80.0)),
            7,
            Size::new(120.0, 80.0),
        );
        assert!(
            cache
                .get(BoxConstraints::tight(Size::new(121.0, 80.0)), 7)
                .is_none(),
            "proposal change should miss"
        );
    }

    #[test]
    fn proposal_equality_uses_epsilon() {
        // BoxConstraints::PartialEq uses LAYOUT_EPSILON (0.001).
        // Two constraints within epsilon should compare equal and hit.
        let mut cache = LayoutCache::new();
        cache.insert(
            BoxConstraints::tight(Size::new(100.0, 50.0)),
            0,
            Size::new(100.0, 50.0),
        );
        let near = BoxConstraints::tight(Size::new(100.0 + 0.0001, 50.0));
        assert!(
            cache.get(near, 0).is_some(),
            "sub-epsilon constraints difference must hit (cache must inherit BoxConstraints::PartialEq semantics)"
        );
    }

    #[test]
    fn invalidate_clears_entry() {
        let mut cache = LayoutCache::new();
        cache.insert(
            BoxConstraints::tight(Size::new(100.0, 50.0)),
            0,
            Size::new(100.0, 50.0),
        );
        cache.invalidate();
        assert!(!cache.is_populated());
        assert!(
            cache
                .get(BoxConstraints::tight(Size::new(100.0, 50.0)), 0)
                .is_none()
        );
    }

    #[test]
    fn insert_overwrites_previous_entry() {
        let mut cache = LayoutCache::new();
        cache.insert(
            BoxConstraints::tight(Size::new(100.0, 50.0)),
            0,
            Size::new(100.0, 50.0),
        );
        cache.insert(
            BoxConstraints::tight(Size::new(200.0, 60.0)),
            1,
            Size::new(200.0, 60.0),
        );
        assert!(
            cache
                .get(BoxConstraints::tight(Size::new(100.0, 50.0)), 0)
                .is_none(),
            "previous entry must not survive a second insert"
        );
        assert_eq!(
            cache.get(BoxConstraints::tight(Size::new(200.0, 60.0)), 1),
            Some(Size::new(200.0, 60.0))
        );
    }
}
