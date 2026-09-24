//! `Lifecycle` capability trait — split off from [`Element`].
//!
//! The framework calls mount, unmount, and removal-transition hooks at
//! deterministic points in the element lifecycle. Most leaf elements
//! neither allocate resources at mount nor retain exiting children, so
//! the methods do not belong on the [`Element`](super::Element) trait
//! surface.
//!
//! Elements with mount-time setup (timers, async tasks, observers) or
//! retained-removal cleanup implement `Lifecycle` and return
//! `Some(self)` from
//! [`Element::as_lifecycle`](super::Element::as_lifecycle) /
//! [`Element::as_lifecycle_mut`](super::Element::as_lifecycle_mut).
//!
//! ## Children traversal contract
//!
//! The framework — through the [`AnyElement`](super::AnyElement) blanket
//! impl — already walks `children_mut()` recursively for
//! `prune_completed_removals`. A `Lifecycle` impl's
//! `prune_completed_removals` should only inspect *retained* children
//! (those held outside of [`Element::children_mut`](super::Element::children_mut),
//! e.g. exiting transition cells), not re-walk the regular subtree.

use crate::animation::Transaction;
use crate::lifecycle::{LifecycleContext, MountContext};

/// Lifecycle hooks for mount, unmount, and removal-transition handling.
pub trait Lifecycle: Send + 'static {
    /// Called once when the element is mounted into the tree.
    #[inline]
    fn on_mount(&mut self, _ctx: &mut MountContext) {}

    /// Called immediately before the framework starts unmounting this
    /// element's regular descendants.
    ///
    /// Most elements should use [`Self::on_unmount`]. This earlier seam is
    /// reserved for parent-owned resources whose continued presence could
    /// observe or route side effects produced by descendant unmount hooks.
    /// In particular, reactive boundaries detach their publisher edges here
    /// so a child cleanup write cannot enqueue a stale mark for the parent
    /// that is already leaving the tree.
    #[inline]
    fn on_unmounting_descendants(&mut self, _ctx: &LifecycleContext) {}

    /// Called once when the element is unmounted from the tree.
    ///
    /// The hook runs synchronously and must not block. The provided
    /// [`LifecycleContext`] exposes the framework's runtime via
    /// [`LifecycleContext::runtime`] for spawning async cleanup. Bare
    /// `tokio::spawn` also works because the reconciler enters the
    /// ambient runtime around lifecycle dispatch, but the typed
    /// access is preferred for clarity.
    ///
    /// # Cancellation pattern
    ///
    /// Three idioms compose with this hook, in priority order:
    ///
    /// 1. **Held [`crate::lifecycle::CancellableTask`]** — store the
    ///    task on the element and drop / cancel it in `on_unmount`
    ///    (or by `&mut self` replacement). Cancel-on-drop is automatic
    ///    and tracks naturally with the element's lifetime.
    /// 2. **[`crate::lifecycle::SpawnOnDrop`]** for fire-and-forget
    ///    cleanup that must outlive the element (graceful RPC close,
    ///    telemetry flush). Construct via
    ///    [`crate::lifecycle::RuntimeContext::spawn_detached_on_drop`];
    ///    the spawned future participates in
    ///    [`crate::lifecycle::RuntimeContext::in_flight_cleanup_count`]
    ///    so test harness drains can wait on it.
    /// 3. **Explicit `ctx.runtime().spawn(...)`** inside `on_unmount`.
    ///    For long-lived work, take `ctx.runtime().child_token()` and
    ///    `tokio::select!` on it so the spawned task observes app
    ///    shutdown.
    #[inline]
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {}

    /// Start a removal transition for this element if it supports one.
    #[inline]
    fn begin_removal_transition(
        &mut self,
        _transaction: Transaction,
        _ctx: &LifecycleContext,
    ) -> bool {
        false
    }

    /// Whether an active removal transition has finished.
    #[inline]
    fn removal_transition_complete(&self, _ctx: &LifecycleContext) -> bool {
        true
    }

    /// Prune retained removal-transition cells from this element.
    ///
    /// The framework already walks `children_mut()` recursively. Only
    /// override to drop retained exiting children that the regular
    /// children slice does not expose.
    #[inline]
    fn prune_completed_removals(&mut self, _ctx: &LifecycleContext) -> bool {
        false
    }
}
