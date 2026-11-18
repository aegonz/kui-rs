//! Memoization wrapper for views.
//!
//! This module provides [`Memo<V>`], a view wrapper that skips rebuilds when
//! the wrapped view's data hasn't changed. This is kui's equivalent to React's
//! `memo()` or SwiftUI's `EquatableView`.
//!
//! # Usage
//!
//! Wrap expensive pure views with `Memo::new()` or use the `.memo()` extension method:
//!
//! ```ignore
//! // Using Memo::new()
//! Memo::new(ExpensiveChart { data: chart_data.clone() })
//!
//! // Using .memo() extension method
//! ExpensiveChart { data: chart_data.clone() }.memo()
//! ```
//!
//! # Requirements
//!
//! The wrapped view must implement:
//! - `PartialEq` - to detect when the view data has changed
//! - `Clone` - to cache the view data for comparison
//!
//! # When to Use
//!
//! Use memoization for:
//! - Expensive views that don't change often
//! - Pure views where rebuild is costly
//! - Views deep in the tree that shouldn't rebuild on parent updates
//!
//! Don't use memoization for:
//! - Simple, cheap views (overhead may exceed benefit)
//! - Views that change every frame
//! - Views with non-comparable state (closures, etc.)

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, Focusable, InputEvent, Lifecycle,
    RebuildOutcome, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::metrics;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// A view wrapper that skips rebuild when the view data hasn't changed.
///
/// This is kui's equivalent to React's `memo()` or SwiftUI's `EquatableView`.
///
/// # Example
///
/// ```ignore
/// // Expensive view that only depends on `id`
/// Memo::new(ExpensiveChart { id: self.chart_id })
///
/// // Or using the extension method
/// ExpensiveChart { id: self.chart_id }.memo()
/// ```
#[derive(Debug, Clone)]
pub struct Memo<V> {
    view: V,
}

impl<V> Memo<V> {
    /// Create a new memoized view wrapper.
    ///
    /// The wrapped view must implement `PartialEq` and `Clone` for memoization
    /// to work.
    pub fn new(view: V) -> Self {
        Self { view }
    }
}

impl<V: View + PartialEq + Clone + 'static> View for Memo<V> {
    type Element = MemoElement<V>;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        MemoElement {
            id: ElementId::new(),
            cached_view: self.view.clone(),
            inner: vec![self.view.build_any(ctx)],
            inner_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        // Back-compat: legacy `rebuild` route returns bool.
        // `rebuild_outcome` (below) is the actual hot path since the
        // blanket `<V: View> AnyView for V` impl routes through it;
        // delegating here just mirrors the result.
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): forward the inner View's
    /// [`RebuildOutcome`] up to the reconciler so a content-only
    /// inner rebuild leaves `structural_version` pinned. The Memo
    /// wrapper itself only mutates the tree topology in the rare
    /// type-mismatch branch (V changed at the same slot); the
    /// PartialEq-skip + value-keyed inner rebuild paths are both
    /// strict content changes from the framework's perspective.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let unchanged = self.view == element.cached_view;
        // The oracle's fresh frame never takes the equal skip (A5).
        #[cfg(feature = "incremental-oracle")]
        let unchanged = unchanged && !crate::incremental_oracle::bypass_caches();
        // Skip rebuild if view data is unchanged
        if unchanged {
            metrics::metrics().inc_memo_skip();
            // An equal value skips the inner REBUILD, not the subtree's
            // own dirty work: reactive writes inside the memoized
            // subtree mark descendants rebuild-dirty, and every element
            // is born `needs_rebuild`. Blocking those here freezes
            // state inside the subtree forever and leaves a fresh Memo
            // subtree rebuild-dirty for life (permanently invalidating
            // every ancestor RepaintBoundary cache). Route dirty inners
            // through the reconciler — dirty-skip keeps this O(dirty
            // path); React.memo and SwiftUI EquatableView likewise
            // never block internal updates (audit C-002).
            let mut outcome = RebuildOutcome::NoChange;
            #[cfg(feature = "incremental-oracle")]
            let mut dirty_inner = false;
            if let Some(inner) = element.inner.first_mut() {
                let inner_dirty = inner
                    .dirty_flags_mut()
                    .is_some_and(|flags| flags.any_rebuild_dirty());
                #[cfg(feature = "incremental-oracle")]
                {
                    dirty_inner = inner_dirty;
                }
                if inner_dirty {
                    let (dirty_outcome, type_matched) =
                        Reconciler::reconcile_any_with_outcome(&self.view, inner.as_mut(), ctx);
                    if type_matched {
                        outcome = dirty_outcome;
                    }
                }
            }
            // Both arms skip on `V: PartialEq`: a clean inner skips whole,
            // a dirty one skips its clean parts through dirty-skip. Check
            // either (A5).
            #[cfg(feature = "incremental-oracle")]
            if crate::incremental_oracle::recompute_on_hit() {
                Self::recompute_skip(&self.view, element, ctx, dirty_inner);
            }
            return outcome;
        }

        metrics::metrics().inc_memo_rebuild();
        element.cached_view = self.view.clone();

        if let Some(inner) = element.inner.first_mut() {
            // Value changed: force the retained subtree dirty, then
            // reconcile through the child-slot protocol. The force-mark
            // defeats dirty-skip BELOW the inner element so the fresh
            // views reach clean dirty-tracked grandchildren, and the
            // reconciler performs the current-element / slot-counter
            // bookkeeping the old direct `rebuild_any` bypass skipped —
            // `use_state` slots and observable subscriptions attach to
            // the inner element, not the Memo. Same pattern as
            // Reactive scope / SceneScope (audit C-003).
            Reconciler::mark_tree_dirty(inner.as_element_mut());
            let (outcome, type_matched) =
                Reconciler::reconcile_any_with_outcome(&self.view, inner.as_mut(), ctx);
            if type_matched {
                return outcome;
            }
            // Type mismatch - need to replace
            let old = element.inner.remove(0);
            element.retained.retain_or_unmount(
                old,
                element.inner_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
        }

        // Type changed or no inner element (shouldn't happen with Memo
        // — V is fixed by the impl bound — but handle defensively).
        // This IS a topology mutation.
        element.inner.clear();
        element.inner.push(self.view.build_any(ctx));
        RebuildOutcome::StructureChanged
    }
}

#[cfg(feature = "incremental-oracle")]
impl<V: View + PartialEq + Clone + 'static> Memo<V> {
    /// Debug recompute of an equal skip (A5, after Masonry's recompute on a
    /// cache hit): take the path an unequal view takes (force the retained
    /// inner subtree dirty and reconcile it against `view`) and panic unless
    /// it reports `NoChange`. A change means the skip hid one: `V`'s
    /// `PartialEq` ignores something the inner subtree shows.
    ///
    /// It runs on both arms of the skip. With a clean inner the skip
    /// reconciled nothing; with a dirty inner it reconciled the dirty path
    /// and dirty-skipped the clean parts, so the forced pass, run after the
    /// first, still has nothing left to change unless a clean part was
    /// stale.
    ///
    /// The forced marks would leave every element below dirty for layout and
    /// paint, which the skip never does, so the subtree's dirty flags are
    /// put back afterwards. A `NoChange` reconcile does not change the tree's
    /// shape, so the pre-order walk that restores them meets the elements it
    /// saved.
    ///
    /// `dirty_inner` names the arm kui took. It is counted apart
    /// (`CheckedHits::memo_dirty_inner`), and this memo's id recorded
    /// (`take_checked_memo_dirty_inner_ids`), unless this check runs inside
    /// another memo's forced pass, which marks every nested inner dirty.
    #[cold]
    fn recompute_skip(
        view: &V,
        element: &mut MemoElement<V>,
        ctx: &mut BuildContext,
        dirty_inner: bool,
    ) {
        fn save(element: &dyn crate::component::AnyElement, saved: &mut Vec<DirtyFlags>) {
            saved.push(element.dirty_flags());
            for child in element.children() {
                save(child.as_element(), saved);
            }
        }
        fn restore(
            element: &mut dyn crate::component::AnyElement,
            saved: &mut std::slice::Iter<'_, DirtyFlags>,
        ) {
            let flags = saved.next().copied().unwrap_or_default();
            if let Some(slot) = element.dirty_flags_mut() {
                *slot = flags;
            }
            for child in element.children_mut() {
                restore(child.as_element_mut(), saved);
            }
        }

        let Some(inner) = element.inner.first_mut() else {
            return;
        };
        let mut saved = Vec::new();
        save(inner.as_element(), &mut saved);
        let (outcome, type_matched) = {
            let _nested = crate::incremental_oracle::MemoRecomputeScope::enter();
            Reconciler::mark_tree_dirty(inner.as_element_mut());
            Reconciler::reconcile_any_with_outcome(view, inner.as_mut(), ctx)
        };
        crate::incremental_oracle::count_checked_memo(element.id, dirty_inner);
        assert!(
            type_matched && outcome == RebuildOutcome::NoChange,
            "incremental-oracle: stale Memo<{}> skip on {:?}: an equal view rebuilt \
             its inner subtree with {outcome:?} (type matched: {type_matched})",
            std::any::type_name::<V>(),
            element.id,
        );
        restore(inner.as_element_mut(), &mut saved.iter());
    }
}

/// The element backing a [`Memo<V>`] view.
///
/// Stores the cached view data for comparison and the inner element.
pub struct MemoElement<V> {
    /// Stable element id.
    id: ElementId,
    /// Cached view data for equality comparison.
    cached_view: V,
    /// The actual element stored as vec for slice return (always 1 element).
    inner: Vec<ElementNode>,
    /// Cached bounds for the inner element.
    inner_bounds: Rect,
    retained: RetainedRemovals,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl<V: Send + 'static> Element for MemoElement<V> {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper over a single inner child: it fully delegates
        // sizing to the inner. layout-v2: propose LOOSE constraints (min 0,
        // same max) so the inner returns its own intrinsic/declared size and
        // Memo reports exactly that — a memoized 50x50 subtree must stay 50x50
        // even under a parent `Exact(100, 100)`. Passing the incoming (tight)
        // constraint straight through would force the inner to the parent box
        // and trip the owner's `constrain(returned) == returned` invariant for
        // a smaller inner. The inner is positioned at the local origin (the old
        // `layout_children` stored the incoming bounds).
        if let Some(inner) = self.inner.first_mut() {
            let inner_size = ctx.layout_child(inner, BoxConstraints::loose(constraints.max), true);
            self.inner_bounds = Rect::new(Point::ZERO, inner_size);
            inner_size
        } else {
            constraints.constrain(Size::ZERO)
        }
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        if let Some(inner) = self.inner.first() {
            inner.render_culled(ctx, size);
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.inner
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.inner
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.inner.is_empty() {
            &[]
        } else {
            std::slice::from_ref(&self.inner_bounds)
        }
    }

    fn flexibility(&self) -> Flexibility {
        self.inner
            .first()
            .map_or(Flexibility::default(), |i| i.flexibility())
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    // Default any_dirty() implementation now works since children() returns actual children
}

impl<V: Send + 'static> Focusable for MemoElement<V> {
    fn focus_behavior(&self) -> crate::interaction::FocusBehavior {
        self.inner
            .first()
            .map_or(crate::interaction::FocusBehavior::none(), |i| {
                i.focus_behavior()
            })
    }

    fn focus_restore_policy(&self) -> crate::interaction::FocusRestorePolicy {
        self.inner
            .first()
            .map_or(crate::interaction::FocusRestorePolicy::Clear, |i| {
                i.focus_restore_policy()
            })
    }
}

impl<V: Send + 'static> Lifecycle for MemoElement<V> {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl<V: Send + 'static> EventHandler for MemoElement<V> {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(inner) = self.inner.first_mut() {
            inner.on_event(event, ctx, bounds)
        } else {
            EventOutcome::ignored()
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::Transaction;
    use crate::component::primitives::RectView;
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::style::Color;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// A test view that tracks how many times it's been built and rebuilt.
    /// Note: PartialEq is implemented manually to only compare `value`, not counters.
    #[derive(Debug, Clone)]
    struct TrackingView {
        value: i32,
        build_count: Arc<AtomicUsize>,
        rebuild_count: Arc<AtomicUsize>,
    }

    impl PartialEq for TrackingView {
        fn eq(&self, other: &Self) -> bool {
            // Only compare value, not the counters
            self.value == other.value
        }
    }

    impl TrackingView {
        fn new(value: i32) -> Self {
            Self {
                value,
                build_count: Arc::new(AtomicUsize::new(0)),
                rebuild_count: Arc::new(AtomicUsize::new(0)),
            }
        }

        fn with_counters(
            value: i32,
            build_count: Arc<AtomicUsize>,
            rebuild_count: Arc<AtomicUsize>,
        ) -> Self {
            Self {
                value,
                build_count,
                rebuild_count,
            }
        }
    }

    struct TrackingElement {
        value: i32,
        id: ElementId,
    }

    impl Element for TrackingElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::new(self.value as f32, self.value as f32)
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    impl View for TrackingView {
        type Element = TrackingElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            self.build_count.fetch_add(1, Ordering::SeqCst);
            TrackingElement {
                value: self.value,
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            self.rebuild_count.fetch_add(1, Ordering::SeqCst);
            let changed = element.value != self.value;
            element.value = self.value;
            changed
        }
    }

    #[test]
    fn test_memo_new() {
        let view = RectView::new().fill(Color::BLUE).size(100.0, 50.0);
        let memo = Memo::new(view);
        assert!(memo.view.fill.is_some());
    }

    #[test]
    fn test_memo_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let build_count = Arc::new(AtomicUsize::new(0));
        let rebuild_count = Arc::new(AtomicUsize::new(0));

        let view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let _element = view.build(&mut ctx);

        assert_eq!(build_count.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_memo_skips_rebuild_when_unchanged() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let build_count = Arc::new(AtomicUsize::new(0));
        let rebuild_count = Arc::new(AtomicUsize::new(0));

        // Build initial view
        let view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let mut element = view.build(&mut ctx);

        assert_eq!(build_count.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);

        // Rebuild with same value - should skip
        let same_view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let changed = same_view.rebuild(&mut element, &mut ctx);

        assert!(
            !changed,
            "Memo should report no change when view is unchanged"
        );
        assert_eq!(
            rebuild_count.load(Ordering::SeqCst),
            0,
            "Inner view should not be rebuilt"
        );
    }

    #[test]
    fn test_memo_rebuilds_when_changed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let build_count = Arc::new(AtomicUsize::new(0));
        let rebuild_count = Arc::new(AtomicUsize::new(0));

        // Build initial view
        let view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let mut element = view.build(&mut ctx);

        assert_eq!(build_count.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);

        // Rebuild with different value - should rebuild
        let changed_view = Memo::new(TrackingView::with_counters(
            100,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let changed = changed_view.rebuild(&mut element, &mut ctx);

        assert!(changed, "Memo should report change when view value differs");
        assert_eq!(
            rebuild_count.load(Ordering::SeqCst),
            1,
            "Inner view should be rebuilt"
        );
    }

    #[test]
    fn test_memo_value_change_rebuilds_clean_dirty_tracked_child() {
        #[derive(Clone)]
        struct DirtyTrackedView {
            value: i32,
            rebuild_count: Arc<AtomicUsize>,
        }

        impl PartialEq for DirtyTrackedView {
            fn eq(&self, other: &Self) -> bool {
                self.value == other.value
            }
        }

        struct DirtyTrackedElement {
            value: i32,
            rebuild_count: Arc<AtomicUsize>,
            dirty: DirtyFlags,
            id: ElementId,
        }

        impl View for DirtyTrackedView {
            type Element = DirtyTrackedElement;

            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                DirtyTrackedElement {
                    value: self.value,
                    rebuild_count: self.rebuild_count.clone(),
                    dirty: DirtyFlags::default(),
                    id: ElementId::new(),
                }
            }

            fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                element.rebuild_count.fetch_add(1, Ordering::SeqCst);
                let changed = element.value != self.value;
                element.value = self.value;
                changed
            }
        }

        impl Element for DirtyTrackedElement {
            fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                Size::ZERO
            }

            fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

            fn dirty_flags(&self) -> DirtyFlags {
                self.dirty
            }

            fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
                Some(&mut self.dirty)
            }

            fn element_id(&self) -> ElementId {
                self.id
            }
        }

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let rebuild_count = Arc::new(AtomicUsize::new(0));
        let view = Memo::new(DirtyTrackedView {
            value: 1,
            rebuild_count: rebuild_count.clone(),
        });
        let mut element = view.build(&mut ctx);

        let changed_view = Memo::new(DirtyTrackedView {
            value: 2,
            rebuild_count: rebuild_count.clone(),
        });
        let changed = changed_view.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_memo_caches_view_data() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Memo::new(TrackingView::new(42));
        let element = view.build(&mut ctx);

        assert_eq!(element.cached_view.value, 42);
    }

    #[test]
    fn test_memo_updates_cache_on_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Memo::new(TrackingView::new(42));
        let mut element = view.build(&mut ctx);

        assert_eq!(element.cached_view.value, 42);

        // Rebuild with new value
        let new_view = Memo::new(TrackingView::new(100));
        new_view.rebuild(&mut element, &mut ctx);

        assert_eq!(element.cached_view.value, 100);
    }

    #[test]
    fn test_memo_element_delegates_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Memo::new(TrackingView::new(50));
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // TrackingElement returns (value, value) as size
        assert_eq!(size, Size::new(50.0, 50.0));
    }

    #[test]
    fn test_memo_element_dirty_on_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Memo::new(TrackingView::new(42));
        let element = view.build(&mut ctx);

        // New elements should be marked as needing rebuild
        assert!(element.dirty.rebuild_needed());
    }

    #[test]
    fn test_memo_with_rect_view() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        // RectView implements PartialEq and Clone
        let view = Memo::new(RectView::new().fill(Color::RED).size(100.0, 50.0));
        let mut element = view.build(&mut ctx);

        // Rebuild with same view - should skip
        let same_view = Memo::new(RectView::new().fill(Color::RED).size(100.0, 50.0));
        let changed = same_view.rebuild(&mut element, &mut ctx);
        assert!(!changed);

        // Rebuild with different view - should rebuild
        let different_view = Memo::new(RectView::new().fill(Color::BLUE).size(100.0, 50.0));
        let changed = different_view.rebuild(&mut element, &mut ctx);
        assert!(changed);
    }

    #[test]
    fn test_memo_children_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Memo::new(TrackingView::new(42));
        let element = view.build(&mut ctx);

        // children() now exposes inner element
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn test_memo_children_mut_exposed() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = Memo::new(TrackingView::new(42));
        let mut element = view.build(&mut ctx);

        // children_mut() now exposes inner element
        assert_eq!(Element::children_mut(&mut element).len(), 1);
    }

    #[test]
    fn test_memo_cached_child_bounds() {
        use crate::layout::Rect;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = Memo::new(TrackingView::new(50));
        let mut element = view.build(&mut build_ctx);

        // Before layout, bounds are zero
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 1);
        assert_eq!(bounds[0], Rect::ZERO);

        // layout-v2: single-pass `layout` positions the inner child at the
        // wrapper's LOCAL origin (0,0) — the wrapper's own offset is applied
        // by its parent's transform, not stored here. (The old two-phase
        // `layout_children(10,20,…)` recorded the incoming bounds origin;
        // that phase is gone.) TrackingView(50) measures 50x50.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // cached_child_bounds should reflect the laid-out inner child.
        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 1);
        assert_eq!(bounds[0].origin.x, 0.0);
        assert_eq!(bounds[0].origin.y, 0.0);
        assert_eq!(bounds[0].size, Size::new(50.0, 50.0));
    }

    /// Regression test for the load-bearing comment at the top of
    /// `Memo::rebuild`: Memo deliberately calls `rebuild_any` on the inner
    /// view instead of `reconcile_any`, because `reconcile_any` would skip
    /// the rebuild when the inner element is "clean" (no `needs_rebuild`
    /// dirty flag). The bypass is what guarantees that a Memo value change
    /// actually rebuilds the inner element regardless of dirty state.
    ///
    /// Two halves to cover:
    /// - **Sibling-only churn:** rebuilding the parent with the same
    ///   `Memo` value must NOT rebuild the inner. (Mirrors the common case
    ///   where a sibling subtree is rebuilt and Memo's parent re-runs.)
    /// - **Memo value mutation against a clean inner:** rebuilding with a
    ///   new value while the inner element's dirty flags are explicitly
    ///   cleared MUST still rebuild the inner. (A future refactor that
    ///   replaces `rebuild_any` with `reconcile_any` would silently regress
    ///   this — `reconcile_any` would short-circuit on the clean flag.)
    #[test]
    fn memo_value_change_rebuilds_inner_even_when_inner_dirty_flags_are_clean() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let build_count = Arc::new(AtomicUsize::new(0));
        let rebuild_count = Arc::new(AtomicUsize::new(0));

        let view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let mut element = view.build(&mut ctx);

        // Half 1: sibling-only churn → rebuild Memo with the same value.
        // Inner must NOT rebuild.
        let same_view = Memo::new(TrackingView::with_counters(
            42,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let changed = same_view.rebuild(&mut element, &mut ctx);
        assert!(!changed, "same-value rebuild should report no change");
        assert_eq!(
            rebuild_count.load(Ordering::SeqCst),
            0,
            "inner view must not be rebuilt when Memo value is unchanged",
        );

        // Force the inner element to look "clean" — this is the state
        // a `reconcile_any` would short-circuit on.
        if let Some(inner) = element.inner.first_mut()
            && let Some(flags) = inner.dirty_flags_mut()
        {
            flags.clear_all();
        }

        // Half 2: Memo value mutation against a clean inner. The bypass
        // (rebuild_any instead of reconcile_any) must rebuild anyway.
        let bumped = Memo::new(TrackingView::with_counters(
            100,
            build_count.clone(),
            rebuild_count.clone(),
        ));
        let changed = bumped.rebuild(&mut element, &mut ctx);
        assert!(changed, "value-change rebuild should report change");
        assert_eq!(
            rebuild_count.load(Ordering::SeqCst),
            1,
            "inner view MUST be rebuilt on Memo value change even when its \
             dirty flags were cleared — this is the rebuild_any bypass that \
             a future refactor must not regress",
        );
    }

    #[test]
    fn test_memo_mount_via_reconciler() {
        use crate::lifecycle::MountContext;
        use crate::reconciler::Reconciler;
        use std::sync::atomic::AtomicU32;
        /// Create a test mount context
        fn test_mount_context() -> MountContext {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let h = crate::test_redraw::test_redraw_harness();
            MountContext::new(runtime.handle().clone(), h.scheduler)
        }

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut mount_ctx = test_mount_context();

        let mount_count = Arc::new(AtomicU32::new(0));

        struct MountTrackingView {
            mount_count: Arc<AtomicU32>,
        }

        struct MountTrackingElement {
            mount_count: Arc<AtomicU32>,
            id: ElementId,
        }

        impl PartialEq for MountTrackingView {
            fn eq(&self, _other: &Self) -> bool {
                true
            }
        }

        impl Clone for MountTrackingView {
            fn clone(&self) -> Self {
                Self {
                    mount_count: self.mount_count.clone(),
                }
            }
        }

        impl View for MountTrackingView {
            type Element = MountTrackingElement;

            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                MountTrackingElement {
                    mount_count: self.mount_count.clone(),
                    id: ElementId::new(),
                }
            }

            fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                false
            }
        }

        impl Element for MountTrackingElement {
            fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                Size::ZERO
            }

            fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

            fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
                Some(self)
            }

            fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
                Some(self)
            }

            fn element_id(&self) -> ElementId {
                self.id
            }
        }
        impl Lifecycle for MountTrackingElement {
            fn on_mount(&mut self, _ctx: &mut MountContext) {
                self.mount_count
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }

        let view = Memo::new(MountTrackingView {
            mount_count: mount_count.clone(),
        });
        let mut element = view.build(&mut ctx);

        // Use Reconciler::mount_tree to mount (traverses children via children())
        Reconciler::mount_tree(&mut element, &mut mount_ctx);

        // The inner element should have been mounted
        assert_eq!(mount_count.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // --- Audit C-002 / C-003 fixtures -------------------------------
    // A dirty-TRACKED probe leaf: unlike `TrackingElement` above it
    // opts into dirty flags, so the reconciler's dirty-skip applies to
    // it — the precondition for both Memo defects. It also records the
    // BuildContext's current element id at every rebuild, so tests can
    // pin which element the framework attributes state/subscriptions
    // to during a Memo-driven rebuild.

    #[derive(Debug, Clone)]
    struct DirtyProbeView {
        value: i32,
        rebuild_count: Arc<AtomicUsize>,
        rebuild_ids: Arc<std::sync::Mutex<Vec<Option<ElementId>>>>,
    }

    impl PartialEq for DirtyProbeView {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl DirtyProbeView {
        fn new(value: i32) -> Self {
            Self {
                value,
                rebuild_count: Arc::new(AtomicUsize::new(0)),
                rebuild_ids: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    struct DirtyProbeElement {
        id: ElementId,
        value: i32,
        dirty: DirtyFlags,
    }

    impl Element for DirtyProbeElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
    }

    impl View for DirtyProbeView {
        type Element = DirtyProbeElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            DirtyProbeElement {
                id: ElementId::new(),
                value: self.value,
                dirty: DirtyFlags::needs_rebuild(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.rebuild_count.fetch_add(1, Ordering::SeqCst);
            self.rebuild_ids
                .lock()
                .unwrap()
                .push(ctx.current_element_id());
            let changed = element.value != self.value;
            element.value = self.value;
            changed
        }
    }

    /// A dirty-tracked container fixture that reconciles its single
    /// child through `Reconciler::reconcile_any_with_outcome`, exactly
    /// like production containers — so a clean child dirty-skips.
    #[derive(Debug, Clone)]
    struct WrapperProbeView(DirtyProbeView);

    impl PartialEq for WrapperProbeView {
        fn eq(&self, other: &Self) -> bool {
            self.0 == other.0
        }
    }

    struct WrapperProbeElement {
        id: ElementId,
        children: Vec<crate::component::ElementNode>,
        dirty: DirtyFlags,
    }

    impl Element for WrapperProbeElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn children(&self) -> &[crate::component::ElementNode] {
            &self.children
        }

        fn children_mut(&mut self) -> &mut [crate::component::ElementNode] {
            &mut self.children
        }

        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
    }

    impl View for WrapperProbeView {
        type Element = WrapperProbeElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            WrapperProbeElement {
                id: ElementId::new(),
                children: vec![self.0.build_any(ctx)],
                dirty: DirtyFlags::needs_rebuild(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            let child = element
                .children
                .first_mut()
                .expect("wrapper is built with one child");
            let (outcome, _matched) = crate::reconciler::Reconciler::reconcile_any_with_outcome(
                &self.0,
                child.as_mut(),
                ctx,
            );
            outcome.any_change()
        }
    }

    /// Audit C-002 (half 1): a state write inside an equal-valued Memo
    /// marks a descendant rebuild-dirty; the equal-value skip must
    /// still service that dirt or the subscriber's UI freezes forever.
    #[test]
    fn memo_equal_value_reconciles_dirty_descendants() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let probe = DirtyProbeView::new(7);
        let rebuild_count = probe.rebuild_count.clone();
        let mut element = Memo::new(probe.clone()).build(&mut ctx);

        // Steady state: inner is clean (post-first-frame).
        element
            .inner
            .first_mut()
            .and_then(|inner| inner.dirty_flags_mut())
            .expect("probe is dirty-tracked")
            .clear_all();

        // Sanity: an equal-value rebuild over a CLEAN inner stays a
        // pure skip.
        assert!(!Memo::new(probe.clone()).rebuild(&mut element, &mut ctx));
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 0);

        // A reactive write inside the memoized subtree marks the inner
        // rebuild-dirty (this is what the dirty-path index does).
        element
            .inner
            .first_mut()
            .and_then(|inner| inner.dirty_flags_mut())
            .expect("probe is dirty-tracked")
            .mark_rebuild();

        // Equal value again — but the dirty descendant MUST be serviced.
        let _ = Memo::new(probe.clone()).rebuild(&mut element, &mut ctx);
        assert_eq!(
            rebuild_count.load(Ordering::SeqCst),
            1,
            "a dirty descendant under an equal-valued Memo must be \
             reconciled — otherwise reactive state inside the memoized \
             subtree freezes forever (audit C-002)"
        );
        assert!(
            !element
                .inner
                .first_mut()
                .and_then(|inner| inner.dirty_flags_mut())
                .expect("probe is dirty-tracked")
                .any_rebuild_dirty(),
            "servicing the dirt must also clear it"
        );
    }

    /// Audit C-002 (half 2, birth latch): elements are born
    /// rebuild-dirty; the first equal-value reconcile after build must
    /// clear the inner subtree, or a static Memo subtree stays
    /// rebuild-dirty for life and every ancestor RepaintBoundary cache
    /// is permanently invalid.
    #[test]
    fn memo_subtree_goes_clean_after_first_equal_value_reconcile() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let probe = DirtyProbeView::new(7);
        let mut element = Memo::new(probe.clone()).build(&mut ctx);

        // First frame after build: same value.
        let _ = Memo::new(probe).rebuild(&mut element, &mut ctx);

        assert!(
            !element
                .inner
                .first_mut()
                .and_then(|inner| inner.dirty_flags_mut())
                .expect("probe is dirty-tracked")
                .any_rebuild_dirty(),
            "a freshly built Memo subtree must go clean after its first \
             reconcile — the birth latch defeats dirty-skip and ancestor \
             RepaintBoundary caches for the subtree's whole life \
             (audit C-002)"
        );
    }

    /// Audit C-003 (staleness half): after the first value change
    /// consumes the birth dirt, later value changes must still reach
    /// clean dirty-tracked grandchildren — the fresh views one level
    /// below the inner element must not be silently discarded.
    #[test]
    fn memo_value_change_reaches_clean_dirty_tracked_grandchild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let probe = DirtyProbeView::new(1);
        let grandchild_rebuilds = probe.rebuild_count.clone();
        let mut element = Memo::new(WrapperProbeView(probe)).build(&mut ctx);

        // Steady state: wrapper and grandchild both clean.
        {
            let wrapper = element.inner.first_mut().expect("memo has inner");
            for child in wrapper.as_element_mut().children_mut() {
                if let Some(flags) = child.dirty_flags_mut() {
                    flags.clear_all();
                }
            }
            if let Some(flags) = wrapper.dirty_flags_mut() {
                flags.clear_all();
            }
        }

        let before = grandchild_rebuilds.load(Ordering::SeqCst);
        // Value change at the grandchild: the Memo comparison sees it
        // (PartialEq flows through the wrapper), so the whole subtree
        // must be re-reconciled with the fresh views.
        let _ = Memo::new(WrapperProbeView(DirtyProbeView {
            value: 2,
            rebuild_count: grandchild_rebuilds.clone(),
            rebuild_ids: Arc::new(std::sync::Mutex::new(Vec::new())),
        }))
        .rebuild(&mut element, &mut ctx);

        assert!(
            grandchild_rebuilds.load(Ordering::SeqCst) > before,
            "a Memo value change must reach the clean dirty-tracked \
             grandchild — dirty-skip below the inner element silently \
             discards the fresh views otherwise (audit C-003)"
        );
    }

    /// Audit C-003 (attribution half): the inner rebuild must run with
    /// the BuildContext pointing at the INNER element's id — under the
    /// old `rebuild_any` bypass it kept pointing at the Memo (or its
    /// parent), so `use_state` slots and observable subscriptions were
    /// misattributed and state silently reset.
    #[test]
    fn memo_value_change_rebuilds_inner_under_inner_element_id() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let probe = DirtyProbeView::new(1);
        let rebuild_ids = probe.rebuild_ids.clone();
        let mut element = Memo::new(probe.clone()).build(&mut ctx);
        let inner_id = element
            .inner
            .first()
            .expect("memo has inner")
            .as_ref()
            .element_id();

        // Drive the Memo through the reconciler, as production does —
        // this sets the context's current element to the MEMO first.
        let changed = Memo::new(DirtyProbeView {
            value: 2,
            rebuild_count: probe.rebuild_count.clone(),
            rebuild_ids: rebuild_ids.clone(),
        });
        let (outcome, matched) = crate::reconciler::Reconciler::reconcile_any_with_outcome(
            &changed,
            &mut element,
            &mut ctx,
        );
        assert!(matched);
        assert!(outcome.any_change());

        let ids = rebuild_ids.lock().unwrap();
        assert_eq!(
            ids.last().copied().flatten(),
            Some(inner_id),
            "the inner rebuild must run under the inner element id so \
             use_state slots and observable subscriptions attach to the \
             right element (audit C-003); got {:?}",
            ids.last()
        );
    }

    /// For the A5 recompute-on-hit tests: `PartialEq` compares the key only
    /// and the element shows the other field, so an equal skip can hide a
    /// change.
    #[cfg(feature = "incremental-oracle")]
    #[derive(Debug, Clone)]
    struct Shown {
        key: i32,
        shown: i32,
    }

    #[cfg(feature = "incremental-oracle")]
    impl PartialEq for Shown {
        fn eq(&self, other: &Self) -> bool {
            self.key == other.key
        }
    }

    #[cfg(feature = "incremental-oracle")]
    impl View for Shown {
        type Element = TrackingElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackingElement {
                value: self.shown,
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            let changed = element.value != self.shown;
            element.value = self.shown;
            changed
        }
    }

    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_recompute_accepts_a_skip_that_hid_nothing() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Memo::new(Shown { key: 1, shown: 1 }).build(&mut ctx);

        crate::incremental_oracle::set_recompute_on_hit(true);
        let before = crate::incremental_oracle::checked_hits();
        let outcome = Memo::new(Shown { key: 1, shown: 1 }).rebuild_outcome(&mut element, &mut ctx);
        let after = crate::incremental_oracle::checked_hits();
        crate::incremental_oracle::set_recompute_on_hit(false);

        assert_eq!(outcome, RebuildOutcome::NoChange);
        assert_eq!(
            after.memo - before.memo,
            1,
            "the equal skip must have been recomputed"
        );
        assert_eq!(
            after.memo_dirty_inner - before.memo_dirty_inner,
            0,
            "an untracked inner is the clean arm"
        );
    }

    /// For the A5 restore test: an equal-comparable view whose element is a
    /// dirty-tracked container with dirty-tracked children (a `VStack` of
    /// two `RectView`s), so the recompute's forced marks reach real flags.
    #[cfg(feature = "incremental-oracle")]
    #[derive(Debug, Clone, PartialEq)]
    struct Swatches {
        key: i32,
    }

    #[cfg(feature = "incremental-oracle")]
    impl Swatches {
        fn stack(&self) -> crate::component::layout::VStack<(RectView, RectView)> {
            crate::component::layout::VStack::new((
                RectView::filled(Color::RED).size(4.0, 4.0),
                RectView::filled(Color::BLUE).size(4.0 + self.key as f32, 4.0),
            ))
        }
    }

    #[cfg(feature = "incremental-oracle")]
    impl View for Swatches {
        type Element = crate::component::layout::VStackElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            self.stack().build(ctx)
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.stack().rebuild(element, ctx)
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> RebuildOutcome {
            self.stack().rebuild_outcome(element, ctx)
        }
    }

    /// Every element's flags below `element`, in pre-order.
    #[cfg(feature = "incremental-oracle")]
    fn subtree_flags(
        element: &dyn crate::component::AnyElement,
        out: &mut Vec<Option<DirtyFlags>>,
    ) {
        out.push(Some(element.dirty_flags()));
        for child in element.children() {
            subtree_flags(child.as_element(), out);
        }
    }

    /// Clear every flag below `element`: a laid-out, painted subtree.
    #[cfg(feature = "incremental-oracle")]
    fn clear_subtree_flags(element: &mut dyn crate::component::AnyElement) {
        if let Some(flags) = element.dirty_flags_mut() {
            *flags = DirtyFlags::new();
        }
        for child in element.children_mut() {
            clear_subtree_flags(child.as_element_mut());
        }
    }

    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_recompute_puts_back_the_inner_subtree_dirty_flags() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Memo::new(Swatches { key: 1 }).build(&mut ctx);
        let inner = element.inner.first_mut().expect("Memo has its inner");
        clear_subtree_flags(inner.as_element_mut());
        let mut before = Vec::new();
        subtree_flags(inner.as_element(), &mut before);
        assert_eq!(before.len(), 3, "a stack and its two rects");
        assert!(before.iter().all(|flags| *flags == Some(DirtyFlags::new())));
        // What the recompute's forced reconcile leaves behind when nothing
        // puts the flags back: the subtree dirty for layout and paint.
        let mut probe = Swatches { key: 1 }.build(&mut ctx);
        clear_subtree_flags(&mut probe);
        Reconciler::mark_tree_dirty(&mut probe);
        let _ = Reconciler::reconcile_any_with_outcome(&Swatches { key: 1 }, &mut probe, &mut ctx);
        let mut forced = Vec::new();
        subtree_flags(&probe, &mut forced);
        assert_ne!(
            forced, before,
            "the forced reconcile must leave marks to undo"
        );

        crate::incremental_oracle::set_recompute_on_hit(true);
        let checked_before = crate::incremental_oracle::checked_hits();
        let outcome = Memo::new(Swatches { key: 1 }).rebuild_outcome(&mut element, &mut ctx);
        let checked_after = crate::incremental_oracle::checked_hits();
        crate::incremental_oracle::set_recompute_on_hit(false);

        assert_eq!(outcome, RebuildOutcome::NoChange);
        assert_eq!(
            checked_after.memo - checked_before.memo,
            1,
            "the equal skip must have been recomputed"
        );
        assert_eq!(
            checked_after.memo_dirty_inner - checked_before.memo_dirty_inner,
            0,
            "a clean inner is the clean arm"
        );
        let mut after = Vec::new();
        subtree_flags(element.inner[0].as_element(), &mut after);
        assert_eq!(
            after, before,
            "the recompute must put back the flags its forced reconcile set"
        );
    }

    #[cfg(feature = "incremental-oracle")]
    #[test]
    #[should_panic(expected = "stale Memo")]
    fn oracle_recompute_reports_a_skip_that_hid_a_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Memo::new(Shown { key: 1, shown: 1 }).build(&mut ctx);

        crate::incremental_oracle::set_recompute_on_hit(true);
        // Equal by key, so the skip is taken; the shown field changed.
        let _ = Memo::new(Shown { key: 1, shown: 2 }).rebuild_outcome(&mut element, &mut ctx);
    }

    /// For the A5 dirty-inner tests: equal by `key`, and the second rect of
    /// its `VStack` shows `shown`, so an equal skip can hide a change in a
    /// clean child while a dirty sibling is reconciled.
    #[cfg(feature = "incremental-oracle")]
    #[derive(Debug, Clone)]
    struct KeyedSwatches {
        key: i32,
        shown: i32,
    }

    #[cfg(feature = "incremental-oracle")]
    impl PartialEq for KeyedSwatches {
        fn eq(&self, other: &Self) -> bool {
            self.key == other.key
        }
    }

    #[cfg(feature = "incremental-oracle")]
    impl KeyedSwatches {
        fn stack(&self) -> crate::component::layout::VStack<(RectView, RectView)> {
            crate::component::layout::VStack::new((
                RectView::filled(Color::RED).size(4.0, 4.0),
                RectView::filled(Color::BLUE).size(4.0 + self.shown as f32, 4.0),
            ))
        }
    }

    #[cfg(feature = "incremental-oracle")]
    impl View for KeyedSwatches {
        type Element = crate::component::layout::VStackElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            self.stack().build(ctx)
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.stack().rebuild(element, ctx)
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> RebuildOutcome {
            self.stack().rebuild_outcome(element, ctx)
        }
    }

    /// A `Memo<KeyedSwatches>` whose inner stack is clean except its first
    /// rect, which is rebuild-dirty: the state a reactive write inside the
    /// memoized subtree leaves (a dirty path, not a whole-subtree mark).
    #[cfg(feature = "incremental-oracle")]
    fn memo_with_one_dirty_child(ctx: &mut BuildContext) -> MemoElement<KeyedSwatches> {
        let mut element = Memo::new(KeyedSwatches { key: 1, shown: 1 }).build(ctx);
        let inner = element.inner.first_mut().expect("Memo has its inner");
        clear_subtree_flags(inner.as_element_mut());
        inner
            .as_element_mut()
            .children_mut()
            .first_mut()
            .expect("the stack's first rect")
            .dirty_flags_mut()
            .expect("a rect tracks its dirty flags")
            .mark_rebuild();
        inner
            .dirty_flags_mut()
            .expect("a stack tracks its dirty flags")
            .mark_descendant_dirty();
        element
    }

    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_recompute_checks_the_dirty_inner_skip() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = memo_with_one_dirty_child(&mut ctx);

        crate::incremental_oracle::set_recompute_on_hit(true);
        let before = crate::incremental_oracle::checked_hits();
        let outcome =
            Memo::new(KeyedSwatches { key: 1, shown: 1 }).rebuild_outcome(&mut element, &mut ctx);
        let after = crate::incremental_oracle::checked_hits();
        crate::incremental_oracle::set_recompute_on_hit(false);

        assert_eq!(outcome, RebuildOutcome::NoChange);
        assert_eq!(
            after.memo - before.memo,
            1,
            "an equal skip whose inner had a dirty child must be recomputed too"
        );
        assert_eq!(
            after.memo_dirty_inner - before.memo_dirty_inner,
            1,
            "and counted as the dirty-inner arm"
        );
    }

    /// For the A5 nesting test: an equal view whose inner stack holds a
    /// plain rect and a memoized one, so a memo recompute's forced pass
    /// meets a nested memo.
    #[cfg(feature = "incremental-oracle")]
    #[derive(Debug, Clone, PartialEq)]
    struct Nested {
        key: i32,
    }

    #[cfg(feature = "incremental-oracle")]
    impl Nested {
        fn stack(&self) -> crate::component::layout::VStack<(RectView, Memo<RectView>)> {
            crate::component::layout::VStack::new((
                RectView::filled(Color::RED).size(4.0, 4.0),
                Memo::new(RectView::filled(Color::BLUE).size(4.0 + self.key as f32, 4.0)),
            ))
        }
    }

    #[cfg(feature = "incremental-oracle")]
    impl View for Nested {
        type Element = crate::component::layout::VStackElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            self.stack().build(ctx)
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.stack().rebuild(element, ctx)
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> RebuildOutcome {
            self.stack().rebuild_outcome(element, ctx)
        }
    }

    /// The dirty-inner count names the arm kui took, so a memo met inside
    /// another memo's forced pass (whose inner the pass marked dirty) is
    /// checked and counted as a memo hit, never as a dirty-inner one.
    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_recompute_counts_the_dirty_inner_arm_kui_took_only() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = Memo::new(Nested { key: 1 }).build(&mut ctx);
        let inner = element.inner.first_mut().expect("Memo has its inner");
        clear_subtree_flags(inner.as_element_mut());

        crate::incremental_oracle::set_recompute_on_hit(true);
        let _ = crate::incremental_oracle::take_checked_memo_dirty_inner_ids();
        // Clean arm: the outer check's forced pass reaches the nested memo.
        let before = crate::incremental_oracle::checked_hits();
        let outcome = Memo::new(Nested { key: 1 }).rebuild_outcome(&mut element, &mut ctx);
        let clean = crate::incremental_oracle::checked_hits();
        let clean_ids = crate::incremental_oracle::take_checked_memo_dirty_inner_ids();
        // Dirty arm: one plain rect dirty, as a reactive write leaves it.
        let inner = element.inner.first_mut().expect("Memo has its inner");
        clear_subtree_flags(inner.as_element_mut());
        inner
            .as_element_mut()
            .children_mut()
            .first_mut()
            .expect("the stack's first rect")
            .dirty_flags_mut()
            .expect("a rect tracks its dirty flags")
            .mark_rebuild();
        inner
            .dirty_flags_mut()
            .expect("a stack tracks its dirty flags")
            .mark_descendant_dirty();
        let dirty_outcome = Memo::new(Nested { key: 1 }).rebuild_outcome(&mut element, &mut ctx);
        let dirty = crate::incremental_oracle::checked_hits();
        let dirty_ids = crate::incremental_oracle::take_checked_memo_dirty_inner_ids();
        crate::incremental_oracle::set_recompute_on_hit(false);

        assert_eq!(outcome, RebuildOutcome::NoChange);
        assert_eq!(dirty_outcome, RebuildOutcome::NoChange);
        assert!(
            clean.memo - before.memo >= 2,
            "the outer skip and the nested one are both checked ({} checks)",
            clean.memo - before.memo
        );
        assert_eq!(
            clean.memo_dirty_inner - before.memo_dirty_inner,
            0,
            "the nested memo's inner was dirty only because the forced pass marked it"
        );
        assert_eq!(
            dirty.memo_dirty_inner - clean.memo_dirty_inner,
            1,
            "the outer skip took the dirty-inner arm; the nested check does not count"
        );
        assert!(
            clean_ids.is_empty(),
            "no dirty-inner skip to name: {clean_ids:?}"
        );
        assert_eq!(
            dirty_ids,
            vec![element.id],
            "the dirty-inner skip is named by the outer memo, the one kui skipped"
        );
    }

    #[cfg(feature = "incremental-oracle")]
    #[test]
    #[should_panic(expected = "stale Memo")]
    fn oracle_recompute_reports_a_dirty_inner_skip_that_hid_a_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = memo_with_one_dirty_child(&mut ctx);

        crate::incremental_oracle::set_recompute_on_hit(true);
        // Equal by key: the dirty first rect is reconciled, the clean second
        // one is dirty-skipped and keeps showing 1 where the view says 2.
        let _ =
            Memo::new(KeyedSwatches { key: 1, shown: 2 }).rebuild_outcome(&mut element, &mut ctx);
    }
}
