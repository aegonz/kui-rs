use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::time::Duration;
use tokio::sync::mpsc;

use crate::animation::SystemAnimationClock;
use crate::scheduler::SchedulerBinding;

fn build_scheduler() -> (Arc<SchedulerBinding>, mpsc::Receiver<()>) {
    let (tx, rx) = mpsc::channel(8);
    let clock = Arc::new(SystemAnimationClock) as Arc<dyn crate::animation::AnimationClock>;
    let scheduler = SchedulerBinding::new(clock, tx);
    (scheduler, rx)
}

fn setup_test_context() -> (MountContext, mpsc::Receiver<()>) {
    let runtime = tokio::runtime::Handle::current();
    let (scheduler, rx) = build_scheduler();
    (MountContext::new(runtime, scheduler), rx)
}

/// Build a `MountContext` wired with a `DirtyRegistry` + current
/// element id so `observe` returns `Some(handle)`. Also
/// returns the registry handle so the test can poll it.
fn setup_observable_context() -> (
    MountContext,
    Arc<DirtyRegistry>,
    mpsc::Receiver<()>,
    ElementId,
) {
    let runtime = tokio::runtime::Handle::current();
    let (scheduler, rx) = build_scheduler();
    let signal = scheduler.redraw_signal();
    let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal));
    let mut ctx = MountContext::new(runtime, scheduler).with_dirty_registry(registry.clone());
    let id = ElementId::new();
    ctx.set_current_element_id(Some(id));
    (ctx, registry, rx, id)
}

#[tokio::test]
async fn test_mount_context_request_redraw() {
    let (ctx, mut rx) = setup_test_context();

    ctx.request_redraw(crate::frame::Lane::Rebuild);

    // Should receive the redraw request
    let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_mount_context_spawn_simple() {
    let (ctx, _rx) = setup_test_context();

    let result = Arc::new(AtomicU32::new(0));
    let result_clone = result.clone();

    let handle = ctx.spawn(async move {
        result_clone.store(42, Ordering::SeqCst);
    });

    handle.await.unwrap();
    assert_eq!(result.load(Ordering::SeqCst), 42);
}

#[tokio::test]
async fn test_cancellable_task_completes_normally() {
    let runtime = tokio::runtime::Handle::current();

    let mut task = CancellableTask::spawn(&runtime, async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        42
    });

    let result = task.join().await;
    assert_eq!(result, Some(42));
}

#[tokio::test]
async fn test_cancellable_task_cancel() {
    let runtime = tokio::runtime::Handle::current();
    let started = Arc::new(AtomicBool::new(false));
    let started_clone = started.clone();

    let mut task = CancellableTask::spawn(&runtime, async move {
        started_clone.store(true, Ordering::SeqCst);
        // Long-running task
        tokio::time::sleep(Duration::from_secs(10)).await;
        42
    });

    // Wait for task to start
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(started.load(Ordering::SeqCst));

    // Cancel and verify
    task.cancel();
    assert!(task.is_cancelled());

    let result = task.join().await;
    assert_eq!(result, None);
}

#[tokio::test]
async fn test_token_aware_task_can_clean_up_after_cancel() {
    let runtime = tokio::runtime::Handle::current();
    let cleaned = Arc::new(AtomicBool::new(false));
    let cleaned_in_task = cleaned.clone();

    let mut task = CancellableTask::spawn_with_token(&runtime, move |cancel| async move {
        cancel.cancelled().await;
        cleaned_in_task.store(true, Ordering::SeqCst);
        42
    });

    task.cancel();

    let result = task.join().await;
    assert_eq!(result, Some(42));
    assert!(cleaned.load(Ordering::SeqCst));
}

#[tokio::test]
async fn test_runtime_context_shutdown_token_cancels_child_tasks() {
    let parent = CancellationToken::new();
    let context =
        RuntimeContext::with_shutdown_token(tokio::runtime::Handle::current(), parent.clone());
    let observed_shutdown = Arc::new(AtomicBool::new(false));
    let observed_in_task = observed_shutdown.clone();

    let mut task = context.spawn_cancellable_with_token(move |cancel| async move {
        cancel.cancelled().await;
        observed_in_task.store(true, Ordering::SeqCst);
        "closed"
    });

    parent.cancel();

    let result = task.join().await;
    assert_eq!(result, Some("closed"));
    assert!(observed_shutdown.load(Ordering::SeqCst));
}

#[tokio::test]
async fn test_spawn_logged_reports_failures_on_shutdown() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());

    context.spawn_logged("snapshot-refresh", async {
        Err::<(), _>("network unavailable")
    });

    let report = context
        .task_group()
        .shutdown(Duration::from_millis(100))
        .await;

    assert_eq!(report.task_count(), 1);
    assert_eq!(report.failure_count(), 1);
    let failure = report.failures().next().expect("expected one failure");
    assert_eq!(failure.name(), "snapshot-refresh");
    assert_eq!(
        failure.outcome(),
        &TaskOutcome::Failed("network unavailable".to_string())
    );
}

#[tokio::test]
async fn test_spawn_supervised_reports_clean_shutdown_after_cancel() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());
    let observed_shutdown = Arc::new(AtomicBool::new(false));
    let observed_in_task = observed_shutdown.clone();

    context.spawn_supervised("market-feed", move |cancel| async move {
        cancel.cancelled().await;
        observed_in_task.store(true, Ordering::SeqCst);
        Ok::<(), String>(())
    });

    let report = context
        .task_group()
        .shutdown(Duration::from_millis(100))
        .await;

    assert!(observed_shutdown.load(Ordering::SeqCst));
    assert_eq!(report.task_count(), 1);
    assert!(report.is_clean());
}

#[tokio::test]
async fn test_task_group_reports_shutdown_timeout() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());

    context.spawn_supervised("stuck-feed", |_cancel| async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        Ok::<(), String>(())
    });

    let report = context
        .task_group()
        .shutdown(Duration::from_millis(10))
        .await;

    assert_eq!(report.task_count(), 1);
    assert_eq!(report.failure_count(), 1);
    let failure = report.failures().next().expect("expected timeout");
    assert_eq!(failure.name(), "stuck-feed");
    assert_eq!(failure.outcome(), &TaskOutcome::TimedOut);
}

#[tokio::test]
async fn test_task_group_drains_tasks_concurrently() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());

    context.spawn_supervised("stuck-feed", |_cancel| async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        Ok::<(), String>(())
    });
    context.spawn_supervised("clean-feed", |cancel| async move {
        cancel.cancelled().await;
        Ok::<(), String>(())
    });

    let report = context
        .task_group()
        .shutdown(Duration::from_millis(10))
        .await;

    assert_eq!(report.task_count(), 2);
    assert!(
        report
            .reports()
            .iter()
            .any(|task| task.name() == "clean-feed" && task.outcome() == &TaskOutcome::Completed)
    );
    assert!(
        report
            .reports()
            .iter()
            .any(|task| task.name() == "stuck-feed" && task.outcome() == &TaskOutcome::TimedOut)
    );
}

/// Audit A7 — fire-and-forget spawns must not accumulate for the
/// session. One app-wide group flows through every `RuntimeContext`;
/// pre-compaction, every `spawn_logged` (autosave, telemetry,
/// per-action HTTP) left its `TrackedTask` behind until app exit.
#[tokio::test]
async fn test_task_group_compacts_finished_tasks_on_spawn() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());
    let group = context.task_group();

    for n in 0..64 {
        context.spawn_logged(format!("trivial-{n}"), async { Ok::<(), String>(()) });
    }

    // Bounded wait, no sleeps: trivial tasks finish on their first
    // poll; yield until every tracked handle reports finished.
    let mut spins = 0_u32;
    while !group.all_tracked_finished() {
        assert!(
            spins < 10_000,
            "trivial tasks did not finish within the bounded wait"
        );
        spins += 1;
        tokio::task::yield_now().await;
    }

    // The next spawn compacts the finished backlog instead of growing it.
    context.spawn_logged("task-65", async { Ok::<(), String>(()) });
    assert!(
        group.tracked_task_count() < 64,
        "finished tasks must be compacted, not retained for the session; got {}",
        group.tracked_task_count(),
    );
}

/// Compaction must not lose shutdown reporting: reports harvested from
/// compacted finished tasks still appear in the shutdown summary.
#[tokio::test]
async fn test_task_group_compaction_preserves_shutdown_reports() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());
    let group = context.task_group();

    context.spawn_logged("doomed", async { Err::<(), _>("boom") });
    for n in 0..40 {
        context.spawn_logged(format!("trivial-{n}"), async { Ok::<(), String>(()) });
    }
    let mut spins = 0_u32;
    while !group.all_tracked_finished() {
        assert!(
            spins < 10_000,
            "tasks did not finish within the bounded wait"
        );
        spins += 1;
        tokio::task::yield_now().await;
    }
    // Trigger compaction: the finished failure must be harvested into
    // the bounded report buffer, not dropped.
    context.spawn_logged("late", async { Ok::<(), String>(()) });
    assert!(
        group.tracked_task_count() < 41,
        "compaction should have drained the finished backlog"
    );

    let report = group.shutdown(Duration::from_millis(100)).await;
    assert_eq!(
        report.task_count(),
        42,
        "every spawned task is reported, compacted or live"
    );
    assert_eq!(report.failure_count(), 1);
    let failure = report.failures().next().expect("expected one failure");
    assert_eq!(failure.name(), "doomed");
    assert_eq!(failure.outcome(), &TaskOutcome::Failed("boom".to_string()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_task_group_timeout_does_not_wait_for_non_yielding_drop() {
    struct BlockingDrop {
        started: std_mpsc::Sender<()>,
        release: std_mpsc::Receiver<()>,
    }

    impl Drop for BlockingDrop {
        fn drop(&mut self) {
            let _ = self.started.send(());
            let _ = self.release.recv_timeout(Duration::from_secs(10));
        }
    }

    let context = RuntimeContext::new(tokio::runtime::Handle::current());
    let (started_tx, started_rx) = std_mpsc::channel();
    let (release_tx, release_rx) = std_mpsc::channel();

    context.spawn_supervised("blocking-drop", |cancel| async move {
        let _blocking_drop = BlockingDrop {
            started: started_tx,
            release: release_rx,
        };
        cancel.cancelled().await;
        Ok::<(), String>(())
    });

    let report = tokio::time::timeout(
        Duration::from_millis(100),
        context.task_group().shutdown(Duration::from_millis(10)),
    )
    .await
    .expect("task-group shutdown must not await an aborted non-yielding task");

    assert_eq!(report.task_count(), 1);
    let failure = report.failures().next().expect("expected timeout");
    assert_eq!(failure.name(), "blocking-drop");
    assert_eq!(failure.outcome(), &TaskOutcome::TimedOut);
    started_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("blocking drop should have started");
    let _ = release_tx.send(());
}

#[tokio::test]
async fn test_runtime_context_spawn_blocking_runs_work() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());

    let result = context.spawn_blocking(|| 42).await.unwrap();

    assert_eq!(result, 42);
}

#[tokio::test]
async fn test_spawn_blocking_logged_reports_failures() {
    let context = RuntimeContext::new(tokio::runtime::Handle::current());

    context.spawn_blocking_logged("blocking-index-build", || Err::<(), _>("bad input"));

    let report = context
        .task_group()
        .shutdown(Duration::from_millis(100))
        .await;

    assert_eq!(report.task_count(), 1);
    assert_eq!(report.failure_count(), 1);
    let failure = report.failures().next().expect("expected one failure");
    assert_eq!(failure.name(), "blocking-index-build");
    assert_eq!(
        failure.outcome(),
        &TaskOutcome::Failed("bad input".to_string())
    );
}

#[tokio::test]
async fn test_cancellable_task_shutdown_with_timeout() {
    let runtime = tokio::runtime::Handle::current();

    let mut task = CancellableTask::spawn(&runtime, async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        42
    });

    let result = task.shutdown(Duration::from_millis(100)).await;
    assert_eq!(result, None);
}

#[tokio::test]
async fn test_shutdown_aborts_token_aware_task_after_timeout() {
    let runtime = tokio::runtime::Handle::current();
    let completed = Arc::new(AtomicBool::new(false));
    let completed_in_task = completed.clone();

    let mut task = CancellableTask::spawn_with_token(&runtime, move |_cancel| async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        completed_in_task.store(true, Ordering::SeqCst);
    });

    let result = task.shutdown(Duration::from_millis(10)).await;
    tokio::time::sleep(Duration::from_millis(10)).await;

    assert_eq!(result, None);
    assert!(!completed.load(Ordering::SeqCst));
    assert!(task.is_finished());
}

#[tokio::test]
async fn test_cancellable_task_drop_cancels() {
    let runtime = tokio::runtime::Handle::current();

    let token = {
        let task: CancellableTask<()> = CancellableTask::spawn(&runtime, async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
        });
        task.cancellation_token()
        // task dropped here
    };

    // Give time for drop to execute
    tokio::time::sleep(Duration::from_millis(10)).await;

    // Token should be cancelled after task was dropped
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn test_cancellable_task_is_finished() {
    let runtime = tokio::runtime::Handle::current();

    let task = CancellableTask::spawn(&runtime, async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        42
    });

    assert!(!task.is_finished());

    // Wait for completion
    tokio::time::sleep(Duration::from_millis(50)).await;

    assert!(task.is_finished());
}

#[tokio::test]
async fn test_mount_context_clone() {
    let (ctx, _rx) = setup_test_context();
    let ctx2 = ctx.clone();

    // Both contexts should work
    let task1 = ctx.spawn(async { 1 });
    let task2 = ctx2.spawn(async { 2 });

    assert_eq!(task1.await.unwrap(), 1);
    assert_eq!(task2.await.unwrap(), 2);
}

#[tokio::test]
async fn test_spawn_cancellable_via_context() {
    let (ctx, _rx) = setup_test_context();

    let mut task = ctx.spawn_cancellable(async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        "done"
    });

    let result = task.join().await;
    assert_eq!(result, Some("done"));
}

#[tokio::test]
async fn test_redraw_signal_from_task() {
    let (ctx, mut rx) = setup_test_context();
    let redraw = ctx.redraw().clone();

    // Spawn a task that requests a redraw
    let handle = ctx.spawn(async move {
        // Simulate async work
        tokio::time::sleep(Duration::from_millis(10)).await;
        // Request redraw from within the task — `notify(lane)` is the only
        // operation available on `RedrawSignal`, so this cannot block
        // the frame loop the way the old `.send().await` could.
        redraw.notify(crate::frame::Lane::Rebuild);
    });

    handle.await.unwrap();

    // Should receive the redraw request
    let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
    assert!(result.is_ok());
}

#[tokio::test]
async fn test_multiple_redraw_requests_coalesce() {
    let (ctx, mut rx) = setup_test_context();

    // Send multiple redraw requests rapidly
    ctx.request_redraw(crate::frame::Lane::Rebuild);
    ctx.request_redraw(crate::frame::Lane::Rebuild);
    ctx.request_redraw(crate::frame::Lane::Rebuild);

    // With channel capacity 1, extras are dropped (which is fine)
    // We should get at least one
    let result = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await;
    assert!(result.is_ok());

    // Channel should be empty or have at most one more (depending on timing)
    // The key is that we don't block or panic
}

#[tokio::test]
async fn test_cancellable_task_join_twice_returns_none() {
    let runtime = tokio::runtime::Handle::current();

    let mut task = CancellableTask::spawn(&runtime, async { 42 });

    // First join gets the result
    let result1 = task.join().await;
    assert_eq!(result1, Some(42));

    // Second join returns None (already joined)
    let result2 = task.join().await;
    assert_eq!(result2, None);
}

#[tokio::test]
async fn test_cancellable_task_cancel_idempotent() {
    let runtime = tokio::runtime::Handle::current();

    let task = CancellableTask::spawn(&runtime, async {
        tokio::time::sleep(Duration::from_secs(10)).await;
        42
    });

    // Cancel multiple times - should not panic
    task.cancel();
    assert!(task.is_cancelled());
    task.cancel();
    assert!(task.is_cancelled());
    task.cancel();
    assert!(task.is_cancelled());
}

// ----- observe -----

#[tokio::test]
async fn observe_animation_marks_current_element_dirty_when_controller_advances() {
    use crate::animation::{
        AnimationChannel, AnimationClock, AnimationController, AnimationPolicy, AnimationSpec,
        FakeAnimationClock,
    };
    use crate::scheduler::SchedulerBinding;
    use std::time::Instant;

    let (ctx, registry, _rx, id) = setup_observable_context();

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let (sched_tx, _sched_rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, sched_tx);

    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let anim = controller.animation();
    let handle = ctx
        .observe(&anim, crate::frame::Lane::Rebuild)
        .expect("observable context returns Some");

    // No fires yet — controller hasn't advanced.
    assert!(!registry.is_dirty(id));

    controller.animate_to(
        1.0,
        AnimationSpec::linear(Duration::from_millis(100))
            .resolve(AnimationPolicy::Normal, AnimationChannel::Motion)
            .expect("normal motion resolves"),
    );
    // Anchor frame: the ticker anchors its epoch to the first frame that
    // fires it (lazy epoch), reporting elapsed 0 — no value change yet.
    binding.handle_begin_frame(t0);
    binding.handle_post_frame_callbacks();
    binding.handle_begin_frame(t0 + Duration::from_millis(20));
    binding.handle_post_frame_callbacks();
    assert!(
        registry.is_dirty(id),
        "controller advance must mark current element id dirty",
    );

    // Dropping the handle unsubscribes — subsequent ticks should not
    // re-mark dirty after the registry is drained.
    let _drained = registry.drain();
    assert!(!registry.is_dirty(id));
    drop(handle);
    binding.handle_begin_frame(t0 + Duration::from_millis(60));
    binding.handle_post_frame_callbacks();
    assert!(
        !registry.is_dirty(id),
        "after dropping ListenerHandle, ticker fires must NOT mark dirty",
    );
}

#[tokio::test]
async fn observe_animation_returns_none_without_dirty_registry() {
    use crate::animation::{AnimationClock, AnimationController, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;
    use std::time::Instant;

    let (mut ctx, _rx) = setup_test_context();
    ctx.set_current_element_id(Some(ElementId::new()));
    // No `with_dirty_registry` — helper returns None.

    let clock = Arc::new(FakeAnimationClock::new(Instant::now()));
    let (sched_tx, _sched_rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, sched_tx);
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let anim = controller.animation();

    assert!(ctx.observe(&anim, crate::frame::Lane::Rebuild).is_none());
}

#[tokio::test]
async fn observe_animation_returns_none_without_current_element_id() {
    use crate::animation::{AnimationClock, AnimationController, FakeAnimationClock};
    use crate::scheduler::SchedulerBinding;
    use std::time::Instant;

    let runtime = tokio::runtime::Handle::current();
    let (scheduler, _rx) = build_scheduler();
    let signal = scheduler.redraw_signal();
    let registry = Arc::new(DirtyRegistry::with_redraw_signal(signal));
    // current_element_id stays None.
    let ctx = MountContext::new(runtime, scheduler).with_dirty_registry(registry);

    let clock = Arc::new(FakeAnimationClock::new(Instant::now()));
    let (sched_tx, _sched_rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, sched_tx);
    let controller = AnimationController::new(
        &binding,
        crate::frame::Lane::Layout,
        crate::frame::Activity::Essential,
    );
    let anim = controller.animation();

    assert!(ctx.observe(&anim, crate::frame::Lane::Rebuild).is_none());
}

// ----- on_frame / request_layout -----

/// STATE-13 by construction: a registration made through the mount context
/// targets the element being mounted, so each firing names that node.
#[tokio::test]
async fn on_frame_targets_the_element_being_mounted() {
    use crate::frame::{Activity, ControlFlow, Lane};

    let (mut ctx, _rx) = setup_test_context();
    let id = ElementId::new();
    ctx.set_current_element_id(Some(id));
    let _targeted = ctx.on_frame(Lane::Paint, Activity::Essential, |_| ControlFlow::Continue);
    ctx.set_current_element_id(None);
    let _untargeted = ctx.on_frame(Lane::Paint, Activity::Essential, |_| ControlFlow::Continue);
    let fired = ctx
        .scheduler()
        .fire_at(ctx.scheduler().current_frame_time());
    assert!(fired.lanes.contains(Lane::Paint));
    assert_eq!(
        fired.paint_targets,
        vec![id],
        "only the registration made while mounting `id` targets it"
    );
}

/// PERF-07: a mount-context relayout request names its node.
#[tokio::test]
async fn request_layout_is_an_attributed_layout_target() {
    use crate::frame::Lane;

    let (ctx, _rx) = setup_test_context();
    let id = ElementId::new();
    ctx.request_layout(id);
    let fired = ctx
        .scheduler()
        .fire_at(ctx.scheduler().current_frame_time());
    assert!(fired.lanes.contains(Lane::Layout));
    assert_eq!(fired.layout_targets, vec![id]);
}

/// KUI v2 V1: a Layout-lane observation attributes a relayout to the element
/// and repaints it, with no rebuild mark. AnimatedSize ticks therefore re-lay
/// only their own relayout boundary (PERF-06).
#[tokio::test]
async fn a_layout_lane_observation_attributes_a_relayout_without_a_rebuild() {
    use crate::animation::{AnimationClock, AnimationController, FakeAnimationClock};
    use crate::frame::{Activity, Lane};
    use crate::scheduler::SchedulerBinding;
    use std::time::Instant;

    let (ctx, registry, _rx, id) = setup_observable_context();
    let clock = Arc::new(FakeAnimationClock::new(Instant::now()));
    let (sched_tx, _sched_rx) = mpsc::channel(8);
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, sched_tx);
    let controller = AnimationController::new(&binding, Lane::Layout, Activity::Essential);
    let _subscription = ctx
        .observe(&controller.animation(), Lane::Layout)
        .expect("observable context returns Some");
    controller.set_value(0.5);
    assert!(registry.is_layout_changed(id));
    assert!(registry.is_paint_only(id));
    assert!(!registry.has_rebuild_dirty());
}
