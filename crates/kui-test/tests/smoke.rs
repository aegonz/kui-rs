//! End-to-end smoke test for the `kui-test` harness.
//!
//! Exercises the full build → layout → render lifecycle through `Harness`
//! against an empty view factory, then against a view that emits at least
//! one primitive. Validates that:
//!
//! - The container actually runs without a wgpu device.
//! - `pump_until_idle` converges in a bounded number of iterations.
//! - `render` produces a `Vec<Primitive>` we can inspect.
//! - `dispatch` accepts a synthetic `InputEvent`.
//! - `advance_time` moves the frame loop's clock; the next frame sets the
//!   container's time.
//! - The dirty registry is observable.

use std::time::Duration;

use kui::component::{Empty, InputEvent};
use kui::input::{Modifiers, MouseButton};
use kui::{DynView, Reactive, ReactiveContext};
use kui_test::Harness;

#[test]
fn harness_drives_empty_view_through_a_frame() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();

    // After pumping idle, neither flag should be set.
    let primitives = h.render();
    assert!(
        primitives.is_empty(),
        "Empty view should produce no primitives, got {} primitives",
        primitives.len()
    );

    assert!(h.focused().is_none(), "Empty view should have no focus");
}

#[test]
fn harness_dispatch_accepts_a_synthetic_mouse_event() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();

    // A no-op event in the void: nothing should hit-test, but dispatch
    // must not panic and pump_until_idle must converge.
    let timestamp = h.next_timestamp();
    h.dispatch(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x: 100.0,
        y: 100.0,
        modifiers: Modifiers::default(),
        timestamp,
    });
    let timestamp = h.next_timestamp();
    h.dispatch(InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x: 100.0,
        y: 100.0,
        modifiers: Modifiers::default(),
        timestamp,
    });
}

#[test]
fn harness_advance_time_pushes_animation_clock() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let before = h.now();
    // The clock moves and runs no frame; the settle after it runs at the
    // new instant.
    h.advance_time(Duration::from_millis(100));
    h.pump_until_idle();
    assert!(h.now() >= before + Duration::from_millis(100));
}

#[test]
fn harness_exposes_dirty_registry_and_environment() {
    let h = Harness::new(|| Box::new(Empty));
    let _registry = h.dirty_registry();
    let _env = h.environment();
}

#[test]
fn harness_resize_triggers_layout() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    h.resize(1024.0, 768.0);
    h.pump_until_idle();
}

#[test]
fn harness_builder_accepts_custom_size_and_clock() {
    // The frame loop's clock must not start before the FrameTimings epoch,
    // which its first read pins: pin it before taking the start instant.
    let _ = kui_frame::timings::timing_epoch();
    let start = std::time::Instant::now();
    let mut h = Harness::builder()
        .size(320.0, 240.0)
        .clock_start(start)
        .build(|| Box::new(Empty));
    assert_eq!(h.now(), start, "the loop clock starts at clock_start");
    h.pump_until_idle();
    // The settle's own slots move the clock too: measure the advance alone.
    let before = h.now();
    h.advance_time(Duration::from_millis(16));
    assert_eq!(
        h.now(),
        before + Duration::from_millis(16),
        "advance_time moves the loop clock"
    );
    h.pump_until_idle();
}

#[test]
fn bounds_of_returns_none_for_unknown_id() {
    let h = Harness::new(|| Box::new(Empty));
    // The factory id is internal and not exposed; an arbitrary fresh
    // ElementId should not map to any bounds in an empty tree.
    let nonsense = kui::interaction::ElementId::new();
    assert!(h.bounds_of(nonsense).is_none());
}

#[test]
fn input_helpers_dispatch_against_empty_view_without_panicking() {
    use kui::input::{Key, NamedKey};
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();

    h.move_mouse(50.0, 50.0);
    h.click_at(50.0, 50.0);
    h.scroll(0.0, -120.0, 50.0, 50.0);
    h.type_text("hi");
    h.press_key(Key::Named(NamedKey::Enter));
    h.tab();
    h.shift_tab();
    h.escape();
}

#[test]
fn find_by_label_locates_an_accessibility_modifier_subtree() {
    use kui::accessibility::AccessibilityRole;
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::RED)
                .size(80.0, 40.0)
                .accessibility_label("photo")
                .accessibility_role(AccessibilityRole::Image),
        )
    });
    h.pump_until_idle();
    // Re-layout after first pump so bounds populate.
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let photo = h.find_by_label("photo");
    assert_eq!(photo.label.as_deref(), Some("photo"));
    assert_eq!(photo.role, AccessibilityRole::Image);
    assert!(photo.id.is_some(), "wrapper must surface an ElementId");
}

#[test]
fn find_by_role_filters_by_semantic_role() {
    use kui::accessibility::AccessibilityRole;
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::BLUE)
                .size(40.0, 40.0)
                .accessibility_label("logo")
                .accessibility_role(AccessibilityRole::Image),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let img = h.find_by_role(AccessibilityRole::Image);
    assert_eq!(img.label.as_deref(), Some("logo"));
}

#[test]
fn query_with_label_contains_matches_substrings() {
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h = Harness::new(|| {
        Box::new(
            RectView::filled(Color::GREEN)
                .size(40.0, 40.0)
                .accessibility_label("Buy AAPL"),
        )
    });
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let hits = h.query().with_label_contains("AAPL").all();
    assert_eq!(hits.len(), 1, "exactly one match expected, got {hits:?}");
    assert_eq!(hits[0].label.as_deref(), Some("Buy AAPL"));
}

#[test]
fn query_returns_zero_matches_for_empty_view() {
    let h = Harness::new(|| Box::new(Empty));
    assert_eq!(h.query().with_label("nope").count(), 0);
}

#[test]
#[should_panic(expected = "no accessibility node matched")]
fn find_by_label_panics_with_diagnostic_when_missing() {
    let h = Harness::new(|| Box::new(Empty));
    let _ = h.find_by_label("ghost");
}

#[test]
fn click_handle_dispatches_at_handle_center() {
    use kui::composites::Button;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let clicks = Arc::new(AtomicUsize::new(0));
    let clicks_c = clicks.clone();

    // Button is a proper interactive control whose internal press/tap
    // dispatch is what real consumers exercise. Wrapping it in
    // `.accessibility_label` lets the query find it via the label, and the
    // click is delivered to Button's own gesture handler.
    let mut h = Harness::new(move || {
        let clicks = clicks_c.clone();
        Box::new(
            Button::text("Buy")
                .on_click(move || {
                    clicks.fetch_add(1, Ordering::Relaxed);
                })
                .accessibility_label("place-buy-order"),
        )
    });
    h.pump_until_idle();

    let handle = h.find_by_label("place-buy-order");
    h.click_handle(&handle);
    assert_eq!(
        clicks.load(Ordering::Relaxed),
        1,
        "click_handle must reach the Button on_click",
    );
}

#[test]
fn tap_bubbles_up_to_clickable_wrapper_around_a_leaf_primitive() {
    // Regression test for the gesture-routing fix: previously
    // `.on_tap` on a view whose leaf element participates in
    // hit-testing (RectView) would silently drop clicks because the
    // leaf is the spatial-index winner and has no `on_gesture` impl.
    // After the bubble-on-ignored fix, the click reaches the
    // `Clickable` wrapper sitting above it.
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let taps = Arc::new(AtomicUsize::new(0));
    let taps_c = taps.clone();
    let mut h = Harness::new(move || {
        let taps = taps_c.clone();
        Box::new(
            RectView::filled(Color::RED)
                .size(60.0, 40.0)
                .on_tap(move || {
                    taps.fetch_add(1, Ordering::Relaxed);
                })
                .accessibility_label("rect-tap-target"),
        )
    });
    h.pump_until_idle();

    let handle = h.find_by_label("rect-tap-target");
    h.click_handle(&handle);
    assert_eq!(
        taps.load(Ordering::Relaxed),
        1,
        "RectView + .on_tap must fire after gesture-bubble fix",
    );
}

#[test]
fn snapshot_captures_top_level_primitive_count() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let snap = h.snapshot();
    snap.assert_primitive_count(0);
    assert!(snap.texts().is_empty());
}

#[test]
fn snapshot_finds_button_label_text() {
    use kui::composites::Button;

    let mut h = Harness::new(|| Box::new(Button::text("Buy")));
    h.pump_until_idle();

    let snap = h.snapshot();
    snap.assert_contains_text("Buy");
}

#[test]
fn snapshot_finds_solid_fill_color() {
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h = Harness::new(|| Box::new(RectView::filled(Color::RED).size(40.0, 40.0)));
    h.pump_until_idle();

    let snap = h.snapshot();
    snap.assert_fill_color_present(Color::RED);
    assert!(!snap.contains_fill_color(Color::BLUE));
}

#[test]
fn dirty_observer_starts_clean_on_idle_harness() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let obs = h.observe_dirty();
    obs.assert_clean();
}

#[test]
fn scheduler_binding_is_idle_when_no_ticker_active() {
    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    let scheduler = h.scheduler();
    assert!(
        scheduler.next_wake().is_none(),
        "scheduler must be idle on an empty view"
    );
    assert_eq!(scheduler.registration_stats().firing(), 0);
}

#[test]
fn scheduler_binding_tracks_frame_registrations_through_harness() {
    use kui::frame::{Activity, ControlFlow, FrameInfo, Lane};

    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();
    assert_eq!(h.registration_stats().firing(), 0);
    let registration =
        h.scheduler()
            .on_frame(Lane::Layout, Activity::Essential, None, |_: &FrameInfo| {
                ControlFlow::Continue
            });
    let stats = h.registration_stats();
    assert_eq!(stats.finite, 1, "{stats:?}");
    assert_eq!(stats.layout, 1, "{stats:?}");
    drop(registration);
    assert_eq!(h.registration_stats().firing(), 0);
}

#[test]
fn dirty_observer_captures_marks_from_a_state_write() {
    use kui::state::Observable;
    use std::sync::Arc;

    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);

    let mut h = Harness::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(counter_view.as_ref());
            DynView::new(Box::new(Empty))
        }))
    });
    h.pump_until_idle();

    let obs = h.observe_dirty();
    obs.assert_clean();

    counter.set(1);
    h.pump_until_idle();

    // The reactive scope read the source — the set() must have marked its
    // retained owner dirty, and our observer must have caught it
    // before pump_until_idle's rebuild drained the registry.
    assert!(
        !obs.is_clean(),
        "DirtyObserver should have recorded at least one dirty id, got {:?}",
        obs.newly_dirty(),
    );

    obs.reset();
    obs.assert_clean();
}

#[test]
fn dirty_observer_reset_clears_accumulated_state() {
    use kui::state::Observable;
    use std::sync::Arc;

    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);
    let mut h = Harness::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(counter_view.as_ref());
            DynView::new(Box::new(Empty))
        }))
    });
    h.pump_until_idle();

    let obs = h.observe_dirty();
    counter.set(42);
    h.pump_until_idle();
    assert!(!obs.is_clean(), "set should have marked something dirty");

    obs.reset();
    obs.assert_clean();
}

#[test]
#[should_panic(expected = "DirtyObserver expected no dirty ids")]
fn dirty_observer_assert_clean_panics_when_dirty() {
    use kui::state::Observable;
    use std::sync::Arc;

    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);
    let mut h = Harness::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(counter_view.as_ref());
            DynView::new(Box::new(Empty))
        }))
    });
    h.pump_until_idle();

    let obs = h.observe_dirty();
    counter.set(7);
    h.pump_until_idle();
    obs.assert_clean();
}

#[test]
fn find_by_key_locates_a_keyed_view() {
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h =
        Harness::new(|| Box::new(RectView::filled(Color::RED).size(40.0, 40.0).key("row-42")));
    h.pump_until_idle();
    h.resize(800.0, 600.0);
    h.pump_until_idle();

    let row = h.find_by_key("row-42");
    assert!(row.id.is_some(), "matched element must report an id");
    let bounds = row.bounds.expect("layout should have populated bounds");
    assert!(
        bounds.size.width > 0.0 && bounds.size.height > 0.0,
        "matched element should have non-zero bounds, got {bounds:?}",
    );
}

#[test]
fn find_by_key_matches_integer_keys() {
    use kui::component::InteractionModifiers;
    use kui::component::primitives::RectView;
    use kui::style::Color;

    let mut h =
        Harness::new(|| Box::new(RectView::filled(Color::BLUE).size(20.0, 20.0).key(7_i32)));
    h.pump_until_idle();

    let row = h.find_by_key(7_i32);
    assert!(row.id.is_some());
}

#[test]
fn try_find_by_key_returns_none_when_absent() {
    let h = Harness::new(|| Box::new(Empty));
    assert!(h.try_find_by_key("nope").is_none());
}

#[test]
#[should_panic(expected = "no element matched key")]
fn find_by_key_panics_when_missing() {
    let h = Harness::new(|| Box::new(Empty));
    let _ = h.find_by_key("ghost");
}

#[test]
fn dropping_observer_unregisters_at_next_pump() {
    use kui::state::Observable;
    use std::sync::Arc;

    let counter = Arc::new(Observable::new(0_i32));
    let counter_view = Arc::clone(&counter);
    let mut h = Harness::new(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let _ = ctx.read(counter_view.as_ref());
            DynView::new(Box::new(Empty))
        }))
    });
    h.pump_until_idle();

    {
        let _obs = h.observe_dirty();
    }
    counter.set(7);
    h.pump_until_idle();

    // Fresh observer attached after the prior one dropped should start
    // clean (the prior observer's buffer was never carried forward).
    let obs = h.observe_dirty();
    obs.assert_clean();
}

#[test]
fn pump_until_idle_settles_animated_modal_dismiss_without_explicit_advance_time() {
    // Regression for the overlay-layer / animation-clock plumbing fix.
    //
    // Before the fix, `OverlayLayerElement::dismiss_with_transaction`
    // captured `Instant::now()` for the exit-transition start, while
    // `prune_completed_removals` checked completion against the container's
    // fake `animation_time`. With the harness clock parked at `start`, the
    // exit transition was never observable as complete from inside the test
    // — even after pumping. Now the dismiss path threads the container's
    // animation time end-to-end, and `pump_until_idle` pumps native slots
    // while a bounded animation is active, and each slot moves the loop
    // clock, so a simple open → escape → assert sequence works without
    // manual `advance_time`.
    use kui::animation::{AnimationSpec, Curve};
    use kui::component::layout::VStack;
    use kui::component::primitives::TextView;
    use kui::component::{AnimationModifiers, InteractionModifiers, VisualModifiers};
    use kui::state::Binding;
    let mut h = Harness::builder().build(move || {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let is_shown: Binding<bool> = ctx.state(0, || true);
            let shown = ctx.read(&is_shown).unwrap_or(false);
            let dismiss = is_shown.clone();
            DynView::new(Box::new(
                TextView::new("under modal")
                    .with_modal(shown, || {
                        VStack::new((TextView::new("Modal Content")
                            .accessibility_label("animated-modal-content"),))
                        .animated_opacity(
                            1.0,
                            AnimationSpec::tween(Duration::from_millis(140), Curve::EaseOut),
                        )
                        .initial_opacity(0.0)
                    })
                    .on_dismiss(move || dismiss.set(false)),
            ))
        }))
    });
    h.pump_until_idle();
    assert!(
        h.query()
            .with_label("animated-modal-content")
            .first()
            .is_some(),
        "expected animated modal to mount after seeding",
    );

    h.escape();
    h.pump_until_idle();

    assert!(
        h.query()
            .with_label("animated-modal-content")
            .first()
            .is_none(),
        "Escape should dismiss the animated modal — pump_until_idle must \
         pump native slots past the exit transition",
    );
}

#[test]
fn pump_until_idle_terminates_when_only_continuous_registrations_are_active() {
    // Regression for Step 8 of the scheduler rewrite. A never-settling
    // frame registration (caret blink, indeterminate spinner, …) keeps
    // firing for as long as some external state says so — it does not
    // stop when an animation "completes." `pump_until_idle` must still
    // reach idle in that case: endless registrations are excluded from
    // `registration_stats().finite`, the signal the loop watches.
    //
    // Endless registrations (`FrameRegistration::endless`) are counted
    // apart from finite ones, so the harness can reach idle without
    // hitting the MAX_ITERATIONS guard. We exercise the distinction at
    // the harness level by registering an endless Paint registration on
    // the binding and asserting `pump_until_idle` returns.
    use kui::component::Empty;
    use kui::frame::{Activity, ControlFlow, FrameInfo, Lane};

    let mut h = Harness::new(|| Box::new(Empty));
    h.pump_until_idle();

    // Register an always-continuing registration on the harness's
    // binding directly. It fires every frame, but
    // `registration_stats().finite` must stay 0 — endless
    // registrations are excluded.
    let _continuous = h
        .scheduler()
        .on_frame(Lane::Paint, Activity::Essential, None, |_: &FrameInfo| {
            ControlFlow::Continue
        })
        .endless();
    // Without the endless-exclusion logic this would loop until the
    // MAX_ITERATIONS guard panics, since the registration fires every frame.
    h.pump_until_idle();
}
