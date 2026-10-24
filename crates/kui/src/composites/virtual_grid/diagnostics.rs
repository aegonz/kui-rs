#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use std::sync::Arc;
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
use parking_lot::Mutex;

use super::identity::GridIdentityError;

/// Side-effect-free per-grid diagnostic snapshot.
#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct GridDiagnosticsSnapshot {
    pub realized_cells: usize,
    pub mounts: usize,
    pub unmounts: usize,
    pub reconciled_cells: usize,
    pub window_queries: usize,
    pub metric_nodes_visited: usize,
    pub full_window_resets: usize,
    pub range_updates: usize,
    pub duplicate_identities: usize,
    pub latest_duplicate_error: Option<GridIdentityError>,
    /// `layout_child` calls on realized cells, summed over every layout.
    pub cell_layouts: usize,
    /// Layouts that realized the visible window before any overscan. Nothing
    /// records it yet, so it reads zero.
    pub visible_first_frames: usize,
    /// Overscan widenings deferred to a later frame. Nothing records it yet,
    /// so it reads zero.
    pub overscan_deferred: usize,
    /// Realized cells described again by a dirty mark or a forced
    /// re-describe pass. Nothing records it yet, so it reads zero.
    pub redescribed_cells: usize,
}

/// Per-grid counters. The production configuration is zero-sized; atomics are
/// compiled only for tests and benchmark introspection.
#[derive(Clone, Default)]
pub(crate) struct GridDiagnostics {
    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    inner: Arc<GridDiagnosticsInner>,
}

#[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
#[derive(Default)]
struct GridDiagnosticsInner {
    realized_cells: AtomicUsize,
    mounts: AtomicUsize,
    unmounts: AtomicUsize,
    reconciled_cells: AtomicUsize,
    window_queries: AtomicUsize,
    metric_nodes_visited: AtomicUsize,
    full_window_resets: AtomicUsize,
    range_updates: AtomicUsize,
    duplicate_identities: AtomicUsize,
    cell_layouts: AtomicUsize,
    visible_first_frames: AtomicUsize,
    overscan_deferred: AtomicUsize,
    redescribed_cells: AtomicUsize,
    latest_duplicate_error: Mutex<Option<GridIdentityError>>,
}

impl GridDiagnostics {
    pub(crate) fn set_realized_cells(&self, count: usize) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.inner.realized_cells.store(count, Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = count;
    }

    pub(crate) fn note_mounts(&self, count: usize) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.inner.mounts.fetch_add(count, Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = count;
    }

    pub(crate) fn note_unmounts(&self, count: usize) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.inner.unmounts.fetch_add(count, Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = count;
    }

    pub(crate) fn note_reconciled(&self, count: usize) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.inner
            .reconciled_cells
            .fetch_add(count, Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = count;
    }

    pub(crate) fn note_cell_layouts(&self, count: usize) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        self.inner.cell_layouts.fetch_add(count, Ordering::Relaxed);
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = count;
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn note_window_query(&self, metric_nodes_visited: usize) {
        self.inner.window_queries.fetch_add(1, Ordering::Relaxed);
        self.inner
            .metric_nodes_visited
            .fetch_add(metric_nodes_visited, Ordering::Relaxed);
    }

    pub(crate) fn note_content_update(&self, reset: bool) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        if reset {
            self.inner
                .full_window_resets
                .fetch_add(1, Ordering::Relaxed);
        } else {
            self.inner.range_updates.fetch_add(1, Ordering::Relaxed);
        }
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = reset;
    }

    pub(crate) fn note_duplicate(&self, error: GridIdentityError) {
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.inner
                .duplicate_identities
                .fetch_add(1, Ordering::Relaxed);
            *self.inner.latest_duplicate_error.lock() = Some(error);
        }
        #[cfg(not(any(test, feature = "test-introspection", feature = "bench-internals")))]
        let _ = error;
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    pub(crate) fn snapshot(&self) -> GridDiagnosticsSnapshot {
        GridDiagnosticsSnapshot {
            realized_cells: self.inner.realized_cells.load(Ordering::Relaxed),
            mounts: self.inner.mounts.load(Ordering::Relaxed),
            unmounts: self.inner.unmounts.load(Ordering::Relaxed),
            reconciled_cells: self.inner.reconciled_cells.load(Ordering::Relaxed),
            window_queries: self.inner.window_queries.load(Ordering::Relaxed),
            metric_nodes_visited: self.inner.metric_nodes_visited.load(Ordering::Relaxed),
            full_window_resets: self.inner.full_window_resets.load(Ordering::Relaxed),
            range_updates: self.inner.range_updates.load(Ordering::Relaxed),
            duplicate_identities: self.inner.duplicate_identities.load(Ordering::Relaxed),
            latest_duplicate_error: self.inner.latest_duplicate_error.lock().clone(),
            cell_layouts: self.inner.cell_layouts.load(Ordering::Relaxed),
            visible_first_frames: self.inner.visible_first_frames.load(Ordering::Relaxed),
            overscan_deferred: self.inner.overscan_deferred.load(Ordering::Relaxed),
            redescribed_cells: self.inner.redescribed_cells.load(Ordering::Relaxed),
        }
    }
}
