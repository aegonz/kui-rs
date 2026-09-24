//! Tests for `OverlayRoute::on_pop_attempt` / `Popup::on_pop_attempt`
//! (Phase 3 of the unified overlay-route plan).
//!
//! The pop-intercept callback gives a route veto power over its own
//! dismissal. A vetoed pop leaves the overlay mounted — the caller is
//! responsible for any follow-up UI (a confirmation dialog, a toast,
//! etc.). This is the framework primitive that replaces the
//! ad-hoc "is dirty?" checks individual modals had to reimplement.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::*;
use crate::overlay::PopDecision;

fn empty_input_modifiers() -> crate::input::Modifiers {
    crate::input::Modifiers::default()
}

fn press_at(container: &mut ViewContainer, x: f32, y: f32) {
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: empty_input_modifiers(),
        timestamp: EventTimestamp::now(),
    });
}

#[test]
fn veto_keeps_popup_mounted_across_outside_press() {
    let (handle, tx) = test_runtime_and_channel();
    let dismiss_attempts = Arc::new(AtomicUsize::new(0));
    let dismiss_attempts_view = dismiss_attempts.clone();
    let dismiss_fired = Arc::new(AtomicBool::new(false));
    let dismiss_fired_view = dismiss_fired.clone();

    let view_factory: ViewFactory = Box::new(move || {
        let dismiss_attempts = dismiss_attempts_view.clone();
        let dismiss_fired = dismiss_fired_view.clone();
        Box::new(
            crate::component::Empty
                .with_popup(true, || RectView::new().frame_size(100.0, 100.0))
                .placement(crate::overlay::Placement::BottomStart)
                .on_pop_attempt(move || {
                    dismiss_attempts.fetch_add(1, Ordering::Relaxed);
                    PopDecision::Veto
                })
                .on_dismiss(move || dismiss_fired.store(true, Ordering::Relaxed)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    // Outside-press dismisses popups by default (DismissOnOutsidePress
    // barrier). Press well outside the popup content.
    press_at(&mut container, 300.0, 300.0);
    container.rebuild();
    container.layout();

    assert!(
        dismiss_attempts.load(Ordering::Relaxed) >= 1,
        "pop-attempt callback must fire when the barrier requests dismissal"
    );
    assert!(
        !dismiss_fired.load(Ordering::Relaxed),
        "vetoed pop must NOT fire the on_dismiss callback"
    );
}

#[test]
fn vetoed_child_keeps_its_light_dismiss_ancestors_mounted() {
    let (handle, tx) = test_runtime_and_channel();
    let child_attempts = Arc::new(AtomicUsize::new(0));
    let child_dismissed = Arc::new(AtomicBool::new(false));
    let parent_dismissed = Arc::new(AtomicBool::new(false));
    let view_factory: ViewFactory = Box::new({
        let child_attempts = Arc::clone(&child_attempts);
        let child_dismissed = Arc::clone(&child_dismissed);
        let parent_dismissed = Arc::clone(&parent_dismissed);
        move || {
            let child_attempts = Arc::clone(&child_attempts);
            let child_dismissed = Arc::clone(&child_dismissed);
            let parent_dismissed = Arc::clone(&parent_dismissed);
            Box::new(crate::component::Empty.overlay_stack(move |stack| {
                let parent_dismissed = Arc::clone(&parent_dismissed);
                stack.push(
                    1,
                    crate::overlay::OverlayRoute::popup(
                        Rect::from_xywh(10.0, 10.0, 100.0, 30.0),
                        crate::overlay::Placement::BottomStart,
                        Arc::new(|| Box::new(RectView::new().frame_size(160.0, 90.0))),
                    )
                    .on_pop(move || parent_dismissed.store(true, Ordering::SeqCst)),
                );
                let child_attempts = Arc::clone(&child_attempts);
                let child_dismissed = Arc::clone(&child_dismissed);
                stack.push(
                    2,
                    crate::overlay::OverlayRoute::popup(
                        Rect::from_xywh(20.0, 60.0, 140.0, 20.0),
                        crate::overlay::Placement::RightStart,
                        Arc::new(|| Box::new(RectView::new().frame_size(160.0, 90.0))),
                    )
                    .on_pop_attempt(move || {
                        child_attempts.fetch_add(1, Ordering::SeqCst);
                        PopDecision::Veto
                    })
                    .on_pop(move || child_dismissed.store(true, Ordering::SeqCst)),
                );
            }))
        }
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(500.0, 400.0));
    container.rebuild();
    container.layout();
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    press_at(&mut container, 480.0, 380.0);

    assert_eq!(child_attempts.load(Ordering::SeqCst), 1);
    assert!(!child_dismissed.load(Ordering::SeqCst));
    assert!(
        !parent_dismissed.load(Ordering::SeqCst),
        "a vetoed child must protect every lower route in the same causal light-dismiss chain",
    );
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        2,
        "veto must keep the child and its light-dismiss ancestors mounted atomically",
    );
}

#[test]
fn allow_decision_proceeds_with_dismissal() {
    let (handle, tx) = test_runtime_and_channel();
    let dismiss_fired = Arc::new(AtomicBool::new(false));
    let dismiss_fired_view = dismiss_fired.clone();

    let view_factory: ViewFactory = Box::new(move || {
        let dismiss_fired = dismiss_fired_view.clone();
        Box::new(
            crate::component::Empty
                .with_popup(true, || RectView::new().frame_size(100.0, 100.0))
                .placement(crate::overlay::Placement::BottomStart)
                .on_pop_attempt(|| PopDecision::Allow)
                .on_dismiss(move || dismiss_fired.store(true, Ordering::Relaxed)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });

    press_at(&mut container, 300.0, 300.0);
    container.rebuild();
    container.layout();

    assert!(
        dismiss_fired.load(Ordering::Relaxed),
        "PopDecision::Allow must let on_dismiss fire"
    );
}
