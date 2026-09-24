//! `OverlayProvider` capability trait — split off from [`Element`].
//!
//! Declarative overlay collection is opt-in. Most elements never produce
//! overlays, so the methods do not belong on the [`Element`](super::Element)
//! trait surface.
//!
//! Elements that produce or scope overlay collection implement
//! `OverlayProvider` and return `Some(self)` from
//! [`Element::as_overlay_provider`](super::Element::as_overlay_provider) /
//! [`Element::as_overlay_provider_mut`](super::Element::as_overlay_provider_mut).
//!
//! The framework keeps calling `element.collect_overlay_requests(..)` and
//! `element.allows_overlay_descendant_collection()` on `dyn AnyElement`;
//! those methods delegate through the projection so call sites stay unchanged.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use parking_lot::RwLock;
use rustc_hash::FxHashSet;

use crate::interaction::ElementId;
use crate::overlay::OverlayRequest;

/// Declarative overlay collection surface for an element.
///
/// Implement this trait on elements that publish overlay requests
/// (popovers, tooltips, menus, sheets) or that gate descendant collection.
pub trait OverlayProvider: Send + 'static {
    /// Collect declarative overlay requests from this element.
    ///
    /// Default does nothing — only elements that produce overlays override.
    #[inline]
    fn collect_overlay_requests(&self, _requests: &mut Vec<OverlayRequest>) {}

    /// Whether overlay collection should recurse into descendants.
    ///
    /// Default is `true`. An element that has already produced an overlay
    /// for itself can return `false` to stop the framework from also
    /// collecting from its children.
    #[inline]
    fn allows_overlay_descendant_collection(&self) -> bool {
        true
    }
}

/// Per-window registry of live overlay-provider element ids (audit
/// C-019).
///
/// Fed by the mount lifecycle: the framework's lifecycle wrapper
/// registers every element whose [`Element::as_overlay_provider`]
/// projection is `Some` on each mount walk that visits it (idempotent
/// set insert, so re-mount walks over already-mounted subtrees keep a
/// reattached provider registered). The `ViewContainer` resolves the
/// registered ids through its `id_to_path` index at overlay-sync time
/// instead of walking the whole element tree per frame.
///
/// There is deliberately NO unmount-side deregistration: threading a
/// handle through every `LifecycleContext` producer would touch far
/// more lifecycle plumbing than this cache warrants. Dead ids are
/// instead pruned by the container the first time they fail to resolve
/// — after a fresh `id_to_path` rebuild, an id absent from that map is
/// provably not reachable from the root (`ElementId`s are never
/// recycled), which is exactly the population the legacy full walk
/// could reach. Mounted-but-detached subtrees (retained exit
/// transitions) are invisible to the walk too, so pruning them keeps
/// walk parity; the only reattach path (scene switches) rebuilds and
/// remounts its subtree, which re-registers.
///
/// Everything is `Send + Sync`: the handle rides inside
/// [`MountContext`](crate::lifecycle::MountContext) clones retained by
/// lazy containers (LazyVStack / VirtualGrid) that mount rows at layout
/// time.
///
/// [`Element::as_overlay_provider`]: super::Element::as_overlay_provider
#[derive(Clone, Debug, Default)]
pub struct OverlayProviderRegistry {
    inner: Arc<RwLock<FxHashSet<ElementId>>>,
    sync_requested: Arc<AtomicBool>,
}

impl OverlayProviderRegistry {
    /// Create an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a live provider element. Idempotent.
    pub fn register(&self, id: ElementId) {
        self.inner.write().insert(id);
    }

    /// Whether no providers are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }

    /// Copy the registered ids into `out` (cleared first). Snapshot
    /// semantics: registrations that land during a collection pass
    /// (e.g. providers inside overlay content mounted by that same
    /// pass) are picked up by the next pass, matching the legacy walk
    /// (which also ran before those mounts).
    pub fn snapshot_into(&self, out: &mut Vec<ElementId>) {
        out.clear();
        out.extend(self.inner.read().iter().copied());
    }

    /// Drop every registered id for which `is_live` returns `false`.
    /// Called by the container after a fresh `id_to_path` rebuild, with
    /// membership in that map as the liveness oracle.
    pub fn retain_live(&self, mut is_live: impl FnMut(ElementId) -> bool) {
        self.inner.write().retain(|id| is_live(*id));
    }

    /// Request one declarative-overlay collection pass without dirtying the
    /// retained user tree. Clone-shared so timer-backed providers can wake the
    /// owning window through the registry captured at mount.
    pub fn request_sync(&self) {
        self.sync_requested.store(true, Ordering::Release);
    }

    /// Whether a provider-sync request is pending, without consuming it.
    ///
    /// Frame drivers use this to decide whether to enter [`ViewContainer::rebuild`];
    /// the rebuild remains the single owner that drains the one-shot request.
    ///
    /// [`ViewContainer::rebuild`]: crate::view_host::ViewContainer::rebuild
    #[must_use]
    pub fn sync_requested(&self) -> bool {
        self.sync_requested.load(Ordering::Acquire)
    }

    /// Atomically consume a pending provider-sync request.
    #[must_use]
    pub fn take_sync_requested(&self) -> bool {
        self.sync_requested.swap(false, Ordering::AcqRel)
    }
}

#[cfg(test)]
mod tests {
    use super::OverlayProviderRegistry;

    #[test]
    fn sync_request_is_shared_across_registry_clones_and_take_drains_once() {
        let registry = OverlayProviderRegistry::new();
        let clone = registry.clone();

        assert!(!registry.sync_requested());
        assert!(!registry.take_sync_requested());
        clone.request_sync();
        assert!(registry.sync_requested());
        assert!(clone.sync_requested());
        assert!(registry.take_sync_requested());
        assert!(!registry.sync_requested());
        assert!(!clone.take_sync_requested());
    }
}
