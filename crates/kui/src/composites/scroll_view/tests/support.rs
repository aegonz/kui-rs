//! Helpers shared across the scroll_view test submodules.
//!
//! Re-exports text_field-style: cluster files do `use super::support::*;`
//! and pick up both production types and the helpers below in one shot.

#![allow(dead_code)] // submodules may not use every helper

pub(super) use super::super::*;

pub(super) use std::sync::Arc;
pub(super) use std::time::Duration;

pub(super) use crate::animation::{AnimationClock, FakeAnimationClock};
pub(super) use crate::component::{Empty, EventTimestamp, PointerGestureEvent, RectView};
pub(super) use crate::environment::Environment;
pub(super) use crate::input::{ScrollDelta, TouchPhase};
pub(super) use crate::reactive::DirtyRegistry;
pub(super) use crate::scheduler::SchedulerBinding;
pub(super) use crate::style::Color;

/// Wire the three scrollbar animation fields to a freshly constructed
/// [`SchedulerBinding`] backed by a [`FakeAnimationClock`]. Tests that
/// need to time-travel into an animation should call this once after
/// build + initial layout, then drive frames via [`pump`].
///
/// Also assigns the binding to `element.scheduler` so
/// `arm_scrollbar_idle_fade` finds a scheduler when invoked by event
/// flow during the test.
pub(super) fn attach_scrollbar_animators(element: &mut ScrollViewElement) -> Arc<SchedulerBinding> {
    attach_scrollbar_animators_with_registry(element).0
}

/// Variant of [`attach_scrollbar_animators`] that exposes the dirty registry
/// so paint/layout routing can be asserted directly.
pub(super) fn attach_scrollbar_animators_with_registry(
    element: &mut ScrollViewElement,
) -> (Arc<SchedulerBinding>, Arc<DirtyRegistry>) {
    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0));
    let tx = crate::app::wake::WakeSlot::new();
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    let registry = Arc::new(DirtyRegistry::new());
    let id = element.id;
    element.scrollbar_opacity.attach_explicit(
        &binding,
        Some((Arc::clone(&registry), id)),
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    element.scrollbar_strip_thickness.attach_explicit(
        &binding,
        Some((Arc::clone(&registry), id)),
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    element.scrollbar_track_alpha.attach_explicit(
        &binding,
        Some((Arc::clone(&registry), id)),
        crate::frame::Lane::Paint,
        crate::frame::Activity::Essential,
    );
    element.scheduler = Some(Arc::clone(&binding));
    (binding, registry)
}

/// Pump a single frame so any active controllers advance to `t`. After
/// this returns, `AnimatedField::value()` reflects the controller's
/// state at frame time `t`.
pub(super) fn pump(binding: &Arc<SchedulerBinding>, t: Instant) {
    binding.fire_at(t);
}

pub(super) fn scroll_event_at(
    x: f32,
    y: f32,
    delta: ScrollDelta,
    instant: Instant,
) -> PointerSignalEvent {
    PointerSignalEvent::Scroll {
        delta,
        x,
        y,
        timestamp: EventTimestamp {
            instant,
            received: instant,
            tick: 0,
        },
    }
}

pub(super) fn flick_through(
    element: &mut ScrollViewElement,
    bounds: Rect,
    start: Instant,
    per_frame_dy: f64,
) {
    let started = PointerGestureEvent::PanZoomStart {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start,
            received: start,
            tick: 0,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(element, &started, bounds);
    for i in 0..5_u64 {
        let event = PointerGestureEvent::PanZoomUpdate {
            pan_delta: (0.0, per_frame_dy as f32),
            scale_delta: 0.0,
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp {
                instant: start + Duration::from_millis(i * 16),
                received: start + Duration::from_millis(i * 16),
                tick: i,
            },
        };
        crate::component::AnyElement::on_pointer_gesture(element, &event, bounds);
    }
    let ended = PointerGestureEvent::PanZoomEnd {
        x: 10.0,
        y: 10.0,
        timestamp: EventTimestamp {
            instant: start + Duration::from_millis(80),
            received: start + Duration::from_millis(80),
            tick: 80,
        },
    };
    crate::component::AnyElement::on_pointer_gesture(element, &ended, bounds);
}

/// Build a vertical scroll view sized 300×200 with 300×2000 content so
/// the bar is interactable (max_y = 1800) and visible in `Always` mode.
///
/// Pins `min_thumb_length = 20` so established drag-math assertions
/// (`thumb = 20 → travel = 180 → 30 px drag = 300 px scroll`) stay
/// deterministic regardless of the framework's default minimum, which
/// is a visual choice independent of drag arithmetic.
pub(super) fn make_interactive_vertical_scroll() -> (ScrollViewElement, Rect) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 2000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always)
        .scrollbar_style(ScrollbarStyle {
            min_thumb_length: 20.0,
            ..ScrollbarStyle::default()
        });
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 200.0);
    (element, bounds)
}

// --- Helpers moved here from element_methods.rs / momentum.rs ---

pub(super) fn make_decay_ready_scroll_view() -> (ScrollViewElement, Rect, Instant) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 5000.0));
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 300.0, 200.0);
    (element, bounds, Instant::now())
}

/// Like [`make_decay_ready_scroll_view`] but additionally attaches a
/// [`SchedulerBinding`] (backed by [`FakeAnimationClock`]) to the
/// element's [`MomentumState`]. Returns the binding so tests can drive
/// frames via [`pump`].
///
/// In the push-based momentum model, offsets are only written by the
/// per-axis controller listeners which fire from scheduler ticks. Tests
/// that need to observe offset advancement under decay must drive the
/// binding forward across the desired time window.
pub(super) fn make_decay_ready_scroll_view_with_binding()
-> (ScrollViewElement, Rect, Instant, Arc<SchedulerBinding>) {
    let (mut element, bounds, start) = make_decay_ready_scroll_view();
    let clock = Arc::new(FakeAnimationClock::new(start));
    let tx = crate::app::wake::WakeSlot::new();
    let binding = SchedulerBinding::new(clock as Arc<dyn AnimationClock>, tx);
    let registry = Arc::new(DirtyRegistry::new());
    let id = element.id;
    element
        .momentum
        .attach(Arc::clone(&binding), Arc::clone(&registry), id);
    element.scheduler = Some(Arc::clone(&binding));
    (element, bounds, start, binding)
}

pub(super) fn make_scroll_view_with_physics(physics: ScrollPhysics) -> (ScrollViewElement, Rect) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view =
        ScrollView::vertical(RectView::new().fill(Color::RED).size(300.0, 5000.0)).physics(physics);
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(300.0, 200.0)),
        &mut layout_ctx,
    );
    (element, Rect::from_xywh(0.0, 0.0, 300.0, 200.0))
}
