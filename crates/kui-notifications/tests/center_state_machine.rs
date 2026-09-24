//! End-to-end behavioral tests for [`ToastCenter`] using a recording test
//! backend. These tests exercise the full state machine — handle return
//! values, group dedup, dismiss reasons, broadcast fan-out, callback
//! invariants — without depending on any platform code.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::broadcast::error::TryRecvError;
use tokio::sync::mpsc;

use kui_notifications::{
    ActionId, BackendCapabilities, BackendEvent, BackendKind, BoxFuture, DismissReason,
    PermissionStatus, PreparedToast, PresentContext, Toast, ToastAction, ToastBackend, ToastCenter,
    ToastEvent, ToastId,
};

#[derive(Default)]
struct TestBackendState {
    presents: Vec<PreparedToast>,
    dismisses: Vec<ToastId>,
    dismiss_all_calls: usize,
}

struct TestBackend {
    state: Arc<Mutex<TestBackendState>>,
    /// Cached events sender from the most recent `present`. Tests use it to
    /// inject backend events back into the center.
    events_tx: Arc<Mutex<Option<mpsc::Sender<BackendEvent>>>>,
    permission: Arc<Mutex<PermissionStatus>>,
}

impl TestBackend {
    fn new() -> (Arc<Self>, TestBackendHandle) {
        let state = Arc::new(Mutex::new(TestBackendState::default()));
        let events_tx = Arc::new(Mutex::new(None));
        let permission = Arc::new(Mutex::new(PermissionStatus::Granted));
        let backend = Arc::new(Self {
            state: state.clone(),
            events_tx: events_tx.clone(),
            permission: permission.clone(),
        });
        let handle = TestBackendHandle {
            state,
            events_tx,
            permission,
        };
        (backend, handle)
    }
}

struct TestBackendHandle {
    state: Arc<Mutex<TestBackendState>>,
    events_tx: Arc<Mutex<Option<mpsc::Sender<BackendEvent>>>>,
    permission: Arc<Mutex<PermissionStatus>>,
}

impl TestBackendHandle {
    fn presents(&self) -> Vec<PreparedToast> {
        self.state.lock().presents.clone()
    }

    fn dismisses(&self) -> Vec<ToastId> {
        self.state.lock().dismisses.clone()
    }

    fn dismiss_all_calls(&self) -> usize {
        self.state.lock().dismiss_all_calls
    }

    /// Synthesize a `BackendEvent` as if it came from the OS.
    async fn fire(&self, event: BackendEvent) {
        let tx = self
            .events_tx
            .lock()
            .clone()
            .expect("backend present called");
        tx.send(event).await.expect("send event");
    }

    fn set_permission(&self, status: PermissionStatus) {
        *self.permission.lock() = status;
    }
}

impl ToastBackend for TestBackend {
    fn capabilities(&self) -> BackendCapabilities {
        BackendCapabilities::full(BackendKind::Test)
    }

    fn present(&self, ctx: PresentContext, prepared: PreparedToast) {
        *self.events_tx.lock() = Some(ctx.events_tx);
        self.state.lock().presents.push(prepared);
    }

    fn dismiss(&self, id: ToastId) {
        self.state.lock().dismisses.push(id);
    }

    fn dismiss_all(&self) {
        self.state.lock().dismiss_all_calls += 1;
    }

    fn request_permission(&self) -> BoxFuture<'static, PermissionStatus> {
        let p = self.permission.clone();
        Box::pin(async move { *p.lock() })
    }

    fn permission_status(&self) -> BoxFuture<'static, PermissionStatus> {
        let p = self.permission.clone();
        Box::pin(async move { *p.lock() })
    }
}

fn build_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(2)
        .build()
        .expect("build runtime")
}

/// Drain the broadcast receiver synchronously, ignoring lag.
async fn drain_events(rx: &mut tokio::sync::broadcast::Receiver<ToastEvent>) -> Vec<ToastEvent> {
    // Give the pump a moment to drain.
    tokio::task::yield_now().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(ev) => out.push(ev),
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            Err(TryRecvError::Lagged(_)) => {}
        }
    }
    out
}

#[test]
fn present_returns_handle_matching_backend_id() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let toast_handle = center.present(Toast::new("hi"));
        let presents = handle.presents();
        assert_eq!(presents.len(), 1);
        assert_eq!(presents[0].id, toast_handle.id());
        assert_eq!(presents[0].title, "hi");
    });
}

#[test]
fn dismiss_forwards_to_backend_and_emits_programmatic_reason() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let mut events = center.events();

        let toast_handle = center.present(Toast::new("a"));
        center.dismiss(&toast_handle);

        // Backend got the dismiss
        assert_eq!(handle.dismisses(), vec![toast_handle.id()]);

        // Backend echoes back, simulating async confirmation. Reason is
        // overridden to Programmatic by the center's pending_reason.
        handle
            .fire(BackendEvent::Dismissed(
                toast_handle.id(),
                DismissReason::Timeout,
            ))
            .await;

        let drained = drain_events(&mut events).await;
        assert!(drained.iter().any(|e| matches!(
            e,
            ToastEvent::Dismissed { id, reason: DismissReason::Programmatic }
                if *id == toast_handle.id()
        )));
    });
}

#[test]
fn dismiss_all_marks_every_active_and_calls_backend() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let h1 = center.present(Toast::new("a"));
        let h2 = center.present(Toast::new("b"));
        center.dismiss_all();

        let dismisses = handle.dismisses();
        assert!(dismisses.contains(&h1.id()));
        assert!(dismisses.contains(&h2.id()));
        assert_eq!(handle.dismiss_all_calls(), 1);
    });
}

#[test]
fn group_dedup_emits_replaced_for_prior() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let mut events = center.events();

        let first = center.present(Toast::new("a").group("save"));
        let second = center.present(Toast::new("b").group("save"));

        // The center should have asked the backend to dismiss the first.
        assert!(handle.dismisses().contains(&first.id()));
        // Echo the dismissal back from the backend.
        handle
            .fire(BackendEvent::Dismissed(
                first.id(),
                DismissReason::Programmatic, // backend's reason — should be overridden
            ))
            .await;

        let drained = drain_events(&mut events).await;
        let replaced = drained.iter().any(|e| {
            matches!(
                e,
                ToastEvent::Dismissed { id, reason: DismissReason::Replaced { by } }
                    if *id == first.id() && *by == second.id()
            )
        });
        assert!(replaced, "expected Replaced event, got: {drained:?}");
    });
}

#[test]
fn presented_event_forwarded_when_backend_confirms() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let mut events = center.events();
        let h = center.present(Toast::new("a"));
        handle.fire(BackendEvent::Presented(h.id())).await;

        let drained = drain_events(&mut events).await;
        assert!(
            drained
                .iter()
                .any(|e| matches!(e, ToastEvent::Presented { id } if *id == h.id()))
        );
    });
}

#[test]
fn presented_event_for_unknown_id_is_dropped() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let mut events = center.events();
        let h = center.present(Toast::new("a"));
        // Fully dismiss it so the active map is empty.
        center.dismiss(&h);
        handle
            .fire(BackendEvent::Dismissed(h.id(), DismissReason::Timeout))
            .await;
        // Drain to clear the Dismissed event.
        let _ = drain_events(&mut events).await;

        // Now fire a stale Presented for the same id.
        handle.fire(BackendEvent::Presented(h.id())).await;
        let drained = drain_events(&mut events).await;
        assert!(
            !drained
                .iter()
                .any(|e| matches!(e, ToastEvent::Presented { .. })),
            "stale Presented should be filtered, got: {drained:?}",
        );
    });
}

#[test]
fn on_dismiss_invoked_exactly_once_with_reason() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let calls = Arc::new(AtomicUsize::new(0));
        let captured: Arc<Mutex<Option<DismissReason>>> = Arc::new(Mutex::new(None));
        let calls_cb = calls.clone();
        let captured_cb = captured.clone();
        let toast_handle = center.present(Toast::new("a").on_dismiss(move |r| {
            calls_cb.fetch_add(1, Ordering::Relaxed);
            *captured_cb.lock() = Some(r);
        }));

        handle
            .fire(BackendEvent::Dismissed(
                toast_handle.id(),
                DismissReason::Timeout,
            ))
            .await;
        // Allow pump to deliver.
        tokio::time::sleep(Duration::from_millis(20)).await;
        // Spurious second event should not invoke callback again — entry is
        // already removed.
        handle
            .fire(BackendEvent::Dismissed(
                toast_handle.id(),
                DismissReason::UserAction,
            ))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;

        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(*captured.lock(), Some(DismissReason::Timeout));
    });
}

#[test]
fn dropping_handle_does_not_dismiss() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        {
            let _h = center.present(Toast::new("a"));
            // Dropping h here.
        }
        assert!(handle.dismisses().is_empty());
    });
}

#[test]
fn fault_rejected_emits_backend_unavailable() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let mut events = center.events();
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = calls.clone();
        let toast_handle = center.present(Toast::new("a").on_dismiss(move |r| {
            assert_eq!(r, DismissReason::BackendUnavailable);
            calls_cb.fetch_add(1, Ordering::Relaxed);
        }));
        handle
            .fire(BackendEvent::Fault(
                kui_notifications::BackendFault::Rejected {
                    id: toast_handle.id(),
                    reason: "too long".into(),
                },
            ))
            .await;

        let drained = drain_events(&mut events).await;
        assert!(drained.iter().any(|e| matches!(
            e,
            ToastEvent::Dismissed { id, reason: DismissReason::BackendUnavailable }
                if *id == toast_handle.id()
        )));
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    });
}

#[test]
fn permission_status_passes_through() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        assert_eq!(center.permission_status().await, PermissionStatus::Granted);
        handle.set_permission(PermissionStatus::Denied);
        assert_eq!(center.request_permission().await, PermissionStatus::Denied);
    });
}

#[test]
fn capabilities_passes_through() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, _handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        assert_eq!(center.capabilities().kind, BackendKind::Test);
    });
}

#[test]
fn action_triggered_dismiss_reason_is_preserved() {
    let rt = build_runtime();
    rt.block_on(async {
        let (backend, handle) = TestBackend::new();
        let center = ToastCenter::with_backend(
            tokio::runtime::Handle::current(),
            Box::new(BackendArc(backend)),
        );
        let captured: Arc<Mutex<Option<DismissReason>>> = Arc::new(Mutex::new(None));
        let captured_cb = captured.clone();
        let h = center.present(
            Toast::new("a")
                .action(ToastAction::primary(ActionId::from_static("undo"), "Undo"))
                .on_dismiss(move |r| {
                    *captured_cb.lock() = Some(r);
                }),
        );
        handle
            .fire(BackendEvent::Dismissed(
                h.id(),
                DismissReason::ActionTriggered(ActionId::from_static("undo")),
            ))
            .await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(
            *captured.lock(),
            Some(DismissReason::ActionTriggered(ActionId::from_static(
                "undo"
            ))),
        );
    });
}

// Wrapper so we can hand an `Arc<TestBackend>` to the center as a
// `Box<dyn ToastBackend>` while keeping the handle alive elsewhere.
struct BackendArc(Arc<TestBackend>);

impl ToastBackend for BackendArc {
    fn capabilities(&self) -> BackendCapabilities {
        self.0.capabilities()
    }
    fn present(&self, ctx: PresentContext, prepared: PreparedToast) {
        self.0.present(ctx, prepared);
    }
    fn dismiss(&self, id: ToastId) {
        self.0.dismiss(id);
    }
    fn dismiss_all(&self) {
        self.0.dismiss_all();
    }
    fn request_permission(&self) -> BoxFuture<'static, PermissionStatus> {
        self.0.request_permission()
    }
    fn permission_status(&self) -> BoxFuture<'static, PermissionStatus> {
        self.0.permission_status()
    }
}
