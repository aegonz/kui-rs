//! Change-gate for the per-frame accessibility tree rebuild.
//!
//! `accessibility_update` must skip the O(tree) walk + the cross-thread
//! `TreeUpdate` send on a frame that changes nothing the a11y tree depends
//! on (the mouse-move / paint-only hot path), while never skipping a frame
//! that does (correctness for screen readers).

use super::*;

use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn registry_accessibility_lane_bypasses_rebuild_layout_and_spatial_work() {
    let runs = Arc::new(AtomicUsize::new(0));
    let runs_for_factory = Arc::clone(&runs);
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        runs_for_factory.fetch_add(1, Ordering::Relaxed);
        Box::new(Button::text("ok"))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some()
    );

    let semantic_owner = ElementId::new();
    let factory_before = runs.load(Ordering::Relaxed);
    let spatial_before = container.spatial_index_bulk_rebuilds();
    let overlay_before = container.overlay_collect_walk_invocations();
    container
        .dirty_registry()
        .record_accessibility_changed(semantic_owner);

    assert!(!container.rebuild(), "semantic dirt must not reconcile");
    container.layout();
    assert_eq!(runs.load(Ordering::Relaxed), factory_before);
    assert_eq!(container.spatial_index_bulk_rebuilds(), spatial_before);
    assert_eq!(container.overlay_collect_walk_invocations(), overlay_before);
    assert!(
        container
            .dirty_registry()
            .is_accessibility_changed(semantic_owner),
        "rebuild and layout must not drain semantic dirt",
    );

    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "the actual accessibility gate must consume the lane and emit",
    );
    assert!(
        !container
            .dirty_registry()
            .is_accessibility_changed(semantic_owner)
    );
}

#[test]
fn inactive_adapter_drains_registry_lane_into_sticky_a11y_latch() {
    use std::sync::atomic::AtomicBool;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let active = Arc::new(AtomicBool::new(false));
    container.set_accessibility_activation(Arc::clone(&active));
    container.resize(Size::new(100.0, 60.0));
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none()
    );

    let semantic_owner = ElementId::new();
    container
        .dirty_registry()
        .record_accessibility_changed(semantic_owner);
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_none()
    );

    assert!(!container.dirty_registry().has_accessibility_changed());
    assert!(
        container.a11y_dirty,
        "inactive accessibility must retain the semantic change in the gate latch",
    );
    active.store(true, Ordering::Release);
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_some()
    );
}

#[test]
fn clean_paint_only_frame_skips_the_accessibility_walk() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));

    // First produced frame establishes the tree → must emit.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "the first frame must emit to establish the AccessKit tree",
    );

    // Second frame: nothing changed (no rebuild, no layout, no focus move, no
    // announcement) → the gate must skip the rebuild + send.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "a clean repeat frame must not rebuild the a11y tree",
    );
}

#[test]
fn pending_announcement_forces_an_accessibility_emit() {
    use crate::accessibility::AnnouncementPriority;

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));

    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some()
    );

    // An announcement queued on an otherwise-clean frame must still force an
    // emit — `accessibility_tree_update` is what drains the announcer queue.
    container
        .announcer()
        .announce("Saved", AnnouncementPriority::Polite);
    let rebuilt = container.rebuild();
    container.layout();
    let update = container
        .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
        .update
        .expect("a pending announcement must force an emit");
    assert!(
        update.nodes.iter().any(|(_, n)| n.label() == Some("Saved")),
        "the forced emit must carry the queued announcement",
    );
}

/// Audit G7: with no assistive technology active, N produced frames —
/// including frames that rebuild AND re-lay the tree — must perform ZERO
/// full AccessKit tree builds (and therefore zero cross-thread sends).
/// AccessKit's laziness lives in the `update_if_active` closure; building
/// the update eagerly on the producer side defeated it: every data tick
/// paid the O(tree) walk with per-node child-id Vec allocations only for
/// the adapter to discard the result.
#[test]
fn inactive_adapter_skips_every_accessibility_tree_build() {
    use std::sync::atomic::AtomicBool;

    let obs = Observable::new("alpha".to_string());
    let factory_obs = obs.clone();
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.read(&factory_obs);
                Box::new(TextView::new(format!("Value {value}")).frame_size(160.0, 30.0))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    // Windowed shape: latch starts inactive (no AT connected).
    let latch = Arc::new(AtomicBool::new(false));
    container.set_accessibility_activation(Arc::clone(&latch));
    container.resize(Size::new(400.0, 300.0));

    let builds_before = container.a11y_tree_build_invocations();

    // First frame plus three live data ticks — every one runs rebuild and
    // layout, the worst case for the eager builder.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "no AT is active: nothing may be built or sent",
    );
    for value in ["beta", "gamma", "delta"] {
        obs.set(value.to_string());
        let rebuilt = container.rebuild();
        container.layout();
        assert!(
            container
                .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
                .update
                .is_none(),
            "no AT is active: a data tick must not emit",
        );
    }

    let builds = container.a11y_tree_build_invocations() - builds_before;
    assert_eq!(
        builds, 0,
        "{builds} full AccessKit tree builds ran with no assistive tech \
         active; expected 0 (audit G7)",
    );
}

/// Audit G7 counterpart: flipping the latch active (the AccessKit
/// activation handler firing on AT connect) must emit ONE full tree on
/// the next produced frame even if that frame is otherwise clean — the
/// adapter sits in placeholder state after `request_initial_tree`
/// returned `None` and is waiting for exactly this full update. After
/// that, the ordinary change gate resumes.
#[test]
fn activation_emits_one_full_tree_then_change_gates_resume() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    let latch = Arc::new(AtomicBool::new(false));
    container.set_accessibility_activation(Arc::clone(&latch));
    container.resize(Size::new(100.0, 60.0));

    // Inactive: establish steady state with zero emits.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none()
    );

    // AT connects (activation handler stores true + requests a redraw).
    latch.store(true, Ordering::Release);
    let rebuilt = container.rebuild();
    container.layout();
    let update = container
        .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
        .update
        .expect("activation must force one full-tree emit on a clean frame");
    assert!(
        !update.nodes.is_empty(),
        "the activation emit must carry the full tree for the placeholder adapter",
    );

    // Steady state again: the change gate is back in force.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "after the activation emit, clean frames must skip again",
    );
}

/// Audit G7 (a11y_dirty scoping): a layout pass that re-lays NOTHING —
/// the incremental branch with no enqueued boundaries — must not mark
/// the accessibility tree dirty. Before the fix `layout()` set
/// `a11y_dirty = true` unconditionally on entry, so any layout pass
/// forced a full a11y rebuild + send even when no bounds moved.
#[test]
fn noop_incremental_layout_does_not_mark_a11y_dirty() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));

    // Establish (first frame is a full relayout → must emit).
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some()
    );

    // Force a layout pass with nothing to re-lay: needs_layout set, no
    // full-relayout trigger, no structural change, no dirty boundaries.
    container.needs_layout = true;
    container.layout();
    assert!(
        container
            .accessibility_update(false, crate::frame::WorkBudget::unbounded())
            .update
            .is_none(),
        "a layout pass that moved no bounds must not force an a11y emit",
    );

    // Counterpart: a full relayout genuinely moves bounds → emits.
    container.resize(Size::new(160.0, 80.0));
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "a full relayout (resize) must still force an a11y emit",
    );
}

#[test]
fn an_accessibility_only_event_forces_a_fresh_emit() {
    // An event result that flags `needs_accessibility` — an in-place semantic
    // update with no tree rebuild and no layout — still changes the a11y tree,
    // so the gate must emit on the next frame even though `rebuild()` is false
    // and layout is a no-op. (See `overlays_and_state::
    // accessibility_only_event_result_requests_frame_without_layout`.)
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("ok")));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(100.0, 60.0));

    // Establish, then reach a clean steady state that would otherwise skip.
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some()
    );
    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_none()
    );

    // Accessibility-only event result (no rebuild, no layout).
    container.apply_event_result(&crate::component::EventOutcome::accessibility());

    let rebuilt = container.rebuild();
    container.layout();
    assert!(
        container
            .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
            .update
            .is_some(),
        "an accessibility-only event must force a fresh a11y emit",
    );
}
