use super::*;
use crate::accessibility::AccessibilityRole;
use crate::animation::Transaction;
use crate::component::{AnyElement, LayoutCtx};
use crate::environment::Environment;
use crate::layout::LayoutOwner;

fn test_mount_context() -> MountContext {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    MountContext::new(runtime.handle().clone(), h.scheduler)
}

fn build_progress(view: ProgressBar) -> ProgressBarElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

fn build_spinner(view: Spinner) -> SpinnerElement {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    view.build(&mut ctx)
}

#[test]
fn determinate_clamps_value_to_unit_interval() {
    let element = build_progress(ProgressBar::determinate(1.5));
    assert_eq!(element.value(), Some(1.0));
    let element = build_progress(ProgressBar::determinate(-0.25));
    assert_eq!(element.value(), Some(0.0));
}

#[test]
fn determinate_passes_finite_value_through() {
    let element = build_progress(ProgressBar::determinate(0.42));
    assert!((element.value().unwrap() - 0.42).abs() < f32::EPSILON);
    assert!(!element.is_indeterminate());
}

#[test]
fn nan_value_is_clamped_to_zero() {
    let element = build_progress(ProgressBar::determinate(f32::NAN));
    assert_eq!(element.value(), Some(0.0));
}

#[test]
fn indeterminate_has_no_value() {
    let element = build_progress(ProgressBar::indeterminate());
    assert!(element.is_indeterminate());
    assert_eq!(element.value(), None);
}

#[test]
fn layout_uses_style_height_and_proposal_width() {
    let mut element = build_progress(ProgressBar::determinate(0.5));
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(220.0, 200.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 220.0);
    assert_eq!(size.height, ProgressBarStyle::default().height);
}

#[test]
fn rebuild_to_indeterminate_resets_animation_epoch() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = ProgressBar::determinate(0.3).build(&mut ctx);
    let original_epoch = element.epoch;

    // Advance the binding-time the BuildContext exposes; rebuild should
    // pick up the new timestamp as the reset epoch.
    ctx.set_animation_time(original_epoch + std::time::Duration::from_millis(50));

    let _ = ProgressBar::indeterminate().rebuild(&mut element, &mut ctx);
    assert!(element.is_indeterminate());
    assert!(
        element.epoch > original_epoch,
        "switching to indeterminate should reset the animation epoch"
    );
}

#[test]
fn rebuild_keeps_animation_epoch_in_indeterminate_mode() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = ProgressBar::indeterminate().build(&mut ctx);
    let original_epoch = element.epoch;

    // Advance binding-time. Epoch must stay the same — the indeterminate
    // bar's sweep is parameterised by elapsed-since-epoch and should not
    // restart just because the frame timestamp moved forward.
    ctx.set_animation_time(original_epoch + std::time::Duration::from_millis(50));

    let _ = ProgressBar::indeterminate().rebuild(&mut element, &mut ctx);
    assert_eq!(
        element.epoch, original_epoch,
        "rebuild within indeterminate mode must preserve the epoch"
    );
}

#[test]
fn determinate_progress_does_not_tick_scheduler() {
    let mut element = build_progress(ProgressBar::determinate(0.5));
    let mut mount_ctx = test_mount_context();
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    // Determinate bars set animation_active = false → the ticker is built
    // on mount but starts in the stopped state, so the binding has nothing
    // to drive.
    let scheduler = Arc::clone(mount_ctx.scheduler());
    assert_eq!(scheduler.registration_stats().firing(), 0);
}

#[test]
fn indeterminate_progress_ticks_scheduler_on_mount() {
    let mut element = build_progress(ProgressBar::indeterminate());
    let mut mount_ctx = test_mount_context();
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    let scheduler = Arc::clone(mount_ctx.scheduler());
    assert!(scheduler.registration_stats().firing() >= 1);
}

#[test]
fn unmount_drops_animation_registration() {
    let mut element = build_progress(ProgressBar::indeterminate());
    let mut mount_ctx = test_mount_context();
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    let scheduler = Arc::clone(mount_ctx.scheduler());
    assert!(scheduler.registration_stats().firing() >= 1);
    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        std::time::Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    AnyElement::on_unmount(&mut element, &lifecycle_ctx);
    assert_eq!(scheduler.registration_stats().firing(), 0);
}

#[test]
fn determinate_accessibility_value_is_percentage_string() {
    let element = build_progress(ProgressBar::determinate(0.42));
    let node = AnyElement::accessibility(&element).expect("ProgressBar exposes accessibility");
    assert_eq!(node.role, AccessibilityRole::ProgressBar);
    assert_eq!(node.value.as_deref(), Some("42%"));
}

#[test]
fn indeterminate_accessibility_value_marks_indeterminate() {
    let element = build_progress(ProgressBar::indeterminate());
    let node = AnyElement::accessibility(&element).expect("ProgressBar exposes accessibility");
    assert_eq!(node.value.as_deref(), Some("indeterminate"));
}

#[test]
fn accessibility_label_propagates() {
    let view = ProgressBar::determinate(0.5).accessibility_label("Loading prices");
    let element = build_progress(view);
    let node = AnyElement::accessibility(&element).unwrap();
    assert_eq!(node.name.as_deref(), Some("Loading prices"));
}

#[test]
fn spinner_layout_returns_diameter_square() {
    let mut element = build_spinner(Spinner::new());
    let env = Environment::new();
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let size = Element::layout(
        &mut element,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut ctx,
    );
    let expected = SpinnerStyle::default().diameter;
    assert_eq!(size, Size::new(expected, expected));
}

#[test]
fn spinner_registers_animation_on_mount() {
    let mut element = build_spinner(Spinner::new());
    let mut mount_ctx = test_mount_context();
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    // The spinner registers a continuous frame-paced ticker with the
    // scheduler binding.
    assert!(mount_ctx.scheduler().registration_stats().firing() >= 1);
}

#[test]
fn spinner_unmount_drops_ticker_registration() {
    let mut element = build_spinner(Spinner::new());
    let mut mount_ctx = test_mount_context();
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
        std::time::Instant::now(),
        mount_ctx.runtime_context().clone(),
    );
    AnyElement::on_unmount(&mut element, &lifecycle_ctx);
    // Dropping the ticker through `on_unmount` deregisters it from the
    // binding; with no other tickers the binding goes idle.
    assert!(element.ticker.is_none());
    assert_eq!(mount_ctx.scheduler().registration_stats().firing(), 0);
}

#[test]
fn spinner_accessibility_role_is_progress_bar_with_indeterminate_value() {
    let element = build_spinner(Spinner::new().accessibility_label("Loading"));
    let node = AnyElement::accessibility(&element).unwrap();
    assert_eq!(node.role, AccessibilityRole::ProgressBar);
    assert_eq!(node.value.as_deref(), Some("indeterminate"));
    assert_eq!(node.name.as_deref(), Some("Loading"));
}

#[test]
fn rebuild_progress_returns_changed_when_value_changes() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = ProgressBar::determinate(0.3).build(&mut ctx);
    let changed = ProgressBar::determinate(0.6).rebuild(&mut element, &mut ctx);
    assert!(changed);
    assert_eq!(element.value(), Some(0.6));
}

#[test]
fn rebuild_progress_no_change_returns_false() {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut ctx = _harness.build_context(&env);
    let mut element = ProgressBar::determinate(0.3).build(&mut ctx);
    let changed = ProgressBar::determinate(0.3).rebuild(&mut element, &mut ctx);
    assert!(!changed);
}

/// STATE-13: the spinner's firing is Paint demand on its own node. V0's
/// passive ticker marked nothing, so the clean-frame gate froze the spinner.
#[test]
fn spinner_fires_paint_on_its_own_node() {
    use crate::frame::Lane;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let h = crate::test_redraw::test_redraw_harness();
    let mut element = build_spinner(Spinner::new());
    let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler.clone());
    mount_ctx.set_current_element_id(Some(element.id));
    AnyElement::on_mount(&mut element, &mut mount_ctx);
    let fired = h.scheduler.fire_at(h.scheduler.current_frame_time());
    assert!(fired.lanes.contains(Lane::Paint));
    assert_eq!(fired.paint_targets, vec![element.id]);
    assert!(
        h.registry.is_paint_only(element.id),
        "the binding marks the spinner for repaint"
    );
    assert_eq!(h.scheduler.registration_stats().endless, 1);
}

#[test]
fn an_indeterminate_bar_fires_paint_and_a_determinate_bar_stays_paused() {
    use crate::frame::Lane;
    let runtime = tokio::runtime::Runtime::new().unwrap();
    for (view, fires) in [
        (ProgressBar::indeterminate(), true),
        (ProgressBar::determinate(0.5), false),
    ] {
        let h = crate::test_redraw::test_redraw_harness();
        let mut element = build_progress(view);
        let mut mount_ctx = MountContext::new(runtime.handle().clone(), h.scheduler.clone());
        mount_ctx.set_current_element_id(Some(element.id));
        AnyElement::on_mount(&mut element, &mut mount_ctx);
        let fired = h.scheduler.fire_at(h.scheduler.current_frame_time());
        assert_eq!(fired.lanes.contains(Lane::Paint), fires);
        assert_eq!(h.scheduler.registration_stats().paused, usize::from(!fires));
    }
}
