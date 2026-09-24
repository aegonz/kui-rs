//! Dirty-flag observation.
//!
//! [`DirtyObserver`] lets tests assert which elements were marked dirty by a
//! state mutation — independently of the production rebuild loop, which
//! drains the registry on every pump and would otherwise leave the test
//! with nothing to read.
//!
//! ## Mechanism
//!
//! The harness owns a list of observer accumulator buffers. Just before
//! every [`ViewContainer::rebuild`](kui::view_host::ViewContainer::rebuild)
//! call inside [`Harness::pump`](crate::Harness::pump), it snapshots the
//! current dirty set and unions it into every live observer. After
//! `rebuild` drains the registry, the observer still holds the
//! accumulated history.
//!
//! ## Lifetime
//!
//! Observer buffers are kept by [`std::sync::Weak`] inside the harness,
//! so dropping a [`DirtyObserver`] removes it from the dispatch list at
//! the next pump without needing an explicit handle.
//!
//! ## Threading
//!
//! All operations are synchronous and run on the harness's owning
//! thread. The internal `Mutex` guards against potential parallel
//! observers in v1.1 (e.g., one per test fixture).

use std::sync::{Arc, Mutex};

use kui::interaction::ElementId;
use rustc_hash::FxHashSet;

/// Accumulated dirty-element observer attached to a [`crate::Harness`].
///
/// Returned by [`Harness::observe_dirty`](crate::Harness::observe_dirty).
/// Cloning is cheap — both handles share the same accumulator, so two
/// references to the same observer see the same data.
#[derive(Debug, Clone)]
pub struct DirtyObserver {
    pub(crate) accumulated: Arc<Mutex<FxHashSet<ElementId>>>,
}

impl DirtyObserver {
    /// Set of element ids that were marked dirty since this observer was
    /// created (or since the last [`Self::reset`] call), regardless of
    /// whether the rebuild loop has since drained the framework's
    /// internal dirty registry.
    #[must_use]
    pub fn newly_dirty(&self) -> FxHashSet<ElementId> {
        self.accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .clone()
    }

    /// Number of distinct ids that have been marked dirty since
    /// construction / last reset.
    #[must_use]
    pub fn count(&self) -> usize {
        self.accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .len()
    }

    /// True when no element has been marked dirty since construction /
    /// last reset.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .is_empty()
    }

    /// True when `id` is in the accumulated dirty set.
    #[must_use]
    pub fn contains(&self, id: ElementId) -> bool {
        self.accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .contains(&id)
    }

    /// Clear the accumulator. After this call the observer behaves as if
    /// it had just been constructed — useful for slicing a test into
    /// phases ("nothing dirty yet, then click, then assert which
    /// elements turned dirty").
    pub fn reset(&self) {
        self.accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .clear();
    }

    /// Assert that nothing has been marked dirty since construction /
    /// last reset.
    ///
    /// # Panics
    ///
    /// Panics with the accumulated set when it is not empty.
    pub fn assert_clean(&self) {
        let snap = self
            .accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .clone();
        assert!(
            snap.is_empty(),
            "kui-test: DirtyObserver expected no dirty ids, saw {snap:?}",
        );
    }

    /// Assert that `id` was marked dirty since construction / last
    /// reset.
    ///
    /// # Panics
    ///
    /// Panics with the actual accumulated set when `id` is absent.
    pub fn assert_contains(&self, id: ElementId) {
        let snap = self
            .accumulated
            .lock()
            .expect("DirtyObserver mutex poisoned")
            .clone();
        assert!(
            snap.contains(&id),
            "kui-test: DirtyObserver expected {id:?} to be dirty, saw {snap:?}",
        );
    }
}
