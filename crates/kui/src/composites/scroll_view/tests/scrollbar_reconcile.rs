//! Scrollbar removal by `reconcile_scrollbar_children`: a bar that unmounts
//! while hovered never receives the `MouseLeft` that would release its hold,
//! so the removal releases it. It releases a drag hold too, whose session
//! end otherwise reaches the scroll view only at the next layout.

use super::support::*;

use super::super::scrollbar::ScrollbarPendingAction;
use crate::animation::Transaction;

/// 2,000 px of content overflows a 200 px viewport.
const OVERFLOWS: Size = Size::new(300.0, 200.0);
/// The same content fits a 2,000 px viewport.
const FITS: Size = Size::new(300.0, 2_000.0);

/// Owns what a test `LayoutCtx` borrows, so one element can be laid out
/// several times under changing constraints.
struct Fixture {
    env: Environment,
    owner: LayoutOwner,
    transaction: Transaction,
}

impl Fixture {
    fn new() -> Self {
        Self {
            env: Environment::new(),
            owner: LayoutOwner::new(),
            transaction: Transaction::default(),
        }
    }

    fn build(&self, view: ScrollView<RectView>) -> ScrollViewElement {
        let harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = harness.build_context(&self.env);
        view.build(&mut build_ctx)
    }

    fn lay_out(&mut self, element: &mut ScrollViewElement, size: Size) {
        let mut ctx = LayoutCtx::for_test(&mut self.owner, &self.env, &self.transaction);
        Element::layout(element, BoxConstraints::tight(size), &mut ctx);
    }
}

/// Run every animation the scroll view started to its end.
fn settle(binding: &Arc<SchedulerBinding>) {
    let t = binding.current_frame_time();
    pump(binding, t);
    pump(binding, t + Duration::from_secs(1));
}

/// The bar's visuals as a fresh build has them: unlit, collapsed, no track,
/// nothing animating and no idle fade armed.
fn assert_at_rest(element: &ScrollViewElement) {
    let thickness = element.scrollbar_style().thickness;
    assert_eq!(element.scrollbar_opacity.value(), 0.0, "opacity");
    assert_eq!(*element.scrollbar_opacity.target(), 0.0, "opacity target");
    assert_eq!(
        element.scrollbar_strip_thickness.value(),
        thickness,
        "strip"
    );
    assert_eq!(
        *element.scrollbar_strip_thickness.target(),
        thickness,
        "strip target"
    );
    assert_eq!(element.scrollbar_track_alpha.value(), 0.0, "track alpha");
    assert_eq!(
        *element.scrollbar_track_alpha.target(),
        0.0,
        "track alpha target"
    );
    assert!(
        !element.scrollbar_opacity.is_animating()
            && !element.scrollbar_strip_thickness.is_animating()
            && !element.scrollbar_track_alpha.is_animating(),
        "no scrollbar animation may run for a bar at rest"
    );
    assert!(
        element.scrollbar_idle_handle.is_none(),
        "no idle fade may be armed for a bar at rest"
    );
    let shared = element.shared.lock();
    assert_eq!(shared.idle_fade_deadline, None);
    assert!(!shared.idle_fade_pending);
}

#[test]
fn removing_a_hovered_scrollbar_clears_its_hover_and_rests_the_next_bar() {
    let mut fixture = Fixture::new();
    let mut element = fixture.build(ScrollView::vertical(RectView::new().size(300.0, 2_000.0)));
    fixture.lay_out(&mut element, OVERFLOWS);
    let (binding, registry) = attach_scrollbar_animators_with_registry(&mut element);
    let expanded = element.scrollbar_style().thickness_expanded;

    // The pointer enters the bar, which holds it lit and expanded.
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    fixture.lay_out(&mut element, OVERFLOWS);
    settle(&binding);
    assert_eq!(element.scrollbar_opacity.value(), 1.0);
    assert_eq!(element.scrollbar_strip_thickness.value(), expanded);

    // The content stops overflowing under the pointer: the bar unmounts and
    // never gets its `MouseLeft`.
    registry.clear();
    fixture.lay_out(&mut element, FITS);
    assert_eq!(element.scrollbar_slot(Axis::Vertical), None);
    assert!(
        !element.scrollbar_hover(),
        "an unmounted bar must not keep the scroll view hovered"
    );
    assert_at_rest(&element);
    assert!(
        !registry.has_dirty(),
        "parking the visuals of a bar that is gone must not ask for another frame"
    );

    // Overflow again: the new bar mounts as a fresh build mounts it.
    fixture.lay_out(&mut element, OVERFLOWS);
    assert!(element.scrollbar_slot(Axis::Vertical).is_some());
    assert!(!element.scrollbar_hover());
    assert_at_rest(&element);
    let shared = element.shared.lock();
    assert_eq!(shared.opacity, 0.0, "the new bar must draw unlit");
    assert_eq!(shared.strip_thickness, element.scrollbar_style().thickness);
    assert_eq!(shared.track_alpha, 0.0);
}

#[test]
fn removing_a_dragged_scrollbar_clears_its_drag_and_rests_the_next_bar() {
    let mut fixture = Fixture::new();
    let mut element = fixture.build(ScrollView::vertical(RectView::new().size(300.0, 2_000.0)));
    fixture.lay_out(&mut element, OVERFLOWS);
    let (_binding, registry) = attach_scrollbar_animators_with_registry(&mut element);

    // A thumb press queues `BeginDrag`; the next layout enters the drag,
    // whose hold snaps the bar lit and expanded in that layout.
    element
        .shared
        .lock()
        .push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Vertical,
        });
    fixture.lay_out(&mut element, OVERFLOWS);
    assert_eq!(element.scrollbar_drag_axis(), Some(Axis::Vertical));
    assert_eq!(
        element.scrollbar_strip_thickness.value(),
        element.scrollbar_style().thickness_expanded
    );
    assert!(!element.scrollbar_strip_thickness.is_animating());

    registry.clear();
    fixture.lay_out(&mut element, FITS);
    assert_eq!(element.scrollbar_slot(Axis::Vertical), None);
    assert_eq!(
        element.scrollbar_drag_axis(),
        None,
        "an unmounted bar must not keep the scroll view dragged"
    );
    assert_at_rest(&element);
    assert!(
        !registry.has_dirty(),
        "parking the held bar's visuals must not ask for another frame"
    );

    // The host then cancels the session whose holder is gone, and its
    // `EndDrag` returns the activity to idle before the bar comes back.
    element
        .shared
        .lock()
        .push_action(ScrollbarPendingAction::EndDrag {
            axis: Axis::Vertical,
        });
    fixture.lay_out(&mut element, OVERFLOWS);
    assert!(element.scrollbar_slot(Axis::Vertical).is_some());
    assert_eq!(element.activity, ScrollActivity::Idle);
    assert_eq!(element.scrollbar_drag_axis(), None);
    assert_at_rest(&element);
}

#[test]
fn a_bar_restored_while_its_drag_is_live_takes_the_drag_back() {
    let mut fixture = Fixture::new();
    let mut element = fixture.build(ScrollView::vertical(RectView::new().size(300.0, 2_000.0)));
    fixture.lay_out(&mut element, OVERFLOWS);
    element
        .shared
        .lock()
        .push_action(ScrollbarPendingAction::BeginDrag {
            axis: Axis::Vertical,
        });
    fixture.lay_out(&mut element, OVERFLOWS);

    // A sizing pass removes the bar and a later pass of the same layout puts
    // it back, before the host checks the session's holder: the drag is
    // still live, so the restored bar (same id) must keep holding it.
    fixture.lay_out(&mut element, FITS);
    assert_eq!(element.scrollbar_drag_axis(), None);
    fixture.lay_out(&mut element, OVERFLOWS);
    let slot = element
        .scrollbar_slot(Axis::Vertical)
        .expect("overflow restores the bar");
    assert_eq!(element.scrollbar_drag_axis(), Some(Axis::Vertical));
    assert!(
        element.children[slot].retains_pointer_session(),
        "the restored bar must keep the live drag session"
    );
}

#[test]
fn removing_a_hovered_bar_lets_the_remaining_bar_fade_as_after_a_leave() {
    let mut fixture = Fixture::new();
    let mut element = fixture.build(
        ScrollView::new(RectView::new().size(1_000.0, 1_000.0)).direction(ScrollDirection::Both),
    );
    fixture.lay_out(&mut element, Size::new(300.0, 200.0));
    let binding = attach_scrollbar_animators(&mut element);
    let thickness = element.scrollbar_style().thickness;
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    fixture.lay_out(&mut element, Size::new(300.0, 200.0));
    settle(&binding);

    // The height now fits, the width still overflows: the hovered vertical
    // bar goes and the horizontal one stays.
    fixture.lay_out(&mut element, Size::new(300.0, 1_000.0));
    assert_eq!(element.scrollbar_slot(Axis::Vertical), None);
    assert!(element.scrollbar_slot(Axis::Horizontal).is_some());
    assert!(!element.scrollbar_hover());
    // The remaining bar collapses and arms its idle fade, as it does when
    // the pointer leaves a bar.
    assert_eq!(*element.scrollbar_strip_thickness.target(), thickness);
    assert_eq!(*element.scrollbar_track_alpha.target(), 0.0);
    assert_eq!(*element.scrollbar_opacity.target(), 1.0);
    assert!(element.scrollbar_idle_handle.is_some());
    assert!(element.shared.lock().idle_fade_deadline.is_some());
}
