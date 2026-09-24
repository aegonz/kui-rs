//! End-to-end demo of the toast notification architecture using a custom
//! "logging" backend.
//!
//! This example does not draw any UI — it instantiates a [`ToastCenter`]
//! against a backend that simply prints every action to stdout, then drives
//! the full lifecycle: present → action → dismiss → group dedup. It's the
//! quickest way to see the imperative API working end-to-end on any
//! platform.
//!
//! Run with:
//!
//! ```bash
//! cargo run -p kui-notifications --example logging_backend
//! ```

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::mpsc;

use kui_notifications::{
    ActionId, BackendCapabilities, BackendEvent, BackendKind, BoxFuture, DismissReason,
    PermissionStatus, PreparedToast, PresentContext, Toast, ToastAction, ToastBackend, ToastCenter,
};

/// Minimal backend that prints to stdout. The "OS" thread is simulated by
/// a tokio task that waits 200 ms then echoes a `Dismissed` event back to
/// the center, mimicking what a real OS daemon does after a user dismisses
/// a notification.
struct LoggingBackend {
    events_tx: Mutex<Option<mpsc::Sender<BackendEvent>>>,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
}

impl LoggingBackend {
    fn new() -> Self {
        Self {
            events_tx: Mutex::new(None),
            runtime: Mutex::new(None),
        }
    }
}

impl ToastBackend for LoggingBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::full(BackendKind::Test)
    }

    fn present(&self, ctx: PresentContext, prepared: PreparedToast) {
        println!(
            "[backend] PRESENT id={} title={:?} severity={:?} actions={:?}",
            prepared.id,
            prepared.title,
            prepared.severity,
            prepared
                .actions
                .iter()
                .map(|a| a.id.as_str().to_owned())
                .collect::<Vec<_>>(),
        );
        *self.events_tx.lock() = Some(ctx.events_tx.clone());
        *self.runtime.lock() = Some(ctx.runtime.clone());

        // Simulate the OS reporting the notification appeared, then a user
        // dismiss after 200 ms. A real backend would do this only when the
        // OS notifies it.
        let id = prepared.id;
        let tx = ctx.events_tx;
        let runtime = ctx.runtime;
        runtime.spawn(async move {
            let _ = tx.send(BackendEvent::Presented(id)).await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            let _ = tx
                .send(BackendEvent::Dismissed(id, DismissReason::UserAction))
                .await;
        });
    }

    fn dismiss(&self, id: kui_notifications::ToastId) {
        println!("[backend] DISMISS id={id}");
        let tx = self.events_tx.lock().clone();
        let runtime = self.runtime.lock().clone();
        if let (Some(tx), Some(runtime)) = (tx, runtime) {
            runtime.spawn(async move {
                let _ = tx
                    .send(BackendEvent::Dismissed(id, DismissReason::Programmatic))
                    .await;
            });
        }
    }

    fn dismiss_all(&self) {
        println!("[backend] DISMISS_ALL");
    }

    fn request_permission(&self) -> BoxFuture<'static, PermissionStatus> {
        Box::pin(async {
            println!("[backend] request_permission -> Granted");
            PermissionStatus::Granted
        })
    }

    fn permission_status(&self) -> BoxFuture<'static, PermissionStatus> {
        Box::pin(async { PermissionStatus::Granted })
    }
}

fn main() {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("build runtime");
    runtime.block_on(async {
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(LoggingBackend::new()),
        );
        let mut events = center.events();

        // 1. Permission round-trip.
        let status = center.request_permission().await;
        println!("[center] permission_status -> {status:?}");

        // 2. Simple toast with on_dismiss callback.
        let saved = Arc::new(Mutex::new(None));
        let saved_cb = saved.clone();
        let _h = center.present(
            Toast::success("Saved")
                .body("Your changes were saved.")
                .on_dismiss(move |reason| {
                    *saved_cb.lock() = Some(reason);
                }),
        );

        // 3. Toast with two actions.
        let _h = center.present(
            Toast::error("Upload failed")
                .body("The connection dropped halfway through.")
                .action(ToastAction::primary(
                    ActionId::from_static("retry"),
                    "Retry",
                ))
                .action(ToastAction::destructive(
                    ActionId::from_static("discard"),
                    "Discard",
                )),
        );

        // 4. Group dedup: second toast replaces the first.
        let first = center.present(Toast::info("Saving...").group("save-status"));
        let second = center.present(Toast::success("Saved").group("save-status"));
        println!("[center] first id={} second id={}", first.id(), second.id());

        // Drain a few events to show the pump fan-out.
        tokio::time::sleep(Duration::from_millis(500)).await;
        while let Ok(event) = events.try_recv() {
            println!("[center] event: {event:?}");
        }

        println!("[center] saved on_dismiss reason: {:?}", *saved.lock());
        println!("[done]");
    });
}
