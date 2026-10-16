use super::*;
use crate::accessibility::AccessibilityAction;
use crate::component::primitives::{Empty, TextView};
use crate::component::{AnyElement, EventTimestamp, FocusReason, LayoutModifiers, RebuildOutcome};
use crate::gesture::Gesture;
use crate::input::{
    CursorStyle, Key, KeyboardEvent, Modifiers, MouseButton, NamedKey, PhysicalKey,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutOwner, Point as LayoutPoint, Size};
use crate::reconciler::Reconciler;
use crate::state::Binding;

fn test_binding(initial: bool) -> Binding<bool> {
    let h = crate::test_redraw::test_redraw_harness();
    let id = ElementId::new();
    let (signal, _) = crate::state::get_or_init_state(
        &h.storage,
        id,
        crate::state::StateSlot::Positional(0),
        crate::state::OwnerInvalidation::Never,
        || initial,
    );
    Binding::new(signal, h.state_ref)
}

fn build_element<H: View, B: View>(view: Disclosure<H, B>) -> DisclosureElement {
    let env = crate::environment::Environment::new();
    let h = crate::test_redraw::test_redraw_harness();
    let mut ctx = h.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn external_expansion_write_uses_exact_rebuild_edge() {
    let expanded = test_binding(false);
    let env = crate::environment::Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let element = Disclosure::new(expanded.clone(), Empty, Empty).build(&mut ctx);
    assert_eq!(expanded.dependency_edge_count(), 1);
    harness.registry.clear();

    expanded.set(true);

    assert!(harness.registry.is_dirty(element.id));
    assert!(harness.registry.is_accessibility_changed(element.id));
}

struct PanicOnRebuild;

struct PanicOnRebuildElement {
    id: ElementId,
}

impl View for PanicOnRebuild {
    type Element = PanicOnRebuildElement;

    fn build(&self, _ctx: &mut BuildContext<'_>) -> Self::Element {
        PanicOnRebuildElement {
            id: ElementId::new(),
        }
    }

    fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext<'_>) -> bool {
        panic!("intentional disclosure child rebuild panic")
    }
}

impl Element for PanicOnRebuildElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx<'_>) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn binding_replacement_rolls_back_when_child_rebuild_panics() {
    let old = test_binding(true);
    let replacement = test_binding(true);
    let env = crate::environment::Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let initial = Disclosure::new(old.clone(), Empty, PanicOnRebuild);
    let mut element = initial.build(&mut ctx);
    assert_eq!(old.dependency_edge_count(), 1);

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        Disclosure::new(replacement.clone(), Empty, PanicOnRebuild).rebuild(&mut element, &mut ctx)
    }));

    assert!(result.is_err());
    assert_eq!(old.dependency_edge_count(), 1);
    assert_eq!(replacement.dependency_edge_count(), 0);
    harness.registry.clear();
    old.set(false);
    assert!(harness.registry.is_dirty(element.id));
}

fn layout_element(el: &mut DisclosureElement, max: Size) -> Size {
    let env = crate::environment::Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    Element::layout(el, BoxConstraints::loose(max), &mut ctx)
}

fn focus(el: &mut DisclosureElement, bounds: Rect) {
    AnyElement::on_event(
        el,
        &InputEvent::FocusGained {
            reason: FocusReason::Keyboard,
            visible: true,
            timestamp: EventTimestamp::now(),
        },
        &EventContext::test_default(),
        bounds,
    );
}

fn key_event(key: Key) -> InputEvent {
    InputEvent::Keyboard {
        event: KeyboardEvent::Pressed {
            key,
            physical_key: PhysicalKey::Unidentified,
            modifiers: Modifiers::empty(),
            repeat: false,
            text: None,
        },
        timestamp: EventTimestamp::now(),
    }
}

fn tap(el: &mut DisclosureElement, bounds: Rect, at: LayoutPoint) -> EventOutcome {
    AnyElement::on_gesture(
        el,
        &Gesture::Tap {
            button: MouseButton::Left,
            modifiers: Modifiers::default(),
            position: at,
            count: 1,
        },
        &EventContext::test_default(),
        bounds,
    )
}

#[test]
fn tap_on_header_toggles_expanded() {
    let expanded = test_binding(false);
    let mut el = build_element(Disclosure::new(
        expanded.clone(),
        TextView::new("Market Data"),
        TextView::new("child"),
    ));
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    let out = tap(&mut el, bounds, LayoutPoint::new(20.0, 20.0));
    assert_eq!(out, EventOutcome::handled());
    assert_eq!(expanded.try_get(), Some(true));
}

#[test]
fn tap_in_body_region_does_not_toggle() {
    // Expanded: a left tap that lands in the BODY region must NOT collapse the
    // disclosure — it must fall through (ignored) so the body child handles it.
    let expanded = test_binding(true);
    let mut el = build_element(Disclosure::new(
        expanded.clone(),
        TextView::new("Market Data"),
        TextView::new("child body content"),
    ));
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    // After layout, `child_bounds[1]` is the body rect (local space). Tap at
    // its centre; with `bounds.origin == (0,0)` local == absolute here.
    let body = el.child_bounds[1];
    let at = LayoutPoint::new(
        body.origin.x + body.size.width / 2.0,
        body.origin.y + body.size.height / 2.0,
    );
    let out = tap(&mut el, bounds, at);
    assert_eq!(
        out,
        EventOutcome::ignored(),
        "a tap in the body region must be ignored so it falls through to the body child"
    );
    assert_eq!(
        expanded.try_get(),
        Some(true),
        "a tap in the body region must not collapse the disclosure"
    );
}

#[test]
fn tap_in_header_region_toggles_when_expanded() {
    // Expanded: a left tap in the HEADER region still toggles (collapses) it.
    let expanded = test_binding(true);
    let mut el = build_element(Disclosure::new(
        expanded.clone(),
        TextView::new("Market Data"),
        TextView::new("child body content"),
    ));
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    // `child_bounds[0]` is the header rect; tap at its centre.
    let header = el.child_bounds[0];
    let at = LayoutPoint::new(
        header.origin.x + header.size.width / 2.0,
        header.origin.y + header.size.height / 2.0,
    );
    let out = tap(&mut el, bounds, at);
    assert_eq!(out, EventOutcome::handled());
    assert_eq!(
        expanded.try_get(),
        Some(false),
        "a tap in the header region must toggle the disclosure"
    );
}

#[test]
fn space_and_enter_toggle_when_focused() {
    let expanded = test_binding(false);
    let mut el = build_element(Disclosure::new(
        expanded.clone(),
        TextView::new("Market Data"),
        TextView::new("child"),
    ));
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    focus(&mut el, bounds);
    assert_eq!(
        AnyElement::on_event(
            &mut el,
            &key_event(Key::Named(NamedKey::Space)),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::handled()
    );
    assert_eq!(expanded.try_get(), Some(true));
    assert_eq!(
        AnyElement::on_event(
            &mut el,
            &key_event(Key::Named(NamedKey::Enter)),
            &EventContext::test_default(),
            bounds
        ),
        EventOutcome::handled()
    );
    assert_eq!(expanded.try_get(), Some(false));
}

#[test]
fn disabled_disclosure_does_not_toggle() {
    let expanded = test_binding(false);
    let mut el = build_element(
        Disclosure::new(
            expanded.clone(),
            TextView::new("Market Data"),
            TextView::new("child"),
        )
        .disabled(true),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    focus(&mut el, bounds);
    let _ = AnyElement::on_event(
        &mut el,
        &key_event(Key::Named(NamedKey::Space)),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(expanded.try_get(), Some(false));
}

#[test]
fn on_toggle_fires_with_new_value() {
    use std::sync::{Arc, Mutex};
    let seen: Arc<Mutex<Vec<bool>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let expanded = test_binding(false);
    let mut el = build_element(
        Disclosure::new(
            expanded.clone(),
            TextView::new("Market Data"),
            TextView::new("child"),
        )
        .on_toggle(move |v| sink.lock().unwrap().push(v)),
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    focus(&mut el, bounds);
    let _ = AnyElement::on_event(
        &mut el,
        &key_event(Key::Named(NamedKey::Space)),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(*seen.lock().unwrap(), vec![true]);
}

#[test]
fn collapsed_disclosure_builds_only_the_header() {
    let expanded = test_binding(false);
    let el = build_element(Disclosure::new(
        expanded,
        TextView::new("Market Data"),
        TextView::new("child"),
    ));
    assert_eq!(el.children.len(), 1);
    assert_eq!(el.caret_fraction, 0.0);
}

#[test]
fn expanded_disclosure_builds_header_and_body() {
    let expanded = test_binding(true);
    let el = build_element(Disclosure::new(
        expanded,
        TextView::new("Market Data"),
        TextView::new("child"),
    ));
    assert_eq!(el.children.len(), 2);
    assert_eq!(el.caret_fraction, 1.0);
}

#[test]
fn expanded_layout_stacks_body_below_header() {
    let expanded = test_binding(true);
    let mut el = build_element(Disclosure::new(
        expanded,
        TextView::new("Market Data"),
        TextView::new("child"),
    ));
    let size = layout_element(&mut el, Size::new(280.0, 600.0));
    // Body sits below the header row.
    assert!(el.child_bounds[1].origin.y >= el.child_bounds[0].size.height);
    assert!(size.height > el.child_bounds[0].size.height);
}

/// `pointer_in_header` must return false for a point in the body region even
/// when the body child is narrower than the element (content-sized width).
/// This guards against a regression where `tap_in_header` (which uses
/// `body_abs.contains`) classified positions to the right of a narrow body
/// child as "in the header".
#[test]
fn pointer_in_header_returns_false_for_body_region_position() {
    let expanded = test_binding(true);
    let mut el = build_element(Disclosure::new(
        expanded,
        TextView::new("Header"),
        // frame_height(200) → body width is content-sized (~33.6px "Body" text)
        // NOT full element width. tap_in_header would fail for x > 33.6.
        TextView::new("Body").frame_height(200.0),
    ));
    let _ = layout_element(&mut el, Size::new(320.0, 600.0));

    // After layout: body has content width (~33.6) but full height (200).
    let body = el.child_bounds[1];
    assert!(
        body.size.height > 150.0,
        "body should be ~200px tall, got {}",
        body.size.height
    );
    assert!(
        body.size.width < 100.0,
        "body content width should be narrow (content-sized), got {}",
        body.size.width
    );

    // Point at (160, 164.7): x=160 is right of the narrow body, y is in the body height range.
    // pointer_in_header must return false (y is in body row); tap_in_header would
    // incorrectly return true (x=160 > body.width=33.6).
    let header = el.child_bounds[0];
    let total = header.size.height + body.size.height;
    let pos = LayoutPoint::new(160.0, total * 0.75); // ≈ 164.7

    // Simulate the harness root_bounds (harness size, not element size)
    let bounds = Rect::from_xywh(0.0, 0.0, 320.0, 600.0);

    let in_header_via_pointer_in_header = el.pointer_in_header(pos, bounds);
    assert!(
        !in_header_via_pointer_in_header,
        "pointer_in_header must return false for a body-region Y position; \
         pos={pos:?}, bounds={bounds:?}, body={body:?}"
    );

    // Also confirm tap_in_header (used for gesture scoping) DOES return true
    // for this same position — because the body child doesn't contain (160, 164.7)
    // (body width = 33.6, x=160 is outside). This asymmetry is intentional:
    // tap_in_header is for routing clicks to interactive children (where the
    // child's bounds matter), pointer_in_header is for visual hover regions.
    let in_header_via_tap = el.tap_in_header(pos, bounds);
    assert!(
        in_header_via_tap,
        "tap_in_header returns true for body-region y but x outside narrow body child"
    );
}

use crate::animation::AnimationPolicy;

fn build_element_with_policy<H: View, B: View>(
    view: Disclosure<H, B>,
    policy: AnimationPolicy,
) -> DisclosureElement {
    let mut env = crate::environment::Environment::new();
    env.insert(policy);
    let h = crate::test_redraw::test_redraw_harness();
    let mut ctx = h.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn reduced_motion_snaps_caret_to_target() {
    let expanded = test_binding(false);
    let mut el = build_element_with_policy(
        Disclosure::new(expanded.clone(), TextView::new("MD"), TextView::new("c")),
        AnimationPolicy::ReducedMotion,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    focus(&mut el, bounds);
    let _ = AnyElement::on_event(
        &mut el,
        &key_event(Key::Named(NamedKey::Space)),
        &EventContext::test_default(),
        bounds,
    );
    assert_eq!(el.caret_fraction, 1.0);
}

#[test]
fn normal_motion_does_not_snap_caret() {
    let expanded = test_binding(false);
    let mut el = build_element_with_policy(
        Disclosure::new(expanded.clone(), TextView::new("MD"), TextView::new("c")),
        AnimationPolicy::Normal,
    );
    let bounds = Rect::from_xywh(0.0, 0.0, 280.0, 40.0);
    focus(&mut el, bounds);
    let _ = AnyElement::on_event(
        &mut el,
        &key_event(Key::Named(NamedKey::Space)),
        &EventContext::test_default(),
        bounds,
    );
    // Not mounted in this unit test (no controller) → under Normal policy the
    // fraction is NOT snapped to the target; it stays at the start value.
    assert!(el.caret_fraction < 1.0);
}

#[tokio::test]
async fn disclosure_caret_uses_resolved_motion_spec() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use crate::animation::{AnimationClock, AnimationSpec, FakeAnimationClock};
    use crate::lifecycle::MountContext;
    use crate::scheduler::SchedulerBinding;

    let expanded = test_binding(false);
    let style = DisclosureStyle {
        caret_animation: AnimationSpec::linear(Duration::from_millis(100))
            .delay(Duration::from_millis(75))
            .expect("short caret delay is valid"),
        ..DisclosureStyle::default()
    };
    let mut element = build_element_with_policy(
        Disclosure::new(
            expanded.clone(),
            TextView::new("MD"),
            TextView::new("content"),
        )
        .style(style.clone()),
        AnimationPolicy::Normal,
    );

    let t0 = Instant::now();
    let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
    let wake = crate::app::wake::WakeSlot::new();
    let scheduler = SchedulerBinding::new(clock, wake);
    let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    expanded.set(true);
    let start_environment = crate::environment::Environment::new();
    let start_harness = crate::test_redraw::test_redraw_harness();
    let mut start_ctx = start_harness.build_context(&start_environment);
    Disclosure::new(
        expanded.clone(),
        TextView::new("MD"),
        TextView::new("content"),
    )
    .style(style.clone())
    .rebuild(&mut element, &mut start_ctx);

    scheduler.fire_at(t0);
    scheduler.fire_at(t0 + Duration::from_millis(50));
    assert_eq!(
        element.caret.as_ref().expect("mounted controller").value(),
        0.0,
        "caret must remain collapsed throughout the authored delay"
    );

    scheduler.fire_at(t0 + Duration::from_millis(125));
    assert!(
        element.caret.as_ref().expect("mounted controller").value() > 0.0,
        "caret must advance once the authored delay elapses"
    );

    let sampled = element.caret.as_ref().expect("mounted controller").value();
    let mut replacement_style = style;
    replacement_style.caret_animation = AnimationSpec::linear(Duration::from_millis(100))
        .delay(Duration::from_millis(150))
        .expect("replacement caret delay is valid");
    let normal_environment = crate::environment::Environment::new();
    let normal_harness = crate::test_redraw::test_redraw_harness();
    let mut normal_ctx = normal_harness.build_context(&normal_environment);
    Disclosure::new(
        expanded.clone(),
        TextView::new("MD"),
        TextView::new("content"),
    )
    .style(replacement_style.clone())
    .rebuild(&mut element, &mut normal_ctx);
    scheduler.fire_at(t0 + Duration::from_millis(125));
    scheduler.fire_at(t0 + Duration::from_millis(175));
    assert_eq!(
        element.caret.as_ref().expect("mounted controller").value(),
        sampled,
        "active same-target caret spec change must restart from its sample"
    );

    let mut disabled_environment = crate::environment::Environment::new();
    disabled_environment.insert(AnimationPolicy::Disabled);
    let disabled_harness = crate::test_redraw::test_redraw_harness();
    let mut disabled_ctx = disabled_harness.build_context(&disabled_environment);
    Disclosure::new(expanded, TextView::new("MD"), TextView::new("content"))
        .style(replacement_style)
        .rebuild(&mut element, &mut disabled_ctx);
    assert_eq!(
        element.caret.as_ref().expect("mounted controller").value(),
        1.0,
        "disabled motion policy must snap an active caret to its target"
    );
}

#[test]
fn accessibility_node_reports_expanded_and_actions() {
    let expanded = test_binding(false);
    let el = build_element(
        Disclosure::new(expanded, TextView::new("MD"), TextView::new("c")).name("Market Data"),
    );
    let node = Accessible::accessibility(&el).expect("a11y node");
    assert_eq!(node.role, AccessibilityRole::Button);
    assert_eq!(node.name.as_deref(), Some("Market Data"));
    assert_eq!(node.state.expanded, Some(false));
    assert!(node.actions.contains(&AccessibilityAction::Press));
    assert!(node.actions.contains(&AccessibilityAction::Expand));
    assert!(!node.actions.contains(&AccessibilityAction::Collapse));
}

#[test]
fn accessibility_node_when_expanded_advertises_collapse() {
    let expanded = test_binding(true);
    let el = build_element(
        Disclosure::new(expanded, TextView::new("MD"), TextView::new("c")).name("Market Data"),
    );
    let node = Accessible::accessibility(&el).expect("a11y node");
    assert_eq!(node.state.expanded, Some(true));
    assert!(node.actions.contains(&AccessibilityAction::Collapse));
    assert!(!node.actions.contains(&AccessibilityAction::Expand));
}

#[test]
fn caret_center_x_positions_by_indicator() {
    // DisclosureStyle::default(): caret_size 4.0, caret_gap 6.0.
    let lead = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .indicator(Indicator::Leading),
    );
    assert_eq!(lead.caret_center_x(300.0), Some(4.0 + 6.0 / 2.0)); // = 7.0, centered in left slot
    let trail = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .indicator(Indicator::Trailing),
    );
    assert_eq!(trail.caret_center_x(300.0), Some(300.0 - 4.0 - 6.0)); // = 290.0, pinned right
    let none = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .indicator(Indicator::None),
    );
    assert_eq!(none.caret_center_x(300.0), None);
}

#[test]
fn leading_indicator_offsets_header_by_caret_slot() {
    let mut el = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .indicator(Indicator::Leading),
    );
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    // Header is shifted right by the reserved caret slot.
    assert!(el.child_bounds[0].origin.x > 0.0);
    // Trailing/None keep the header at x = 0.
    let mut el2 = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .indicator(Indicator::None),
    );
    let _ = layout_element(&mut el2, Size::new(280.0, 600.0));
    assert_eq!(el2.child_bounds[0].origin.x, 0.0);
}

#[test]
fn external_set_retargets_caret_on_rebuild() {
    let expanded = test_binding(false);
    let view = Disclosure::new(expanded.clone(), TextView::new("MD"), TextView::new("c"));
    let mut env = crate::environment::Environment::new();
    env.insert(AnimationPolicy::ReducedMotion);
    let h = crate::test_redraw::test_redraw_harness();
    let mut ctx = h.build_context(&env);
    let mut el = view.build(&mut ctx);
    assert_eq!(el.caret_fraction, 0.0);
    // Drive expansion from outside the widget, then rebuild (as the container
    // loop would). The caret must retarget even though `toggle()` never ran.
    expanded.set(true);
    let mut ctx2 = h.build_context(&env);
    view.rebuild(&mut el, &mut ctx2);
    assert_eq!(el.caret_fraction, 1.0); // snaps under ReducedMotion (unmounted)
}

// --- Layout width tests ---

/// Trailing (default) header must span the full layout width so a consumer's
/// row background covers the entire row — the caret is drawn on top (overlay).
/// Before the fix the header width was `max_w - caret_slot` (= 266 at 280px).
#[test]
fn trailing_header_spans_full_width() {
    let mut el = build_element(Disclosure::new(
        test_binding(false),
        // fill_width() ensures the header child requests/fills the constraint,
        // making the allocated width visible in child_bounds[0].size.width.
        TextView::new("MD").fill_width(),
        TextView::new("c"),
    ));
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    assert_eq!(
        el.child_bounds[0].size.width, 280.0,
        "trailing header must span the full element width (not max_w - caret_slot = 266)"
    );
}

/// `Indicator::None` also has no leading gutter; the header must span full width.
#[test]
fn none_indicator_header_spans_full_width() {
    let mut el = build_element(
        Disclosure::new(
            test_binding(false),
            TextView::new("MD").fill_width(),
            TextView::new("c"),
        )
        .indicator(Indicator::None),
    );
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    assert_eq!(
        el.child_bounds[0].size.width, 280.0,
        "none-indicator header must span the full element width"
    );
}

/// `Indicator::Leading` must still reserve the left gutter: header origin.x ==
/// caret_slot and width == max_w - caret_slot.  This locks the asymmetry.
#[test]
fn leading_header_reserves_gutter_width() {
    // Default style: caret_size=4.0, caret_gap=6.0 → slot = 4*2 + 6 = 14.
    let mut el = build_element(
        Disclosure::new(
            test_binding(false),
            TextView::new("MD").fill_width(),
            TextView::new("c"),
        )
        .indicator(Indicator::Leading),
    );
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    let slot = 4.0f32 * 2.0 + 6.0; // = 14.0
    assert_eq!(
        el.child_bounds[0].origin.x, slot,
        "leading header must be offset by caret_slot"
    );
    assert_eq!(
        el.child_bounds[0].size.width,
        280.0 - slot,
        "leading header width must be max_w - caret_slot so content clears the caret"
    );
}

// --- Fix 1: cursor_style ---

/// Enabled DisclosureElement must advertise `CursorStyle::Pointer` so the OS
/// shows a hand cursor when the user hovers the header row.
#[test]
fn enabled_disclosure_cursor_style_is_pointer() {
    let el = build_element(Disclosure::new(
        test_binding(false),
        TextView::new("MD"),
        TextView::new("c"),
    ));
    assert_eq!(
        Element::cursor_style(&el),
        Some(CursorStyle::Pointer),
        "enabled disclosure must return CursorStyle::Pointer"
    );
}

/// Disabled DisclosureElement must return `Some(CursorStyle::NotAllowed)`,
/// matching Checkbox/Switch/Button disabled behavior.
#[test]
fn disabled_disclosure_cursor_style_is_not_allowed() {
    let el = build_element(
        Disclosure::new(test_binding(false), TextView::new("MD"), TextView::new("c"))
            .disabled(true),
    );
    assert_eq!(
        Element::cursor_style(&el),
        Some(CursorStyle::NotAllowed),
        "disabled disclosure must return Some(CursorStyle::NotAllowed)"
    );
}

/// `cursor_style_at` must return `Pointer` when `local_pos` is in the header
/// and `None` when it is in the body (expanded state).
#[test]
fn cursor_style_at_scopes_pointer_to_header() {
    // Build an expanded disclosure so the body is present.
    let expanded = test_binding(true);
    let mut el = build_element(Disclosure::new(
        expanded,
        TextView::new("MD"),
        TextView::new("body content"),
    ));
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    // `child_bounds[0]` = header rect (local), `child_bounds[1]` = body rect (local).
    let header = el.child_bounds[0];
    let body = el.child_bounds[1];

    // Point well inside the header (local space, no offset needed).
    let header_pos = LayoutPoint::new(
        header.origin.x + header.size.width / 2.0,
        header.origin.y + header.size.height / 2.0,
    );
    // Point well inside the body.
    let body_pos = LayoutPoint::new(
        body.origin.x + body.size.width / 2.0,
        body.origin.y + body.size.height / 2.0,
    );

    // `bounds` passed to `cursor_style_at` is the element's absolute bounds.
    // Since `cursor_style_at` ignores `bounds` entirely (local_pos is the
    // already-subtracted position), we can pass anything for `bounds` here.
    let dummy_bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);

    assert_eq!(
        Element::cursor_style_at(&el, header_pos, dummy_bounds),
        Some(CursorStyle::Pointer),
        "cursor over the header must be Pointer"
    );
    assert_eq!(
        Element::cursor_style_at(&el, body_pos, dummy_bounds),
        None,
        "cursor over the body must be None (not Pointer)"
    );
}

/// `cursor_style_at` for a disabled disclosure must return `NotAllowed`
/// regardless of position.
#[test]
fn cursor_style_at_disabled_is_not_allowed_everywhere() {
    let mut el = build_element(
        Disclosure::new(
            test_binding(true),
            TextView::new("MD"),
            TextView::new("body"),
        )
        .disabled(true),
    );
    let _ = layout_element(&mut el, Size::new(280.0, 600.0));
    let body = el.child_bounds[1];
    let body_pos = LayoutPoint::new(
        body.origin.x + body.size.width / 2.0,
        body.origin.y + body.size.height / 2.0,
    );
    let dummy_bounds = Rect::from_xywh(0.0, 0.0, 280.0, 600.0);
    assert_eq!(
        Element::cursor_style_at(&el, body_pos, dummy_bounds),
        Some(CursorStyle::NotAllowed),
        "disabled disclosure must return NotAllowed even over the body"
    );
}

// --- Fix 4: real caret geometry from render output ---

/// The COLLAPSED caret (right-pointing `>`) must have a bounding box that is
/// TALLER than wide (a flat 2:1 chevron). This exercises the actual
/// `render_caret` output via a real `RenderContext`, not a formula re-derivation.
///
/// `render_caret` emits a `Primitive::Path` with three points. The collapsed
/// position has fraction 0 (no rotation), so the path transform is identity
/// and `world_bounds()` equals the local bounds directly:
///   horizontal span = 2 * depth = 2 * (caret_size * 0.5) = caret_size
///   vertical span   = 2 * arm   = 2 * caret_size
/// → height / width ≈ 2.
#[test]
fn collapsed_caret_bounding_box_is_taller_than_wide() {
    use crate::render::{Primitive, RenderContext};

    // Build a collapsed disclosure and run a render pass so `render_caret`
    // emits primitives. caret_fraction = 0 → angle = 0 → identity rotation.
    let mut el = build_element(Disclosure::new(
        test_binding(false), // collapsed → fraction 0 → right-pointing `>`
        TextView::new("MD"),
        TextView::new("c"),
    ));
    let size = layout_element(&mut el, Size::new(280.0, 40.0));

    let mut ctx = RenderContext::new();
    Element::render(&el, &mut ctx, size);
    let primitives = ctx.into_primitives();

    // Find the stroked Path emitted by render_caret.
    let caret_path = primitives
        .iter()
        .find_map(|p| {
            if let Primitive::Path(path) = p {
                if path.stroke.is_some() {
                    Some(path)
                } else {
                    None
                }
            } else {
                None
            }
        })
        .expect("render_caret must emit at least one stroked Primitive::Path");

    // World-space bounding box (applies path.transform, which is identity at
    // fraction=0 so rotate(0) == identity).
    let bbox = caret_path
        .world_bounds()
        .expect("caret path must have a non-empty bounding box");
    let width = bbox.size.width;
    let height = bbox.size.height;

    assert!(
        height > width,
        "collapsed caret bounding box must be taller than wide \
         (height={height:.2}, width={width:.2})"
    );
    assert!(
        (height / width - 2.0).abs() < 0.05,
        "collapsed caret must be ~2:1 tall:wide \
         (height={height:.2}, width={width:.2}, ratio={:.3})",
        height / width
    );
}

/// A child that counts its rebuilds and carries a field no view sets.
struct Stateful;

struct StatefulElement {
    id: ElementId,
    state: usize,
    rebuilds: usize,
}

impl View for Stateful {
    type Element = StatefulElement;

    fn build(&self, _ctx: &mut BuildContext<'_>) -> Self::Element {
        StatefulElement {
            id: ElementId::new(),
            state: 0,
            rebuilds: 0,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext<'_>) -> bool {
        element.rebuilds += 1;
        false
    }
}

impl Element for StatefulElement {
    fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx<'_>) -> Size {
        Size::ZERO
    }

    fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn stateful(element: &mut DisclosureElement, child: usize) -> &mut StatefulElement {
    element.children[child]
        .as_any_mut()
        .downcast_mut()
        .expect("the child keeps its type")
}

#[test]
fn equal_rebuild_keeps_header_and_body_identity_and_state() {
    let expanded = test_binding(true);
    let env = crate::environment::Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = || Disclosure::new(expanded.clone(), Stateful, Stateful);
    let mut element = view().build(&mut ctx);
    let ids: Vec<ElementId> = element.children.iter().map(|c| c.element_id()).collect();
    stateful(&mut element, 0).state = 73;
    stateful(&mut element, 1).state = 91;

    assert_eq!(
        view().rebuild_outcome(&mut element, &mut ctx),
        RebuildOutcome::NoChange
    );

    assert_eq!(
        element
            .children
            .iter()
            .map(|c| c.element_id())
            .collect::<Vec<_>>(),
        ids
    );
    assert_eq!(stateful(&mut element, 0).state, 73);
    assert_eq!(stateful(&mut element, 1).state, 91);
    assert_eq!(stateful(&mut element, 0).rebuilds, 1);
    assert_eq!(stateful(&mut element, 1).rebuilds, 1);
}

#[test]
fn rebuild_outcome_separates_content_from_structure() {
    let expanded = test_binding(false);
    let env = crate::environment::Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = |header: &str, body: &str| {
        Disclosure::new(expanded.clone(), TextView::new(header), TextView::new(body))
    };
    let mut element = view("a", "x").build(&mut ctx);
    let mut outcome = |view: Disclosure<TextView, TextView>, element: &mut DisclosureElement| {
        // A fresh description reaches the disclosure with its whole subtree
        // marked.
        Reconciler::mark_tree_dirty(element);
        view.rebuild_outcome(element, &mut ctx)
    };

    assert_eq!(
        outcome(view("a", "x"), &mut element),
        RebuildOutcome::NoChange
    );
    assert_eq!(
        outcome(view("b", "x"), &mut element),
        RebuildOutcome::ContentChanged,
        "header content"
    );
    assert_eq!(
        outcome(view("b", "x").indicator(Indicator::Leading), &mut element),
        RebuildOutcome::ContentChanged,
        "indicator"
    );
    let style = DisclosureStyle {
        caret_size: 9.0,
        ..DisclosureStyle::default()
    };
    let restyled = |header: &str, body: &str| {
        view(header, body)
            .indicator(Indicator::Leading)
            .style(style.clone())
    };
    assert_eq!(
        outcome(restyled("b", "x"), &mut element),
        RebuildOutcome::ContentChanged,
        "style"
    );
    assert_eq!(
        outcome(restyled("b", "x").disabled(true), &mut element),
        RebuildOutcome::ContentChanged,
        "disabled"
    );
    assert_eq!(
        outcome(
            restyled("b", "x").disabled(true).name("Section"),
            &mut element
        ),
        RebuildOutcome::ContentChanged,
        "name"
    );
    let settled = |header: &str, body: &str| restyled(header, body).disabled(true).name("Section");
    assert_eq!(
        outcome(settled("b", "x"), &mut element),
        RebuildOutcome::NoChange
    );

    expanded.set(true);
    assert_eq!(
        outcome(settled("b", "x"), &mut element),
        RebuildOutcome::StructureChanged,
        "the body appears"
    );
    assert_eq!(element.children.len(), 2);
    assert_eq!(
        outcome(settled("b", "y"), &mut element),
        RebuildOutcome::ContentChanged,
        "body content"
    );
    expanded.set(false);
    assert_eq!(
        outcome(settled("b", "y"), &mut element),
        RebuildOutcome::StructureChanged,
        "the body disappears"
    );
    assert_eq!(element.children.len(), 1);
}

#[test]
fn a_rebuild_with_clean_children_and_equal_fields_allocates_nothing() {
    use crate::alloc_counter::AllocSnapshot;

    let env = crate::environment::Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = harness.build_context(&env);
    let view = Disclosure::new(test_binding(false), TextView::new("header"), Empty).name("Section");
    let mut element = view.build(&mut ctx);
    let _ = view.rebuild_outcome(&mut element, &mut ctx);

    let before = AllocSnapshot::current_thread();
    let outcome = view.rebuild_outcome(&mut element, &mut ctx);
    let cost = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(outcome, RebuildOutcome::NoChange);
    assert_eq!(cost.allocs, 0);
}
