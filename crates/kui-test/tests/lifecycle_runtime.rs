//! Regression tests for kui's element lifecycle ↔ tokio runtime contract.
//!
//! Locks in two contracts the framework now provides:
//!
//! 1. **Reconciler ambient runtime**: bare `tokio::spawn` inside an
//!    element's `on_unmount` must work under the `Harness` even when the
//!    test thread is not itself inside a tokio runtime. The reconciler
//!    enters the runtime around lifecycle dispatch.
//! 2. **Typed runtime access**: `LifecycleContext::runtime()` returns a
//!    `&RuntimeContext` inside a reconciler-driven `on_unmount` callback,
//!    and using it to spawn a task succeeds.
//!
//! Both spawned tasks are given a brief drain window by `Harness::Drop`
//! so simple cleanup work (atomic flip, mock RPC) actually runs before
//! the runtime tears down.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use kui::component::{BuildContext, DirtyFlags, Element, Empty, LayoutCtx, Lifecycle, View};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

/// View backing a leaf element whose `on_unmount` body fires both a
/// bare `tokio::spawn` and a typed `ctx.runtime().spawn` cleanup task.
struct UnmountSpawnView {
    fired_bare_spawn: Arc<AtomicBool>,
    fired_typed_spawn: Arc<AtomicBool>,
    saw_runtime: Arc<AtomicBool>,
}

struct UnmountSpawnElement {
    id: ElementId,
    fired_bare_spawn: Arc<AtomicBool>,
    fired_typed_spawn: Arc<AtomicBool>,
    saw_runtime: Arc<AtomicBool>,
    dirty: DirtyFlags,
}

impl View for UnmountSpawnView {
    type Element = UnmountSpawnElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        UnmountSpawnElement {
            id: ElementId::new(),
            fired_bare_spawn: self.fired_bare_spawn.clone(),
            fired_typed_spawn: self.fired_typed_spawn.clone(),
            saw_runtime: self.saw_runtime.clone(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        element.fired_bare_spawn = self.fired_bare_spawn.clone();
        element.fired_typed_spawn = self.fired_typed_spawn.clone();
        element.saw_runtime = self.saw_runtime.clone();
        element.dirty.clear_rebuild();
        false
    }
}

impl Element for UnmountSpawnElement {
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

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl Lifecycle for UnmountSpawnElement {
    fn on_mount(&mut self, _ctx: &mut MountContext) {}

    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        // Typed runtime path: pulls the handle out of the framework's
        // `LifecycleContext` rather than relying on thread-local ambient
        // context. This is the recommended pattern.
        self.saw_runtime.store(true, Ordering::SeqCst);
        let runtime = ctx.runtime();
        let flag = self.fired_typed_spawn.clone();
        runtime.spawn(async move {
            flag.store(true, Ordering::SeqCst);
        });

        // Ambient runtime path: bare `tokio::spawn`. Works because the
        // reconciler entered the runtime before invoking this callback;
        // panics ("there is no reactor running") if that contract is
        // broken.
        let flag = self.fired_bare_spawn.clone();
        tokio::spawn(async move {
            flag.store(true, Ordering::SeqCst);
        });
    }
}

/// Toggles between the spawn-on-unmount view and `Empty`, used to drive
/// a reconciler-managed unmount mid-test (instead of relying on harness
/// drop only).
struct SwitchView {
    show_spawn: Observable<bool>,
    fired_bare_spawn: Arc<AtomicBool>,
    fired_typed_spawn: Arc<AtomicBool>,
    saw_runtime: Arc<AtomicBool>,
}

impl SwitchView {
    fn build_view(&self, ctx: &mut ReactiveContext<'_>) -> DynView {
        if ctx.read(&self.show_spawn) {
            DynView::new(Box::new(UnmountSpawnView {
                fired_bare_spawn: self.fired_bare_spawn.clone(),
                fired_typed_spawn: self.fired_typed_spawn.clone(),
                saw_runtime: self.saw_runtime.clone(),
            }))
        } else {
            DynView::new(Box::new(Empty))
        }
    }
}

#[test]
fn unmount_can_spawn_via_typed_runtime_path() {
    let show_spawn = Observable::new(true);
    let fired_bare = Arc::new(AtomicBool::new(false));
    let fired_typed = Arc::new(AtomicBool::new(false));
    let saw_runtime = Arc::new(AtomicBool::new(false));

    let switch = SwitchView {
        show_spawn: show_spawn.clone(),
        fired_bare_spawn: fired_bare.clone(),
        fired_typed_spawn: fired_typed.clone(),
        saw_runtime: saw_runtime.clone(),
    };

    {
        let mut h = Harness::legacy(move || {
            Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                switch.build_view(ctx)
            }))
        });
        h.pump_until_idle();
        // Flip the switch so the next pump replaces the spawn view with
        // Empty, triggering its on_unmount inside the reconciler.
        show_spawn.set(false);
        h.pump_until_idle();
    }

    assert!(
        saw_runtime.load(Ordering::SeqCst),
        "LifecycleContext::runtime() must be available inside reconciler-driven on_unmount"
    );
    assert!(
        fired_typed.load(Ordering::SeqCst),
        "typed `ctx.runtime().spawn(...)` cleanup must run before Harness drops"
    );
    assert!(
        fired_bare.load(Ordering::SeqCst),
        "bare `tokio::spawn(...)` cleanup must run before Harness drops — the reconciler enters the runtime around lifecycle dispatch"
    );
}

#[test]
fn harness_drop_drains_unmount_spawns() {
    // Distinct case: never toggle the switch, so unmount fires only at
    // Harness::drop (not during a reconcile pass). This locks the
    // `Drop` impl's runtime entry + drain.
    let fired_bare = Arc::new(AtomicBool::new(false));
    let fired_typed = Arc::new(AtomicBool::new(false));
    let saw_runtime = Arc::new(AtomicBool::new(false));

    {
        let fired_bare = fired_bare.clone();
        let fired_typed = fired_typed.clone();
        let saw_runtime = saw_runtime.clone();
        let mut h = Harness::legacy(move || {
            Box::new(UnmountSpawnView {
                fired_bare_spawn: fired_bare.clone(),
                fired_typed_spawn: fired_typed.clone(),
                saw_runtime: saw_runtime.clone(),
            })
        });
        h.pump_until_idle();
        // Harness drops here, triggering the unmount walk and the drain.
    }

    assert!(saw_runtime.load(Ordering::SeqCst));
    assert!(
        fired_typed.load(Ordering::SeqCst),
        "Harness::drop must give typed runtime spawn enough cycles to run"
    );
    assert!(
        fired_bare.load(Ordering::SeqCst),
        "Harness::drop must give bare tokio::spawn enough cycles to run"
    );
}

/// Smoke: a directly-constructed `LifecycleContext` (no reconciler in
/// the loop) still drives both the typed `ctx.runtime().spawn` and bare
/// `tokio::spawn` paths when the caller enters the runtime around the
/// dispatch.
#[test]
fn direct_unmount_with_runtime_dispatches_both_spawn_paths() {
    use kui::environment::Environment;
    use kui::lifecycle::RuntimeContext;

    let fired_bare = Arc::new(AtomicBool::new(false));
    let fired_typed = Arc::new(AtomicBool::new(false));
    let saw_runtime = Arc::new(AtomicBool::new(false));

    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);
    let view = UnmountSpawnView {
        fired_bare_spawn: fired_bare.clone(),
        fired_typed_spawn: fired_typed.clone(),
        saw_runtime: saw_runtime.clone(),
    };
    let mut element = view.build(&mut ctx);

    // Build a current-thread runtime, hand its handle to the
    // LifecycleContext, then run on_unmount + drain under that
    // runtime's block_on so both the typed and ambient spawn paths
    // execute deterministically.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lifecycle_ctx = LifecycleContext::new(
        std::time::Instant::now(),
        RuntimeContext::new(rt.handle().clone()),
    );
    rt.block_on(async {
        Lifecycle::on_unmount(&mut element, &lifecycle_ctx);
        // Cap the drain so the test stays bounded.
        for _ in 0..1024 {
            tokio::task::yield_now().await;
            if fired_bare.load(Ordering::SeqCst) && fired_typed.load(Ordering::SeqCst) {
                break;
            }
        }
    });

    assert!(saw_runtime.load(Ordering::SeqCst));
    assert!(
        fired_typed.load(Ordering::SeqCst),
        "typed runtime spawn must run when LifecycleContext carries a runtime"
    );
    assert!(
        fired_bare.load(Ordering::SeqCst),
        "bare tokio::spawn under an explicit runtime must run"
    );
}

/// Type-system check: `ctx.runtime()` is non-Option after the Flutter-
/// aligned polish. If a future refactor reintroduces `Option`, this
/// assignment will fail to compile.
#[test]
fn lifecycle_context_runtime_is_non_optional() {
    use kui::lifecycle::RuntimeContext;

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let lifecycle_ctx = LifecycleContext::new(
        std::time::Instant::now(),
        RuntimeContext::new(rt.handle().clone()),
    );
    let _: &RuntimeContext = lifecycle_ctx.runtime();
}

/// `SpawnOnDrop` futures must increment the cleanup-in-flight counter
/// before they spawn and decrement it on completion, so test-harness
/// drains can observe quiescence. Drives the counter through one
/// SpawnOnDrop cycle and asserts the count settles back to zero.
#[tokio::test(flavor = "current_thread")]
async fn spawn_on_drop_tracks_cleanup_in_flight_counter() {
    use kui::lifecycle::RuntimeContext;

    let runtime = RuntimeContext::new(tokio::runtime::Handle::current());
    assert_eq!(runtime.in_flight_cleanup_count(), 0);

    let done = Arc::new(AtomicBool::new(false));
    let done_clone = done.clone();
    let on_drop = runtime.spawn_detached_on_drop(async move {
        done_clone.store(true, Ordering::SeqCst);
    });
    // Holding the wrapper before drop: counter unchanged.
    assert_eq!(runtime.in_flight_cleanup_count(), 0);
    drop(on_drop);
    // Drop spawns the future; it has not necessarily completed yet but
    // the counter must already be 1.
    assert_eq!(runtime.in_flight_cleanup_count(), 1);
    // Yield until the future completes; bounded so the test cannot hang.
    for _ in 0..1024 {
        tokio::task::yield_now().await;
        if runtime.in_flight_cleanup_count() == 0 {
            break;
        }
    }
    assert!(done.load(Ordering::SeqCst));
    assert_eq!(runtime.in_flight_cleanup_count(), 0);
}

/// Debug-mode safety: spawning through a `RuntimeContext` while a
/// *different* tokio runtime is ambient panics, preventing accidental
/// cross-runtime use that would silently target the wrong handle.
#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "different tokio runtime")]
fn cross_runtime_spawn_panics_in_debug_builds() {
    use kui::lifecycle::RuntimeContext;

    // Build two independent runtimes. The RuntimeContext is bound to
    // `rt_a`; we then drop into `rt_b` and try to spawn on the
    // first context — the debug assertion must fire.
    let rt_a = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let rt_b = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let runtime_a = RuntimeContext::new(rt_a.handle().clone());
    rt_b.block_on(async {
        runtime_a.spawn(async {});
    });
}
