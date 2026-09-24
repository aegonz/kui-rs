//! [`ToastCenter`] — the public, thread-safe entry point for emitting toasts.

use std::sync::Arc;

use parking_lot::Mutex;
use rustc_hash::FxHashMap;
use tokio::sync::{broadcast, mpsc};

use crate::backend::{
    BackendCapabilities, BackendEvent, PreparedToast, PresentContext, ToastBackend,
};
use crate::handle::ToastHandle;
use crate::id::{ToastId, ToastIdGenerator};
use crate::permission::PermissionStatus;
use crate::pump;
use crate::toast::{DismissReason, Toast, ToastEvent};

/// Capacity of the broadcast channel returned by
/// [`ToastCenter::events`]. Slow consumers older than this many events are
/// lagged (see `tokio::sync::broadcast`).
const EVENTS_BROADCAST_CAPACITY: usize = 256;

/// Capacity of the mpsc channel backends push events into. Backends use
/// `try_send`, so overflow drops the event with a `tracing::warn`. Sized to
/// comfortably absorb burst-y delegate callbacks while staying bounded.
const BACKEND_EVENTS_CAPACITY: usize = 256;

type DismissCallback = Arc<dyn Fn(DismissReason) + Send + Sync + 'static>;

/// Internal record kept per active toast.
struct ActiveToast {
    on_dismiss: Option<DismissCallback>,
    group_id: Option<String>,
    /// Reason set by the center when *it* initiated dismissal. Overrides the
    /// reason the backend reports.
    pending_reason: Option<DismissReason>,
}

/// Shared inner state of the center. Held behind `Arc` by [`ToastCenter`] and
/// referenced via `Weak` by [`ToastHandle`]s.
pub struct ToastCenterInner {
    backend: Box<dyn ToastBackend>,
    runtime: tokio::runtime::Handle,
    events_tx: mpsc::Sender<BackendEvent>,
    broadcast_tx: broadcast::Sender<ToastEvent>,
    ids: ToastIdGenerator,
    active: Mutex<FxHashMap<ToastId, ActiveToast>>,
    /// Holds the spawned pump task so we can abort it on drop.
    pump: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl ToastCenterInner {
    /// True if the toast is still tracked by the center.
    pub(crate) fn contains(&self, id: ToastId) -> bool {
        self.active.lock().contains_key(&id)
    }

    /// Remove the active record and return its dismiss callback, if any.
    pub(crate) fn remove(&self, id: ToastId) -> Option<DismissCallback> {
        self.active.lock().remove(&id).and_then(|a| a.on_dismiss)
    }

    /// Take the center-set pending reason override, if any.
    pub(crate) fn take_pending_reason(&self, id: ToastId) -> Option<DismissReason> {
        self.active
            .lock()
            .get_mut(&id)
            .and_then(|a| a.pending_reason.take())
    }

    /// Public dismiss path used by [`ToastHandle`] and the center.
    pub(crate) fn dismiss(self: &Arc<Self>, id: ToastId) {
        // Mark intent so the pump overrides the backend's reported reason.
        if let Some(active) = self.active.lock().get_mut(&id) {
            if active.pending_reason.is_none() {
                active.pending_reason = Some(DismissReason::Programmatic);
            }
        } else {
            return;
        }
        self.backend.dismiss(id);
    }
}

impl Drop for ToastCenterInner {
    fn drop(&mut self) {
        let task = self.pump.lock().take();
        if let Some(handle) = task {
            handle.abort();
        }
    }
}

/// Public, cloneable handle to the toast subsystem.
///
/// Build one with [`ToastCenter::with_backend`] (or higher-level constructors
/// in the `select` / `in_app` / `macos` modules), inject it into the
/// framework's environment, and call [`Self::present`] from anywhere.
#[derive(Clone)]
pub struct ToastCenter {
    inner: Arc<ToastCenterInner>,
}

impl ToastCenter {
    /// Build a center wired to a specific backend.
    ///
    /// `runtime` is the tokio handle the center will spawn its event-pump
    /// task on. Backends pushed events into the same runtime.
    #[must_use]
    pub fn with_backend(runtime: tokio::runtime::Handle, backend: Box<dyn ToastBackend>) -> Self {
        let (events_tx, events_rx) = mpsc::channel(BACKEND_EVENTS_CAPACITY);
        let (broadcast_tx, _) = broadcast::channel(EVENTS_BROADCAST_CAPACITY);
        let inner = Arc::new(ToastCenterInner {
            backend,
            runtime: runtime.clone(),
            events_tx,
            broadcast_tx: broadcast_tx.clone(),
            ids: ToastIdGenerator::new(),
            active: Mutex::new(FxHashMap::default()),
            pump: Mutex::new(None),
        });
        let pump_handle = pump::spawn(&runtime, inner.clone(), events_rx, broadcast_tx);
        *inner.pump.lock() = Some(pump_handle);
        Self { inner }
    }

    /// Present a toast and return a handle.
    ///
    /// If the toast carries a `group_id` that matches an already-active toast,
    /// the prior toast is dismissed with [`DismissReason::Replaced`].
    pub fn present(&self, toast: Toast) -> ToastHandle {
        let id = self.inner.ids.next();

        let prepared = PreparedToast {
            id,
            title: toast.title,
            body: toast.body,
            icon: toast.icon,
            severity: toast.severity,
            duration: toast.duration,
            position_hint: toast.position_hint,
            actions: Arc::from(toast.actions),
            group_id: toast.group_id.clone(),
        };

        // Group dedup: collect prior ids first so we don't hold the active
        // lock across the backend.dismiss call.
        let to_replace: Vec<ToastId> = if let Some(group) = &toast.group_id {
            let mut active = self.inner.active.lock();
            let prior: Vec<ToastId> = active
                .iter()
                .filter_map(|(prior_id, entry)| {
                    if entry.group_id.as_deref() == Some(group) {
                        Some(*prior_id)
                    } else {
                        None
                    }
                })
                .collect();
            for prior_id in &prior {
                if let Some(entry) = active.get_mut(prior_id) {
                    entry.pending_reason = Some(DismissReason::Replaced { by: id });
                }
            }
            prior
        } else {
            Vec::new()
        };

        // Insert the new toast before dismissing the old one — guarantees the
        // pump always finds it when the backend echoes `Dismissed`.
        self.inner.active.lock().insert(
            id,
            ActiveToast {
                on_dismiss: toast.on_dismiss,
                group_id: toast.group_id,
                pending_reason: None,
            },
        );

        for prior_id in to_replace {
            self.inner.backend.dismiss(prior_id);
        }

        let ctx = PresentContext {
            events_tx: self.inner.events_tx.clone(),
            runtime: self.inner.runtime.clone(),
        };
        self.inner.backend.present(ctx, prepared);

        ToastHandle::new(id, Arc::downgrade(&self.inner))
    }

    /// Programmatically dismiss a toast.
    pub fn dismiss(&self, handle: &ToastHandle) {
        ToastCenterInner::dismiss(&self.inner, handle.id());
    }

    /// Dismiss every active toast.
    pub fn dismiss_all(&self) {
        let ids: Vec<ToastId> = {
            let mut active = self.inner.active.lock();
            for entry in active.values_mut() {
                if entry.pending_reason.is_none() {
                    entry.pending_reason = Some(DismissReason::Programmatic);
                }
            }
            active.keys().copied().collect()
        };
        for id in ids {
            self.inner.backend.dismiss(id);
        }
        // Belt-and-braces: also nudge the backend.
        self.inner.backend.dismiss_all();
    }

    /// Capability snapshot from the backing backend.
    #[must_use]
    pub fn capabilities(&self) -> BackendCapabilities {
        self.inner.backend.capabilities()
    }

    /// Subscribe to toast lifecycle events. Each call returns a fresh
    /// receiver; the broadcast channel is shared.
    #[must_use]
    pub fn events(&self) -> broadcast::Receiver<ToastEvent> {
        self.inner.broadcast_tx.subscribe()
    }

    /// Read the current permission state from the backend without prompting.
    pub async fn permission_status(&self) -> PermissionStatus {
        self.inner.backend.permission_status().await
    }

    /// Trigger an OS permission prompt and resolve to the new status.
    pub async fn request_permission(&self) -> PermissionStatus {
        self.inner.backend.request_permission().await
    }
}

impl std::fmt::Debug for ToastCenter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToastCenter")
            .field("capabilities", &self.inner.backend.capabilities())
            .field("active_count", &self.inner.active.lock().len())
            .finish()
    }
}
