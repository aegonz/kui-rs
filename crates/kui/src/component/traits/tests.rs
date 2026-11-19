use super::*;

use crate::component::primitives::Empty;
use crate::environment::Environment;
use crate::input::{Command, CommandScope};
use crate::layout::Point;

/// Construct a target-phase [`EventContext`] for outcome-shape tests.
///
/// Uses freshly-minted ids so tests that compare capture targets stay
/// independent of one another.
fn test_ctx_with(id: ElementId) -> EventContext {
    EventContext::new(EventPhase::Target, id).with_current(id)
}

#[test]
fn test_event_result_default() {
    assert_eq!(EventOutcome::default(), EventOutcome::ignored());
}

#[test]
fn test_event_result_is_handled() {
    let ctx = test_ctx_with(ElementId::new());
    assert!(EventOutcome::handled().is_handled());
    assert!(EventOutcome::capture_current(&ctx).is_handled());
    assert!(EventOutcome::release().is_handled());
    assert!(EventOutcome::layout().is_handled());
    assert!(EventOutcome::release_target(ElementId::new()).is_handled());
    assert!(EventOutcome::focus(ElementId::new()).is_handled());
    assert!(EventOutcome::clear_focus().is_handled());
    assert!(!EventOutcome::ignored().is_handled());
}

#[test]
fn test_event_result_layout_and_redraw_flags() {
    assert!(EventOutcome::redraw().needs_redraw());
    assert!(!EventOutcome::redraw().needs_layout());
    assert!(!EventOutcome::redraw().needs_hit_test());
    assert!(EventOutcome::layout().needs_redraw());
    assert!(EventOutcome::layout().needs_layout());
    assert!(EventOutcome::layout().needs_hit_test());
    assert!(EventOutcome::layout().needs_accessibility());
    assert!(EventOutcome::rebuild().needs_rebuild());
    assert!(EventOutcome::rebuild().needs_layout());
    assert!(EventOutcome::rebuild().needs_redraw());
    assert!(EventOutcome::hit_test().needs_hit_test());
    assert!(!EventOutcome::hit_test().needs_redraw());
    assert!(EventOutcome::accessibility().needs_accessibility());
    assert!(!EventOutcome::accessibility().needs_redraw());
    assert!(!EventOutcome::handled().needs_redraw());
    assert!(!EventOutcome::handled().needs_layout());
}

#[test]
fn test_event_invalidation_tracks_independent_work_axes() {
    let invalidation = EventInvalidation::PAINT
        .union(EventInvalidation::HIT_TEST)
        .union(EventInvalidation::ACCESSIBILITY);

    assert!(invalidation.needs_paint());
    assert!(invalidation.needs_hit_test());
    assert!(invalidation.needs_accessibility());
    assert!(!invalidation.needs_layout());
    assert!(!invalidation.needs_rebuild());
}

#[test]
fn test_event_outcome_with_invalidation_unions_requests() {
    let outcome = EventOutcome::ignored()
        .with_invalidation(EventInvalidation::HIT_TEST)
        .with_invalidation(EventInvalidation::PAINT);

    assert!(outcome.is_handled());
    assert!(outcome.needs_hit_test());
    assert!(outcome.needs_redraw());
    assert!(!outcome.needs_layout());
}

#[test]
fn translated_subtree_outcome_carries_hit_test_attribution() {
    let root = ElementId::new();
    let delta = Point::new(3.0, -7.0);
    let outcome = EventOutcome::redraw().with_translated_subtree(root, delta);

    assert!(outcome.needs_hit_test());
    assert!(outcome.needs_redraw());
    let translated = outcome.translated_subtree.expect("translation attribution");
    assert_eq!(translated.root_id, root);
    assert_eq!(translated.delta, delta);
}

#[test]
fn test_event_result_is_ignored() {
    assert!(EventOutcome::ignored().is_ignored());
    assert!(!EventOutcome::handled().is_ignored());
    assert!(!EventOutcome::capture_current(&EventContext::test_default()).is_ignored());
    assert!(!EventOutcome::release().is_ignored());
    assert!(!EventOutcome::layout().is_ignored());
    assert!(!EventOutcome::release_target(ElementId::new()).is_ignored());
    assert!(!EventOutcome::focus(ElementId::new()).is_ignored());
    assert!(!EventOutcome::clear_focus().is_ignored());
}

#[test]
fn test_event_result_is_captured() {
    // `is_captured` matches any `Capture(_)` outcome.
    assert!(EventOutcome::capture_current(&EventContext::test_default()).is_captured());
    assert!(!EventOutcome::ignored().is_captured());
    assert!(!EventOutcome::handled().is_captured());
    assert!(!EventOutcome::release().is_captured());
}

#[test]
fn test_event_result_is_capture_request() {
    assert!(EventOutcome::capture_current(&EventContext::test_default()).is_capture_request());
    assert!(!EventOutcome::ignored().is_capture_request());
    assert!(!EventOutcome::handled().is_capture_request());
    assert!(!EventOutcome::release().is_capture_request());
}

#[test]
fn test_event_result_is_released() {
    assert!(EventOutcome::release().is_released());
    assert!(!EventOutcome::ignored().is_released());
    assert!(!EventOutcome::handled().is_released());
    assert!(!EventOutcome::capture_current(&EventContext::test_default()).is_released());
    // ReleaseTarget is NOT is_released - use is_release_request for both
    assert!(!EventOutcome::release_target(ElementId::new()).is_released());
}

#[test]
fn test_event_result_is_release_request() {
    let ctx = test_ctx_with(ElementId::new());
    assert!(EventOutcome::release().is_release_request());
    assert!(EventOutcome::release_target(ElementId::new()).is_release_request());
    assert!(!EventOutcome::ignored().is_release_request());
    assert!(!EventOutcome::handled().is_release_request());
    assert!(!EventOutcome::capture_current(&ctx).is_release_request());
}

#[test]
fn test_event_result_capture_target() {
    // capture_current resolves to the EventContext's current id.
    let current_id = ElementId::new();
    let ctx = test_ctx_with(current_id);
    assert_eq!(
        EventOutcome::capture_current(&ctx).capture_target(),
        Some(current_id)
    );
    // Other variants return None
    assert_eq!(EventOutcome::ignored().capture_target(), None);
    assert_eq!(EventOutcome::handled().capture_target(), None);
    assert_eq!(EventOutcome::release().capture_target(), None);
}

#[test]
fn test_event_result_release_target() {
    let id = ElementId::new();
    assert_eq!(
        EventOutcome::release_target(id).release_target_id(),
        Some(id)
    );
    assert_eq!(EventOutcome::release().release_target_id(), None);
    assert_eq!(EventOutcome::ignored().release_target_id(), None);
}

#[test]
fn test_event_result_focus_requests() {
    let id = ElementId::new();

    assert_eq!(EventOutcome::focus(id).focus_target(), Some(id));
    assert!(!EventOutcome::focus(id).clears_focus());
    assert_eq!(EventOutcome::clear_focus().focus_target(), None);
    assert!(EventOutcome::clear_focus().clears_focus());
    assert_eq!(EventOutcome::ignored().focus_target(), None);
    assert!(!EventOutcome::ignored().clears_focus());
}

#[test]
fn test_event_result_or() {
    // Ignored + Ignored = Ignored
    assert_eq!(
        EventOutcome::ignored().or(EventOutcome::ignored()),
        EventOutcome::ignored()
    );
    // Ignored + Handled = Handled
    assert_eq!(
        EventOutcome::ignored().or(EventOutcome::handled()),
        EventOutcome::handled()
    );
    // Handled + Ignored = Handled
    assert_eq!(
        EventOutcome::handled().or(EventOutcome::ignored()),
        EventOutcome::handled()
    );
    // NeedsLayout takes precedence over simple redraw/handled
    let paint_and_layout = EventOutcome::redraw().or(EventOutcome::layout());
    assert!(paint_and_layout.needs_redraw());
    assert!(paint_and_layout.needs_layout());
    assert_eq!(
        EventOutcome::layout().or(EventOutcome::handled()),
        EventOutcome::layout()
    );
    // Captured takes precedence
    let ctx = test_ctx_with(ElementId::new());
    assert_eq!(
        EventOutcome::handled().or(EventOutcome::capture_current(&ctx)),
        EventOutcome::capture_current(&ctx)
    );
    assert_eq!(
        EventOutcome::capture_current(&ctx).or(EventOutcome::handled()),
        EventOutcome::capture_current(&ctx)
    );
    // Released takes precedence over Handled
    assert_eq!(
        EventOutcome::handled().or(EventOutcome::release()),
        EventOutcome::release()
    );
}

#[test]
fn test_event_result_or_focus_last_wins() {
    let id1 = ElementId::new();
    let id2 = ElementId::new();

    assert_eq!(
        EventOutcome::focus(id1).or(EventOutcome::focus(id2)),
        EventOutcome::focus(id2)
    );
    assert_eq!(
        EventOutcome::focus(id1).or(EventOutcome::clear_focus()),
        EventOutcome::clear_focus()
    );
    assert_eq!(
        EventOutcome::clear_focus().or(EventOutcome::focus(id1)),
        EventOutcome::focus(id1)
    );
    assert_eq!(
        EventOutcome::clear_focus().or(EventOutcome::handled()),
        EventOutcome::clear_focus()
    );
}

#[test]
fn test_event_result_or_capture_last_wins() {
    let ctx1 = test_ctx_with(ElementId::new());
    let ctx2 = test_ctx_with(ElementId::new());

    // "Last wins" — the later phase takes precedence for capture
    // requests. This mirrors `combined = combined.or(result)` where
    // `combined` carries the capture-phase outcome and `result` is the
    // target-phase outcome.

    // Later capture overrides earlier capture even with a different id.
    assert_eq!(
        EventOutcome::capture_current(&ctx1).or(EventOutcome::capture_current(&ctx2)),
        EventOutcome::capture_current(&ctx2)
    );

    // Capture requests override non-capture results.
    assert_eq!(
        EventOutcome::handled().or(EventOutcome::capture_current(&ctx1)),
        EventOutcome::capture_current(&ctx1)
    );
    assert_eq!(
        EventOutcome::capture_current(&ctx1).or(EventOutcome::handled()),
        EventOutcome::capture_current(&ctx1)
    );
}

#[test]
fn test_event_result_or_release_last_wins() {
    let id1 = ElementId::new();
    let id2 = ElementId::new();

    // "Last wins" for release requests too
    assert_eq!(
        EventOutcome::release().or(EventOutcome::release_target(id1)),
        EventOutcome::release_target(id1)
    );
    assert_eq!(
        EventOutcome::release_target(id1).or(EventOutcome::release()),
        EventOutcome::release()
    );
    assert_eq!(
        EventOutcome::release_target(id1).or(EventOutcome::release_target(id2)),
        EventOutcome::release_target(id2)
    );

    // Capture requests (later) override release requests (earlier)
    let ctx = test_ctx_with(ElementId::new());
    assert_eq!(
        EventOutcome::release().or(EventOutcome::capture_current(&ctx)),
        EventOutcome::capture_current(&ctx)
    );
    let ctx2 = test_ctx_with(ElementId::new());
    assert_eq!(
        EventOutcome::release_target(id1).or(EventOutcome::capture_current(&ctx2)),
        EventOutcome::capture_current(&ctx2)
    );
}

#[test]
fn test_event_outcome_merges_independent_axes() {
    let id = ElementId::new();
    let ctx = test_ctx_with(id);
    let outcome = EventOutcome::redraw().or(EventOutcome::capture_current(&ctx));

    assert!(outcome.is_handled());
    assert!(outcome.needs_redraw());
    assert!(!outcome.needs_layout());
    assert_eq!(outcome.capture_target(), Some(id));
}

#[test]
fn test_event_outcome_stop_and_layout_survive_capture_merge() {
    let id = ElementId::new();
    let ctx = test_ctx_with(id);
    let outcome = EventOutcome::stop()
        .or(EventOutcome::layout())
        .or(EventOutcome::capture_current(&ctx));

    assert!(outcome.stops_propagation());
    assert!(outcome.needs_layout());
    assert_eq!(outcome.capture_target(), Some(id));
}

#[test]
fn test_event_result_from_bool() {
    assert_eq!(EventOutcome::from(true), EventOutcome::handled());
    assert_eq!(EventOutcome::from(false), EventOutcome::ignored());
}

#[test]
fn command_context_sets_current_element_id() {
    let focused_id = ElementId::new();
    let current_id = ElementId::new();
    let context =
        CommandContext::new(CommandScope::Window, Some(focused_id)).with_current(current_id);

    assert_eq!(context.scope, CommandScope::Window);
    assert_eq!(context.focused_id, Some(focused_id));
    assert_eq!(context.current_id, Some(current_id));
}

#[test]
fn default_command_hooks_ignore_and_forward_through_any_element() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut element = Empty.build(&mut build_ctx);
    let command = Command::new("app.noop");
    let command_ctx = CommandContext::new(CommandScope::Focused, None);
    let mut commands = Vec::new();

    AnyElement::collect_keyboard_commands(&element, &mut commands);
    assert!(commands.is_empty());
    assert_eq!(
        AnyElement::on_command(&mut element, &command, &command_ctx, Rect::ZERO),
        EventOutcome::ignored()
    );

    let any: &mut dyn AnyElement = &mut element;
    any.collect_keyboard_commands(&mut commands);
    assert!(commands.is_empty());
    assert_eq!(
        any.on_command(&command, &command_ctx, Rect::ZERO),
        EventOutcome::ignored()
    );
}
