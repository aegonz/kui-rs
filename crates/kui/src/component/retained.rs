//! Shared retained-removal storage for transition-capable containers.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use parking_lot::RwLock;

use crate::component::ElementNode;

use crate::animation::Transaction;
use crate::layout::{Rect, Size, Transform2D};
use crate::lifecycle::{LifecycleContext, RuntimeContext};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::StateStorage;

/// Process-global census of live retained-removal entries, summed across every
/// [`RetainedRemovals`] instance in the process.
///
/// `ViewContainer::layout` reads this (via [`any_retained_removals_live`]) to
/// skip the per-frame, O(tree) `prune_completed_removals` walk when nothing is
/// mid-exit-transition anywhere — the overwhelmingly common case.
///
/// Invariant: this equals the sum of `entries.len()` over all live
/// `RetainedRemovals`. It is maintained at the three (and only) sites that
/// mutate `entries`: a push in [`RetainedRemovals::retain_or_unmount`], each
/// remove in [`RetainedRemovals::prune_completed`], and the clear in
/// [`RetainedRemovals::unmount_all`]. **Under-counting is unsafe** — it would
/// strand an exit transition by skipping the prune walk while a removal is
/// still pending — so every `entries` mutation MUST keep this in sync.
/// Over-counting is merely a missed optimization (a fruitless walk).
static LIVE_RETAINED_REMOVALS: AtomicUsize = AtomicUsize::new(0);

/// Whether any [`RetainedRemovals`] currently holds a retained exit anywhere in
/// the process. One relaxed atomic load; used to gate the per-frame prune walk.
#[inline]
pub(crate) fn any_retained_removals_live() -> bool {
    LIVE_RETAINED_REMOVALS.load(Ordering::Relaxed) > 0
}

/// A child kept mounted after removal so its exit transition can complete.
struct RetainedRemoval {
    element: ElementNode,
    bounds: Rect,
}

/// Retained removal-transition children owned by a container element.
#[derive(Default)]
pub struct RetainedRemovals {
    entries: Vec<RetainedRemoval>,
    /// Stamped on first `retain_or_unmount`, used by `Drop` to dispatch
    /// `on_unmount` with the same runtime that drove the entry's
    /// retain — `Drop` itself has no caller-provided context.
    runtime: Option<RuntimeContext>,
    /// Stamped alongside `runtime` so the context-free `unmount_all` /
    /// `Drop` teardown still drops the retained subtrees' `use_state`
    /// slots from storage. `None` only when every retain came from a
    /// context without state support (legacy test fixtures).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
}

impl RetainedRemovals {
    /// Try to retain `element` for a removal transition, unmounting it if it
    /// does not support retained removal.
    pub fn retain_or_unmount(
        &mut self,
        mut element: ElementNode,
        bounds: Rect,
        transaction: Transaction,
        ctx: &LifecycleContext,
    ) -> bool {
        if self.runtime.is_none() {
            self.runtime = Some(ctx.runtime().clone());
        }
        if self.state_storage.is_none() {
            self.state_storage = ctx.state_storage().cloned();
        }
        if element.begin_removal_transition(transaction, ctx) {
            self.entries.push(RetainedRemoval { element, bounds });
            LIVE_RETAINED_REMOVALS.fetch_add(1, Ordering::Relaxed);
            true
        } else {
            // Same fallback discipline as `prune_completed`: a ctx without
            // storage still cleans up through the storage stamped by an
            // earlier retain.
            Reconciler::unmount_tree_with_cleanup(
                element.as_mut(),
                ctx.state_storage().or(self.state_storage.as_ref()),
                ctx.runtime(),
            );
            false
        }
    }

    /// Remove completed exits and unmount their trees.
    ///
    /// All completed entries are torn down in one batched lifecycle session.
    /// Each subtree releases only its own exact dependency leases; unrelated
    /// publishers are never scanned.
    pub fn prune_completed(&mut self, ctx: &LifecycleContext) -> bool {
        let mut completed: Vec<RetainedRemoval> = Vec::new();
        let mut index = 0;
        while index < self.entries.len() {
            if self.entries[index].element.removal_transition_complete(ctx) {
                completed.push(self.entries.remove(index));
                LIVE_RETAINED_REMOVALS.fetch_sub(1, Ordering::Relaxed);
            } else {
                index += 1;
            }
        }
        if completed.is_empty() {
            return false;
        }
        Reconciler::unmount_trees_with_cleanup(
            completed.iter_mut().map(|entry| entry.element.as_mut()),
            ctx.state_storage().or(self.state_storage.as_ref()),
            ctx.runtime(),
        );
        true
    }

    /// Number of retained exits.
    /// Whether any removed-but-retained children remain (mid exit-transition).
    /// Lets callers skip the per-frame `prune_completed` (and the
    /// `LifecycleContext` it needs) on the common path where nothing is exiting.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    /// Render retained exits at their last known local bounds.
    pub fn render(&self, ctx: &mut RenderContext) {
        for entry in &self.entries {
            ctx.push_transform(Transform2D::from_translation(entry.bounds.origin));
            entry.element.render_culled(ctx, entry.bounds.size);
            ctx.pop_transform();
        }
    }

    /// Render retained exits without an extra transform when the retained
    /// bounds are the caller's own local bounds.
    pub fn render_untranslated(&self, ctx: &mut RenderContext, size: Size) {
        for entry in &self.entries {
            entry.element.render(ctx, entry.bounds.size.max(size));
        }
    }

    /// Unmount all retained exits immediately.
    ///
    /// One batched lifecycle session for every retained tree. Reactive
    /// teardown remains proportional to the retained trees' live edges.
    pub fn unmount_all(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        let runtime = self
            .runtime
            .as_ref()
            .expect("retained entry present without a stamped runtime");
        Reconciler::unmount_trees_with_cleanup(
            self.entries.iter_mut().map(|entry| entry.element.as_mut()),
            self.state_storage.as_ref(),
            runtime,
        );
        LIVE_RETAINED_REMOVALS.fetch_sub(self.entries.len(), Ordering::Relaxed);
        self.entries.clear();
    }
}

impl Drop for RetainedRemovals {
    fn drop(&mut self) {
        self.unmount_all();
    }
}
