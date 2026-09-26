use super::*;
use crate::component::primitives::RectView;
use crate::component::{
    BuildContext, Empty, EventContext, EventInvalidation, EventOutcome, EventPhase, EventTimestamp,
    InputEvent, View,
};
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::layout::LayoutOwner;
use crate::lifecycle::MountContext;
use crate::style::Color;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// A target-phase `EventContext` whose `target_id` is `id`, i.e. the event was
/// dispatched genuinely TO this element (not broadcast to it as a container
/// child). `TooltipElement::on_event` gates show/hide on `target_id == self.id`,
/// so isolation tests that exercise the hover path must target the element —
/// `EventContext::test_default()`'s sentinel id would be treated as a broadcast.
fn target_ctx(id: ElementId) -> EventContext {
    EventContext::new(EventPhase::Target, id).with_current(id)
}

/// Create a test mount context (doesn't require a full runtime).
fn test_mount_context() -> MountContext {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    MountContext::new(runtime.handle().clone(), h.scheduler)
}

// Test view with lifecycle tracking
struct TrackedView {
    mount_count: Arc<AtomicU32>,
    unmount_count: Arc<AtomicU32>,
}

impl TrackedView {
    fn new(mount_count: Arc<AtomicU32>, unmount_count: Arc<AtomicU32>) -> Self {
        Self {
            mount_count,
            unmount_count,
        }
    }
}

struct TrackedElement {
    id: crate::interaction::ElementId,
    mount_count: Arc<AtomicU32>,
    unmount_count: Arc<AtomicU32>,
}

impl View for TrackedView {
    type Element = TrackedElement;

    fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
        TrackedElement {
            id: crate::interaction::ElementId::new(),
            mount_count: self.mount_count.clone(),
            unmount_count: self.unmount_count.clone(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
        false
    }
}

impl Element for TrackedElement {
    fn element_id(&self) -> crate::interaction::ElementId {
        self.id
    }

    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

#[test]
fn test_tooltip_new() {
    let view = Tooltip::new(Empty, "Help text");
    assert_eq!(view.text.as_deref(), Some("Help text"));
    assert!(matches!(view.placement, Placement::Top));
    assert_eq!(view.delay, DEFAULT_TOOLTIP_DELAY);
}

#[test]
fn test_tooltip_placement() {
    let view = Tooltip::new(Empty, "Help").placement(Placement::Bottom);
    assert!(matches!(view.placement, Placement::Bottom));
}

#[test]
fn test_tooltip_delay() {
    let view = Tooltip::new(Empty, "Help").delay(Duration::from_secs(1));
    assert_eq!(view.delay, Duration::from_secs(1));
}

#[test]
fn test_tooltip_build() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Tooltip::new(Empty, "Help text")
        .placement(Placement::Bottom)
        .delay(Duration::from_secs(2));

    let element = view.build(&mut ctx);

    assert_eq!(element.text(), Some("Help text"));
    assert!(matches!(element.placement(), Placement::Bottom));
    assert_eq!(element.delay(), Duration::from_secs(2));
    assert!(!element.is_hovered());
}

#[test]
fn test_tooltip_rebuild() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view1 = Tooltip::new(Empty, "Text 1");
    let mut element = view1.build(&mut ctx);

    let view2 = Tooltip::new(Empty, "Text 2").placement(Placement::Right);
    let changed = view2.rebuild(&mut element, &mut ctx);

    assert!(changed);
    assert_eq!(element.text(), Some("Text 2"));
    assert!(matches!(element.placement(), Placement::Right));
}

#[test]
fn test_tooltip_rebuild_no_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Tooltip::new(Empty, "Text");
    let mut element = view.build(&mut ctx);

    let changed = view.rebuild(&mut element, &mut ctx);
    assert!(!changed);
}

#[test]
fn delayed_enter_and_pre_deadline_leave_are_ignored() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Tooltip::new(Empty, "Help");
    let mut element = view.build(&mut ctx);
    let eid = element.id;
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

    assert!(!element.is_hovered());

    // A delayed enter changes hover state but not the emitted request set.
    // The timer owns the later wake and provider-sync request.
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert!(element.is_hovered());

    let result = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert_eq!(result, EventOutcome::ignored());
    assert!(!element.is_hovered());
}

#[test]
fn zero_delay_visibility_changes_redraw_and_request_provider_sync() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help").delay(Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    element.overlay_registry = Some(registry.clone());
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

    let enter = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        bounds,
    );
    assert_eq!(enter, EventOutcome::redraw());
    assert!(registry.take_sync_requested());
    assert!(!registry.take_sync_requested());

    let leave = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        bounds,
    );
    assert_eq!(leave, EventOutcome::redraw());
    assert!(registry.take_sync_requested());
}

#[test]
fn layout_time_arming_visibility_change_requests_provider_sync() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help").delay(Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    element.overlay_registry = Some(registry.clone());
    assert!(!element.set_armed(false));

    let enter = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
    );
    assert_eq!(enter, EventOutcome::ignored());
    assert!(!registry.take_sync_requested());

    assert!(element.set_armed(true));
    assert!(registry.take_sync_requested());
}

#[test]
fn visible_follow_cursor_move_requests_provider_sync() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help")
        .delay(Duration::ZERO)
        .follow_cursor();
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    element.overlay_registry = Some(registry.clone());
    let bounds = Rect::from_xywh(0.0, 0.0, 40.0, 40.0);

    let _ = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        bounds,
    );
    assert!(registry.take_sync_requested());
    element.scheduler = Some(Arc::clone(&harness.scheduler));
    let now = std::time::Instant::now();
    let quiet = harness.scheduler.fire_at(now);
    assert!(
        quiet.lanes.is_empty(),
        "precondition: no demand before the move"
    );
    harness.scheduler.recycle(quiet);

    let moved = crate::component::EventHandler::on_passive_hover_move(
        &mut element,
        Point::new(12.0, 14.0),
        bounds,
    );
    assert_eq!(moved, EventInvalidation::PAINT);
    assert!(registry.take_sync_requested());
    // The overlay re-collects at the new point in a Rebuild frame.
    let fired = harness.scheduler.fire_at(now);
    assert!(fired.lanes.contains(crate::frame::Lane::Rebuild));
}

#[tokio::test(flavor = "current_thread")]
async fn delayed_dwell_requests_sync_before_scheduling_frame() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help").delay(Duration::from_millis(1));
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    let mut mount = MountContext::new(tokio::runtime::Handle::current(), harness.scheduler.clone())
        .with_overlay_providers(registry.clone());
    crate::component::AnyElement::on_mount(&mut element, &mut mount);

    let enter = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
    );
    assert_eq!(enter, EventOutcome::ignored());
    assert!(!registry.take_sync_requested());

    // The dwell is a Rebuild-lane frame registration. The first firing
    // anchors its 1 ms deadline and shows nothing.
    let now = std::time::Instant::now();
    let anchor = harness.scheduler.fire_at(now);
    assert!(!registry.take_sync_requested());
    assert!(!element.should_show());
    harness.scheduler.recycle(anchor);

    // The firing at the deadline raises the sync before it returns the
    // Rebuild demand that schedules the frame.
    let due = harness.scheduler.fire_at(now + Duration::from_millis(1));
    assert!(due.lanes.contains(crate::frame::Lane::Rebuild));
    assert!(registry.take_sync_requested());
    assert!(element.should_show());
}

/// F-1: the dwell runs from the start of the frame that anchors it, and it
/// elapses in the frame that starts at its deadline, also when that frame's
/// slot began before it. Read against V(k), the deadline would read as ahead
/// there and the tooltip would wait for the next slot.
#[tokio::test(flavor = "current_thread")]
async fn a_dwell_elapses_in_a_frame_that_starts_at_its_deadline_mid_slot() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let delay = Duration::from_millis(100);
    let view = Tooltip::new(Empty, "Help").delay(delay);
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    let mut mount = MountContext::new(tokio::runtime::Handle::current(), harness.scheduler.clone())
        .with_overlay_providers(registry.clone());
    crate::component::AnyElement::on_mount(&mut element, &mut mount);
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
    );

    // The anchoring frame starts 2 ms into its slot.
    let slot = std::time::Instant::now();
    let hovered = slot + Duration::from_millis(2);
    let anchor = harness.scheduler.fire_mid_slot(slot, hovered);
    harness.scheduler.recycle(anchor);
    let due = hovered + delay;
    let early = harness.scheduler.fire_mid_slot(
        due - Duration::from_millis(3),
        due - Duration::from_millis(1),
    );
    assert!(
        !early.lanes.contains(crate::frame::Lane::Rebuild),
        "the dwell has not elapsed 1 ms before its deadline"
    );
    harness.scheduler.recycle(early);
    assert!(!element.should_show());

    let fired = harness
        .scheduler
        .fire_mid_slot(due - Duration::from_millis(3), due);
    assert!(fired.lanes.contains(crate::frame::Lane::Rebuild));
    assert!(registry.take_sync_requested());
    assert!(
        element.should_show(),
        "the dwell elapsed at the frame's start"
    );
}

/// A dwell the frame clock cannot represent never elapses. `delay` is a
/// public builder with no clamp, and `Instant + Duration::MAX` panics, so
/// the anchoring firing must not overflow inside `SchedulerBinding::fire`.
#[tokio::test(flavor = "current_thread")]
async fn unrepresentable_dwell_never_elapses_and_never_panics() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help").delay(Duration::MAX);
    let mut element = view.build(&mut ctx);
    let id = element.id;
    let registry = crate::component::OverlayProviderRegistry::new();
    let mut mount = MountContext::new(tokio::runtime::Handle::current(), harness.scheduler.clone())
        .with_overlay_providers(registry.clone());
    crate::component::AnyElement::on_mount(&mut element, &mut mount);

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(id),
        Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
    );
    assert!(
        element.is_hovered(),
        "precondition: the enter tracked hover"
    );

    let now = std::time::Instant::now();
    let anchor = harness.scheduler.fire_at(now);
    harness.scheduler.recycle(anchor);
    let later = harness.scheduler.fire_at(now + Duration::from_millis(1));
    assert!(
        !later.lanes.contains(crate::frame::Lane::Rebuild),
        "a stopped dwell demands no further frames"
    );
    assert!(!registry.take_sync_requested());
    assert!(!element.should_show());
    assert_eq!(
        harness.scheduler.next_wake(),
        None,
        "an unrepresentable deadline must not keep the window awake"
    );
}

#[test]
fn follow_cursor_tooltip_ignores_off_anchor_pointer_entered() {
    // Regression (client-app date picker, the persisting case): the active-hover
    // dispatch delivered a `PointerEntered` to a weekend cell's follow-cursor
    // tooltip whose pointer position was ~140 px OUTSIDE the cell's bounds — the
    // hit result's id and path diverged across a rebuild, so a three-phase enter
    // aimed at one element reached this tooltip as the target carrying a far-away
    // pointer position. Captured in `tooltip_debug` logs as
    // `pointer_in_anchor=Some(false)`: the card opened ~140 px from the cursor
    // showing a *different* day's "Markets closed — weekend" text and latched as
    // the active hover oscillated. A follow-cursor tooltip must only open while
    // the pointer is inside its own anchor.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Tooltip::new(Empty, "Markets closed — weekend").follow_cursor();
    let mut element = view.build(&mut ctx);
    let eid = element.id;
    // The weekend cell's anchor: x in [536, 574], y in [764, 802] (the exact
    // bounds from the captured log record).
    let bounds = Rect::from_xywh(536.0, 764.0, 38.0, 38.0);

    assert!(!element.is_hovered());

    // The off-anchor `PointerEntered` (pointer at 396, 811 — far outside the
    // anchor) must NOT open the card.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 396.0,
            y: 811.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert!(
        !element.is_hovered(),
        "a follow-cursor tooltip must NOT open when the PointerEntered position \
         is outside its anchor bounds (off-anchor active-hit divergence)"
    );

    // A `PointerEntered` whose position is inside the anchor opens it normally.
    let result = crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 550.0,
            y: 780.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert_eq!(
        result,
        EventOutcome::ignored(),
        "a delayed enter tracks hover but requests no tree work before the dwell expires",
    );
    assert!(
        element.is_hovered(),
        "a follow-cursor tooltip opens normally when the pointer is over its anchor"
    );
}

#[test]
fn follow_cursor_tooltip_ignores_container_broadcast_enter_and_leave() {
    // Regression (client-app date picker, the over-correction case): a layout
    // container (`Stack`) re-broadcasts non-positional events to ALL its
    // children with the same `ctx`. When the hover target resolved to the grid
    // container, every cell's tooltip received the synthesized `PointerEntered`
    // carrying the CONTAINER's `target_id` (not its own) — opening every cell's
    // card, and the broadcast `MouseLeft` then hid the one genuinely-open card
    // each frame, so the card appeared not to display at all. A tooltip must
    // react only to enter/leave that genuinely target it.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Tooltip::new(Empty, "CARD").follow_cursor();
    let mut element = view.build(&mut ctx);
    let eid = element.id;
    let bounds = Rect::from_xywh(536.0, 764.0, 38.0, 38.0);
    let other = ElementId::new();
    assert_ne!(other, element.id);

    // Broadcast enter (target_id = the container, not us) with the pointer even
    // inside our anchor: must NOT open the card.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 550.0,
            y: 780.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(other),
        bounds,
    );
    assert!(
        !element.is_hovered(),
        "a tooltip must ignore a PointerEntered broadcast from a container \
         (target_id != self.id), even when the pointer is inside its anchor"
    );

    // Genuinely-targeted enter opens it.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 550.0,
            y: 780.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert!(
        element.is_hovered(),
        "a genuinely-targeted in-anchor enter opens the card"
    );

    // Broadcast leave (target_id = the container) must NOT hide the genuinely-
    // open card — this is exactly what flickered the real card off every frame.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(other),
        bounds,
    );
    assert!(
        element.is_hovered(),
        "a broadcast MouseLeft (target_id != self.id) must not hide a genuinely-open card"
    );

    // Genuinely-targeted leave hides it.
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::MouseLeft {
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert!(
        !element.is_hovered(),
        "a genuinely-targeted leave hides the card"
    );
}

#[test]
fn unmount_resets_hover_state() {
    // `hovered` mirrors the hover trackers: it may only be written by a
    // genuinely-targeted enter/leave — or by unmount, because an unmounted
    // element can no longer be a tracker's target. Leaving it latched `true`
    // would make `set_hovered(true)`'s equal-value early-return swallow the
    // next genuine `PointerEntered` (never re-registering the dwell) on
    // any element that is ever unmounted and remounted.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let view = Tooltip::new(Empty, "Help").delay(Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let eid = element.id;
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

    let mut mount_ctx = test_mount_context();
    crate::component::AnyElement::on_mount(&mut element, &mut mount_ctx);
    assert!(element.scheduler.is_some());

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 50.0,
            y: 25.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    );
    assert!(
        element.is_hovered(),
        "precondition: the enter tracked hover"
    );

    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        std::time::Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    crate::component::AnyElement::on_unmount(&mut element, &lifecycle_ctx);
    assert!(
        !element.is_hovered(),
        "unmount must reset `hovered` along with the rest of the dwell state"
    );
    assert!(
        element.scheduler.is_none(),
        "unmount must release the scheduler captured by the prior mount"
    );
}

#[test]
fn tooltip_collects_request_after_delay() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = Tooltip::new(Empty, "Help")
        .placement(Placement::Bottom)
        .delay(Duration::from_millis(10));
    let mut element = view.build(&mut build_ctx);
    let eid = element.id;
    // The current single-pass layout measures and positions the anchor child.
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 20.0,
            y: 30.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        Rect::from_xywh(10.0, 20.0, 100.0, 50.0),
    );

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert!(requests.is_empty());

    // Simulate the hover-delay one-shot firing without actually waiting
    // for the binding clock: the flag is the source of truth that
    // `should_show` consults.
    element
        .delay_elapsed
        .store(true, std::sync::atomic::Ordering::Relaxed);
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);
    // `Element::layout` (no container) only captures the anchor child's
    // LOCAL rect into `anchor_bounds`: the `Empty` anchor is zero-sized, so
    // the local anchor is `Rect::ZERO`. The absolute window origin is
    // resolved post-layout by `refresh_declarative_anchor_overlays` via
    // `anchor_element` (see the end-to-end coverage in
    // `kui-test/tests/overlay_bounds.rs`), so here we pin the LOCAL contract
    // plus the placement + delay.
    assert!(matches!(
        requests[0].kind,
        crate::overlay::OverlayKind::Tooltip {
            anchor,
            placement: Placement::Bottom,
            delay,
            ..
        } if anchor == Rect::ZERO
            && delay == Duration::from_millis(10)
    ));
    // The provider tags the request with its element id so the container
    // can rewrite the anchor origin to absolute window coords.
    assert_eq!(requests[0].anchor_element, Some(element.id));
}

#[test]
fn tooltip_view_factory_can_build_rich_content() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = Tooltip::new_view(Empty, || RectView::filled(Color::RED).size(64.0, 24.0))
        .delay(Duration::ZERO);
    let mut element = view.build(&mut build_ctx);
    let eid = element.id;
    // The current single-pass layout measures and positions the anchor child.
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );
    crate::component::AnyElement::on_event(
        &mut element,
        &InputEvent::PointerEntered {
            x: 20.0,
            y: 30.0,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        Rect::from_xywh(10.0, 20.0, 100.0, 50.0),
    );

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);

    let rich_view = requests[0].build_view();
    let mut rich_element = rich_view.build_any(&mut build_ctx);
    let rich_size = rich_element.layout(
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(rich_size, Size::new(64.0, 24.0));
}

#[test]
fn test_tooltip_lifecycle() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let inner = TrackedView::new(mount_count.clone(), unmount_count.clone());
    let view = Tooltip::new(inner, "Help");
    let mut element = view.build(&mut ctx);

    Reconciler::mount_tree(&mut element, &mut mount_ctx);
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);

    let runtime = mount_ctx.runtime_context().clone();
    Reconciler::unmount_tree(&mut element, &runtime);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

#[test]
fn test_popup_new() {
    let view = Popup::new(Empty, false, || Empty);
    assert!(!view.is_shown);
    assert!(matches!(view.placement, Placement::BottomStart));
    assert!(view.dismiss_on_outside_click);
    assert!(view.dismiss_on_escape);
}

#[test]
fn test_popup_placement() {
    let view = Popup::new(Empty, true, || Empty).placement(Placement::Right);
    assert!(matches!(view.placement, Placement::Right));
}

#[test]
fn test_popup_build_hidden() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Popup::new(Empty, false, || Empty);
    let element = view.build(&mut ctx);

    assert!(!element.is_shown());
    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert!(requests.is_empty());
}

#[test]
fn popup_collects_request_when_shown() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Popup::new(Empty, true, || Empty)
        .placement(Placement::Right)
        .dismiss_on_outside_click(false)
        .dismiss_on_escape(false);
    let mut element = view.build(&mut build_ctx);
    // The current single-pass layout measures and positions the anchor child.
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);
    // `Element::layout` (no container) only captures the anchor child's
    // LOCAL rect into `anchor_bounds`: the `Empty` anchor is zero-sized, so
    // the local anchor is `Rect::ZERO`. The absolute window origin is
    // resolved post-layout by `refresh_declarative_anchor_overlays` via
    // `anchor_element` (end-to-end coverage in
    // `kui-test/tests/overlay_bounds.rs`). Here we pin the LOCAL contract
    // plus the placement + dismiss flags.
    assert!(matches!(
        requests[0].kind,
        crate::overlay::OverlayKind::Popup {
            anchor,
            placement: Placement::Right,
            ..
        } if anchor == Rect::ZERO
    ));
    assert_eq!(requests[0].barrier, BarrierBehavior::None);
    assert!(!requests[0].dismiss_on_outside_press);
    assert!(!requests[0].dismiss_on_escape);
    // The provider tags the request with its element id so the container
    // can rewrite the anchor origin to absolute window coords.
    assert_eq!(requests[0].anchor_element, Some(element.id));
}

#[test]
fn test_popup_lifecycle() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut mount_ctx = test_mount_context();

    let mount_count = Arc::new(AtomicU32::new(0));
    let unmount_count = Arc::new(AtomicU32::new(0));

    let anchor = TrackedView::new(mount_count.clone(), unmount_count.clone());
    let view = Popup::new(anchor, true, || Empty);
    let mut element = view.build(&mut ctx);

    Reconciler::mount_tree(&mut element, &mut mount_ctx);
    // Popup content is mounted by the overlay layer, not by the anchor wrapper.
    assert_eq!(mount_count.load(Ordering::SeqCst), 1);

    let runtime = mount_ctx.runtime_context().clone();
    Reconciler::unmount_tree(&mut element, &runtime);
    assert_eq!(unmount_count.load(Ordering::SeqCst), 1);
}

#[test]
fn popup_view_factory_can_build_rich_content() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = Popup::new(Empty, true, || {
        RectView::filled(Color::RED).size(96.0, 32.0)
    });
    let mut element = view.build(&mut build_ctx);
    // The current single-pass layout measures and positions the anchor child.
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);

    let rich_view = requests[0].build_view();
    let mut rich_element = rich_view.build_any(&mut build_ctx);
    let rich_size = rich_element.layout(
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    assert_eq!(rich_size, Size::new(96.0, 32.0));
}

#[test]
fn popup_rebuild_updates_visibility_and_dismiss_options() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Popup::new(Empty, false, || Empty);
    let mut element = view.build(&mut ctx);
    assert!(!element.is_shown());

    let view2 = Popup::new(Empty, true, || Empty)
        .placement(Placement::TopStart)
        .dismiss_on_outside_click(false)
        .dismiss_on_escape(false);
    let changed = view2.rebuild(&mut element, &mut ctx);

    assert!(changed);
    assert!(element.is_shown());
    assert_eq!(element.placement(), Placement::TopStart);
    assert!(!element.dismisses_on_outside_click());
    assert!(!element.dismisses_on_escape());
}

#[test]
fn test_modal_collects_request_when_shown() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Modal::new(Empty, true, || Empty);
    let element = view.build(&mut ctx);

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);
    assert!(matches!(
        requests[0].kind,
        crate::overlay::OverlayKind::Modal
    ));
    assert!(matches!(
        requests[0].barrier,
        BarrierBehavior::Modal { backdrop: Some(_) }
    ));
    assert!(requests[0].dismiss_on_outside_press);
}

#[test]
fn test_modal_collects_no_request_when_hidden() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Modal::new(Empty, false, || Empty);
    let element = view.build(&mut ctx);

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert!(requests.is_empty());
}

#[test]
fn test_modal_rebuild_updates_visibility() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    let view = Modal::new(Empty, false, || Empty);
    let mut element = view.build(&mut ctx);
    assert!(!element.is_shown());

    let view2 = Modal::new(Empty, true, || Empty).dismiss_on_backdrop(false);
    let changed = view2.rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert!(element.is_shown());

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].dismiss_on_outside_press);
}

impl Lifecycle for TrackedElement {
    fn on_mount(&mut self, _ctx: &mut MountContext) {
        self.mount_count.fetch_add(1, Ordering::SeqCst);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.unmount_count.fetch_add(1, Ordering::SeqCst);
    }
}

fn test_callout_style() -> crate::overlay::callout::CalloutStyle {
    use crate::overlay::callout::{ArrowSpec, CalloutStyle};
    use crate::style::{Color, Shadow, Stroke};
    CalloutStyle {
        fill: Color::rgba(0x11, 0x11, 0x1b, 0xff),
        border: Stroke::new(Color::WHITE, 1.0),
        corner_radius: 10.0,
        shadow: Shadow::drop(0.0, 6.0, 18.0, Color::rgba(0, 0, 0, 0x73)),
        arrow: ArrowSpec {
            base_width: 16.0,
            height: 8.0,
            edge_inset: 10.0,
        },
    }
}

#[test]
fn popup_collect_carries_callout() {
    let style = test_callout_style();
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let view = Popup::new(Empty, true, || Empty)
        .placement(Placement::Top)
        .callout(style);
    let mut element = view.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut layout_ctx,
    );

    let mut requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut requests);
    assert_eq!(requests.len(), 1);
    match requests[0].kind {
        crate::overlay::OverlayKind::Popup { callout, .. } => {
            assert_eq!(callout, Some(style))
        }
        _ => panic!("expected Popup kind"),
    }
}

#[test]
fn popup_rebuild_dirty_on_callout_change() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);

    // Build with no callout.
    let view1 = Popup::new(Empty, true, || Empty).placement(Placement::Top);
    let mut element = view1.build(&mut ctx);

    // Rebuild with a callout — must report dirty.
    let style = test_callout_style();
    let view2 = Popup::new(Empty, true, || Empty)
        .placement(Placement::Top)
        .callout(style);
    let changed = view2.rebuild(&mut element, &mut ctx);
    assert!(
        changed,
        "rebuild must report dirty when callout changes (None → Some)"
    );

    // Rebuild again with the same callout — must NOT report dirty.
    let view3 = Popup::new(Empty, true, || Empty)
        .placement(Placement::Top)
        .callout(style);
    let changed = view3.rebuild(&mut element, &mut ctx);
    assert!(
        !changed,
        "rebuild must not report dirty when callout is unchanged"
    );
}

#[test]
fn with_popup_and_popover_expose_callout() {
    use crate::VisualModifiers;
    let style = test_callout_style();
    // with_popup returns Popup<_>; .callout() must compile.
    let _p = Empty
        .with_popup(true, || Empty)
        .placement(Placement::Top)
        .callout(style);
    // popover returns Popup<_>; .callout() must compile.
    let h = crate::test_redraw::test_redraw_harness();
    let owner = crate::interaction::ElementId::new();
    let (signal, _) = crate::state::get_or_init_state(
        &h.storage,
        owner,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || false,
    );
    let binding = crate::state::Binding::new(signal, h.state_ref);
    let _q = crate::composites::popover(Empty, binding, Placement::Top, || Empty).callout(style);
}
