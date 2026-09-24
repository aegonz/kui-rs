//! Pump task that drains [`BackendEvent`]s and fans them out.
//!
//! The pump is the single owner of the per-toast `on_dismiss` callbacks and
//! the broadcast channel. Backends only `try_send` into the events channel
//! (lock-free, cross-thread); all visible state mutation happens here on the
//! tokio runtime.

use std::sync::Arc;

use tokio::sync::{broadcast, mpsc};

use crate::backend::BackendEvent;
use crate::center::ToastCenterInner;
use crate::toast::{DismissReason, ToastEvent};

/// Spawn the pump task and return a join handle (kept by the center for
/// shutdown).
pub(crate) fn spawn(
    runtime: &tokio::runtime::Handle,
    inner: Arc<ToastCenterInner>,
    mut events_rx: mpsc::Receiver<BackendEvent>,
    broadcast_tx: broadcast::Sender<ToastEvent>,
) -> tokio::task::JoinHandle<()> {
    runtime.spawn(async move {
        while let Some(event) = events_rx.recv().await {
            handle_event(&inner, &broadcast_tx, event);
        }
    })
}

fn handle_event(
    inner: &Arc<ToastCenterInner>,
    broadcast_tx: &broadcast::Sender<ToastEvent>,
    event: BackendEvent,
) {
    match event {
        BackendEvent::Presented(id) => {
            // Only forward if we still know about this toast (defensive
            // against backend echoes after the center already cleaned up).
            if inner.contains(id) {
                let _ = broadcast_tx.send(ToastEvent::Presented { id });
            }
        }
        BackendEvent::Dismissed(id, reason) => {
            // The center may have set a pending override (e.g. Replaced by
            // group dedup) — honor that over whatever the backend reported.
            let final_reason = inner.take_pending_reason(id).unwrap_or(reason);
            if let Some(callback) = inner.remove(id) {
                callback(final_reason.clone());
            }
            let _ = broadcast_tx.send(ToastEvent::Dismissed {
                id,
                reason: final_reason,
            });
        }
        BackendEvent::PermissionChanged(status) => {
            let _ = broadcast_tx.send(ToastEvent::PermissionChanged(status));
        }
        BackendEvent::Fault(fault) => {
            tracing::warn!(target: "kui_notifications", error = %fault, "backend fault");
            // Surface as a synthetic Dismissed for affected toasts when the
            // fault is per-toast.
            if let crate::backend::BackendFault::Rejected { id, .. } = fault {
                if let Some(callback) = inner.remove(id) {
                    callback(DismissReason::BackendUnavailable);
                }
                let _ = broadcast_tx.send(ToastEvent::Dismissed {
                    id,
                    reason: DismissReason::BackendUnavailable,
                });
            }
        }
    }
}
