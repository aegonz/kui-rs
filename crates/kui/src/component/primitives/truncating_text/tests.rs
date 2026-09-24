//! Unit coverage for the truncation gate.
//!
//! Two layers:
//! 1. The gate primitive on `TooltipElement` (`set_armed`): font-independent
//!    proof that a disarmed tooltip emits no overlay even while hovered.
//! 2. `TruncatingTextElement` layout: with a real measurer, a long string in a
//!    narrow box arms the child tooltip; the same string in a wide box does not.

use super::*;
use crate::animation::Transaction;
use crate::component::traits::{Element, View};
use crate::component::{
    AnyElement, EventContext, EventOutcome, EventPhase, EventTimestamp, InputEvent, OverlayProvider,
};
use crate::environment::Environment;
use crate::layout::LayoutOwner;
use crate::overlay::Tooltip;
use crate::text::TextMeasurer;

/// A target-phase event context aimed genuinely at `id`.
fn target_ctx(id: ElementId) -> EventContext {
    EventContext::new(EventPhase::Target, id).with_current(id)
}

/// Hover a `TooltipElement` at `(x, y)` over `bounds` so `should_show()` can flip.
fn hover(element: &mut TooltipElement, x: f32, y: f32, bounds: Rect) -> EventOutcome {
    let eid = Element::element_id(element);
    AnyElement::on_event(
        element,
        &InputEvent::PointerEntered {
            x,
            y,
            timestamp: EventTimestamp::now(),
        },
        &target_ctx(eid),
        bounds,
    )
}

#[test]
fn disarmed_tooltip_emits_no_overlay_even_when_hovered() {
    // The gate primitive: a disarmed follow-cursor tooltip, hovered with a
    // zero delay, must emit NO overlay request. This is what makes a
    // non-truncated label do zero tooltip work.
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(crate::component::Empty, "FULL TEXT")
        .follow_cursor()
        .delay(std::time::Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 20.0);

    // Armed by default: hovering shows the overlay.
    assert!(element.is_armed());
    hover(&mut element, 10.0, 10.0, bounds);
    let mut armed_requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut armed_requests);
    assert_eq!(
        armed_requests.len(),
        1,
        "precondition: an armed, hovered, zero-delay tooltip emits its overlay"
    );

    // Disarm: the in-flight hover is dropped and no overlay is emitted.
    let changed = element.set_armed(false);
    assert!(changed, "set_armed must report the arm->disarm transition");
    let mut disarmed_requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut disarmed_requests);
    assert!(
        disarmed_requests.is_empty(),
        "a disarmed tooltip must emit no overlay request"
    );

    // Hovering again while disarmed still emits nothing — the gate also blocks
    // arming the hover-delay timer.
    hover(&mut element, 10.0, 10.0, bounds);
    let mut rehover_requests = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut rehover_requests);
    assert!(
        rehover_requests.is_empty(),
        "hovering a disarmed tooltip must not arm it"
    );
}

#[test]
fn rearm_mid_hover_preserves_inflight_hover_state() {
    // Regression (client-app symbol-coverage subtitle: tooltip showed for one
    // frame, then never again). Nested fill-width stacks re-lay a
    // `TruncatingText` at a BOUNDED probe width equal to its own intrinsic
    // width on every full relayout — the gate flips disarmed->armed within a
    // single layout pass. Hover state is owned by the hover trackers, which
    // are edge-triggered on element id and never re-deliver `PointerEntered`
    // while the pointer stays inside the same element — so the disarm must be
    // non-destructive: after a disarm->rearm round trip an in-flight hover
    // must still be showable.
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(crate::component::Empty, "FULL TEXT")
        .follow_cursor()
        .delay(std::time::Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 20.0);

    hover(&mut element, 10.0, 10.0, bounds);
    let mut shown = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut shown);
    assert_eq!(
        shown.len(),
        1,
        "precondition: an armed, hovered, zero-delay tooltip emits its overlay"
    );

    // The layout-probe round trip: fits at the probe width, truncated at the
    // real width.
    assert!(element.set_armed(false));
    assert!(element.set_armed(true));

    let mut after = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut after);
    assert_eq!(
        after.len(),
        1,
        "a disarm->rearm round trip (transient layout probe) must not destroy \
         the in-flight hover — the tooltip must still be showable"
    );
}

#[test]
fn gate_flips_on_unhovered_tooltip_request_no_frame() {
    // Performance contract: the disarm->rearm round trip runs on EVERY full
    // relayout for EVERY truncated cell (the nested-flex bounded-at-intrinsic
    // probe), but on a cell nobody is hovering it changes nothing observable
    // — `should_show()` is false throughout. `set_armed` must report `false`
    // (no host frame needed) for such flips, so a table of N truncated
    // subtitles schedules ZERO extra wake-ups per relayout instead of 2N.
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(crate::component::Empty, "FULL TEXT")
        .follow_cursor()
        .delay(std::time::Duration::ZERO);
    let mut element = view.build(&mut ctx);

    assert!(
        !element.set_armed(false),
        "disarming an unhovered tooltip is unobservable — no frame request"
    );
    assert!(
        !element.set_armed(true),
        "re-arming an unhovered tooltip is unobservable — no frame request"
    );
}

#[test]
fn arming_while_already_hovered_starts_the_dwell() {
    // The pointer sits inside a label that FITS (gate disarmed); the label
    // then becomes truncated (e.g. a resize) and the gate arms at layout
    // time. The hover trackers will not re-deliver `PointerEntered` — the
    // topmost id is unchanged — so arming itself must begin the dwell for
    // the already-hovering pointer.
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Tooltip::new(crate::component::Empty, "FULL TEXT")
        .follow_cursor()
        .delay(std::time::Duration::ZERO);
    let mut element = view.build(&mut ctx);
    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 20.0);

    element.set_armed(false);
    hover(&mut element, 10.0, 10.0, bounds);
    let mut while_disarmed = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut while_disarmed);
    assert!(
        while_disarmed.is_empty(),
        "a disarmed tooltip emits nothing while hovered"
    );

    element.set_armed(true);
    let mut after_arm = Vec::new();
    OverlayProvider::collect_overlay_requests(&element, &mut after_arm);
    assert_eq!(
        after_arm.len(),
        1,
        "arming under an already-hovering pointer must begin the dwell \
         (zero delay: showable immediately)"
    );
}

#[test]
fn observable_gate_flip_requests_a_rebuild_frame() {
    // A gate flip that changes `should_show()` must wake the host for a
    // Rebuild frame, whose rebuild reconciles the overlay layer. A flip
    // nobody can see requests nothing.
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let mut element = truncating_text_with_tooltip("FULL TEXT")
        .tooltip_delay(std::time::Duration::ZERO)
        .build(&mut ctx);
    element.scheduler = Some(Arc::clone(&harness.scheduler));
    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 20.0);
    hover(element.child_tooltip_expect(), 10.0, 10.0, bounds);
    let mut shown = Vec::new();
    OverlayProvider::collect_overlay_requests(element.child_tooltip_expect(), &mut shown);
    assert_eq!(
        shown.len(),
        1,
        "precondition: an armed, hovered, zero-delay tooltip shows"
    );
    let now = std::time::Instant::now();
    let quiet = harness.scheduler.fire_at(now);
    assert!(
        quiet.lanes.is_empty(),
        "precondition: no demand before the flip"
    );
    harness.scheduler.recycle(quiet);

    element.apply_gate(false);
    let flipped = harness.scheduler.fire_at(now);
    assert!(
        flipped.lanes.contains(crate::frame::Lane::Rebuild),
        "hiding a visible tooltip must request a Rebuild frame"
    );
    harness.scheduler.recycle(flipped);

    element.apply_gate(false);
    let unchanged = harness.scheduler.fire_at(now);
    assert!(
        unchanged.lanes.is_empty(),
        "an unobservable gate write must request no frame"
    );
}

/// Lay out a `TruncatingTextElement` for `full` in a box of `available_width`
/// with a real measurer present, and report whether its child tooltip ended up
/// armed.
fn armed_after_layout(full: &str, available_width: f32) -> (bool, f32) {
    let mut env = Environment::new();
    let measurer = TextMeasurer::new();
    env.insert(measurer.clone());

    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element = truncating_text_with_tooltip(full)
        .tooltip_delay(std::time::Duration::ZERO)
        .build(&mut build_ctx);

    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(available_width, 40.0)),
        &mut layout_ctx,
    );

    let intrinsic = measurer
        .measure(
            full,
            &crate::style::TextStyle::default().single_line(),
            None,
        )
        .width;
    (element.truncated, intrinsic)
}

#[test]
fn truncating_text_arms_only_when_clipped() {
    let full = "A very long company name that will not fit in a tiny box";

    // Narrow box: the name overflows -> the gate arms.
    let (narrow_armed, intrinsic) = armed_after_layout(full, 60.0);
    // Skip the assertion vacuously only if the host has no usable font
    // (intrinsic measures ~0): the deterministic integration tests in
    // kui-test cover the measured path on every host.
    if intrinsic > 60.0 {
        assert!(
            narrow_armed,
            "a name whose intrinsic width ({intrinsic}) exceeds the 60px box \
             must arm the tooltip"
        );

        // Wide box: the same name fits -> the gate disarms.
        let (wide_armed, _) = armed_after_layout(full, intrinsic + 50.0);
        assert!(
            !wide_armed,
            "a name that fits its box must NOT arm the tooltip"
        );
    }
}

#[test]
fn relayout_to_fit_disarms_the_child_tooltip() {
    // The same element laid out narrow (clipped) then wide (fits) must end
    // disarmed — the gate is recomputed each layout, not latched.
    let full = "Determinism across CI hosts and developer machines indeed";
    let mut env = Environment::new();
    let measurer = TextMeasurer::new();
    env.insert(measurer.clone());
    let intrinsic = measurer
        .measure(
            full,
            &crate::style::TextStyle::default().single_line(),
            None,
        )
        .width;
    if intrinsic <= 60.0 {
        return; // no usable font on this host; covered by kui-test integration.
    }

    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut element = truncating_text_with_tooltip(full)
        .tooltip_delay(std::time::Duration::ZERO)
        .build(&mut build_ctx);

    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(60.0, 40.0)),
        &mut layout_ctx,
    );
    assert!(element.truncated, "narrow layout must arm");

    Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(intrinsic + 50.0, 40.0)),
        &mut layout_ctx,
    );
    assert!(
        !element.truncated,
        "re-layout to a fitting width must disarm the gate"
    );
    let armed = element
        .child_tooltip_mut()
        .map(|t| t.is_armed())
        .unwrap_or(true);
    assert!(!armed, "the child tooltip must be disarmed after it fits");
}

#[test]
#[allow(clippy::redundant_clone)]
fn helper_constructs_with_builder_setters() {
    // The builder surface compiles and threads through.
    let _ = truncating_text_with_tooltip("x")
        .font_size(13.0)
        .color(Color::WHITE)
        .font_family("Inter")
        .tooltip_delay(std::time::Duration::from_millis(250));
}

#[test]
fn child_tooltip_carries_full_text_not_truncated_display() {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let full = "A very long company name that will not fit";
    let mut element = truncating_text_with_tooltip(full).build(&mut ctx);
    let tooltip = element.child_tooltip_expect();
    assert_eq!(
        tooltip.text(),
        Some(full),
        "the tooltip content must be the full, untruncated string"
    );
}
