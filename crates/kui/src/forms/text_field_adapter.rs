//! Adapter bridging a [`FormControl<T>`] to the existing
//! [`TextField`](crate::component::TextField) primitive.
//!
//! `TextField` is `Binding<String>`-backed and was written before forms
//! existed. The adapter:
//!
//! - Mints a [`Binding<String>`] via [`ReactiveContext::state`] seeded
//!   from `control.peek_text()`.
//! - Watches the control's text observable; when it diverges from the
//!   binding (because of programmatic
//!   [`set_value`](FormControl::set_value) /
//!   [`reset`](FormControl::reset)), writes through the binding so the
//!   text field re-renders.
//! - Wires `TextField::on_change` to
//!   [`handle_text_input`](FormControl::handle_text_input) so user
//!   typing flows back into the control.
//! - Wires `TextField::on_blur` to mark touched and
//!   [`commit`](FormControl::commit).
//! - Wires `TextField::on_submit` to also mark touched and commit, with
//!   `submit_blurs(true)` so pressing Enter both fires the side-effect
//!   pipeline and releases keyboard focus.
//! - Watches `status` and `touched` so the field rebuilds (with the
//!   `error` flag flipped) on validity transitions.

use crate::component::TextField;
use crate::reactive::ReactiveContext;

use super::control::FormControl;
use super::status::{FormStatus, UpdateOn};

/// Build a [`TextField`] wired to the given form control.
///
/// Must be called from inside [`Reactive::scope`](crate::component::data::Reactive::scope)
/// because the adapter tracks `status`, `touched`, `disabled`, and `text` for
/// that narrow scope.
///
/// `slot` is the stable scope-owned state slot for this field. Every field in
/// the same scope must use a distinct slot.
///
/// Returns the underlying [`TextField`] so callers can chain remaining
/// modifiers fluently (`.style`, `.placeholder`, `.frame_*`, …).
#[must_use]
pub fn form_text_field<T>(
    control: &FormControl<T>,
    slot: usize,
    ctx: &mut ReactiveContext<'_>,
) -> TextField
where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    let text_now = ctx.read(&control.text());
    let touched = ctx.read(&control.touched());
    let status = ctx.read(&control.status());
    let disabled = ctx.read(&control.is_disabled());

    let binding = {
        let seed = text_now.clone();
        ctx.state(slot, move || seed)
    };

    if binding.get().as_deref() != Some(&text_now) {
        binding.set(text_now);
    }

    let show_error = touched && matches!(status, FormStatus::Invalid);

    let on_input_ctrl = control.clone();
    let on_blur_ctrl = control.clone();
    let on_submit_ctrl = control.clone();

    TextField::new(binding)
        .disabled(disabled)
        .error(show_error)
        .on_change(move |new_text: &str| {
            on_input_ctrl.handle_text_input(new_text);
        })
        .on_blur(move || {
            on_blur_ctrl.mark_touched();
            if !matches!(on_blur_ctrl.peek_update_on(), UpdateOn::Submit) {
                on_blur_ctrl.commit();
            }
        })
        .on_submit(move || {
            on_submit_ctrl.mark_touched();
            on_submit_ctrl.commit();
        })
        .submit_blurs(true)
}

/// Composite form-field view: label + adapter-driven TextField + an
/// inline first-error row.
///
/// This is a *thin* composite — it's the same pattern most consumers
/// will write by hand. Exposed so the speed input (and future fields)
/// don't each re-derive it.
///
/// V1 returns `()` because the composite layout depends on theme
/// tokens that aren't part of the framework's typed surface; consumers
/// should compose their own using [`form_text_field`] +
/// [`FormControl::first_error`].
#[doc(hidden)]
pub fn form_field<T>(
    _control: &FormControl<T>,
    _slot: usize,
    _ctx: &mut ReactiveContext<'_>,
    _label: &str,
) where
    T: Clone + PartialEq + Send + Sync + 'static,
{
    // Intentionally empty; reserved for V2 once a second consumer needs
    // it. Marker function pinning the public name so adding a body is
    // not a breaking change.
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::component::{Element, TextFieldElement, VStack, View};
    use crate::environment::Environment;
    use crate::forms::Validators;

    #[test]
    fn two_fields_in_one_scope_own_distinct_text_bindings() {
        let first = FormControl::<f32>::from_str_display(1.0);
        let second = FormControl::<f32>::from_str_display(2.0);
        let first_for_scope = first.clone();
        let second_for_scope = second.clone();
        let scope = crate::Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            VStack::new((
                form_text_field(&first_for_scope, 0, ctx),
                form_text_field(&second_for_scope, 1, ctx),
            ))
        });
        let environment = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut context = harness.build_context(&environment);
        let element = scope.build(&mut context);
        let fields = element.children()[0].as_element().children();
        let first_field = fields[0]
            .as_ref()
            .as_any()
            .downcast_ref::<TextFieldElement>()
            .expect("first child is a text field");
        let second_field = fields[1]
            .as_ref()
            .as_any()
            .downcast_ref::<TextFieldElement>()
            .expect("second child is a text field");

        assert_eq!(first_field.display_text(), "1");
        assert_eq!(second_field.display_text(), "2");
    }

    #[test]
    fn user_input_flows_through_control() {
        // The adapter wires TextField::on_change -> control.handle_text_input.
        // We simulate that path directly to confirm the control reacts.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let control = FormControl::<f32>::from_str_display(1.0_f32)
            .validator(Validators::min(0.0_f32))
            .on_valid_change(move |_| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
            });

        // Simulate "user typed -1 and blurred".
        let on_change_ctrl = control.clone();
        let on_change = move |t: &str| on_change_ctrl.handle_text_input(t);
        let on_blur_ctrl = control.clone();
        let on_blur = move || {
            on_blur_ctrl.mark_touched();
            on_blur_ctrl.commit();
        };

        on_change("-1");
        on_blur();
        assert_eq!(control.peek_status(), FormStatus::Invalid);
        assert!(control.touched().peek());
        assert!(control.dirty().peek());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Now type a valid value.
        on_change("2.5");
        on_blur();
        assert_eq!(control.peek_status(), FormStatus::Valid);
        assert_eq!(control.peek_value(), Some(2.5));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn programmatic_set_value_updates_text_observable() {
        // The adapter's "reflect control.text -> binding" path is what
        // surfaces programmatic writes. We check the observable side.
        let control = FormControl::<f32>::from_str_display(1.0_f32);
        let text_obs = control.text();
        assert_eq!(text_obs.peek(), "1");
        control.set_value(3.5);
        assert_eq!(text_obs.peek(), "3.5");
    }

    #[test]
    fn submit_path_marks_touched_and_commits() {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let control = FormControl::<f32>::from_str_display(1.0_f32)
            .validator(Validators::min(0.0_f32))
            .on_valid_change(move |_| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
            });

        let on_change_ctrl = control.clone();
        let on_change = move |t: &str| on_change_ctrl.handle_text_input(t);
        let on_submit_ctrl = control.clone();
        let on_submit = move || {
            on_submit_ctrl.mark_touched();
            on_submit_ctrl.commit();
        };

        on_change("3.5");
        on_submit();
        assert_eq!(control.peek_status(), FormStatus::Valid);
        assert_eq!(control.peek_value(), Some(3.5));
        assert!(control.touched().peek());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn submit_mode_blur_does_not_commit() {
        // Adapter pattern: on_blur skips commit when UpdateOn::Submit.
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_clone = calls.clone();
        let control = FormControl::<f32>::from_str_display(1.0_f32)
            .update_on(crate::forms::UpdateOn::Submit)
            .on_valid_change(move |_| {
                calls_clone.fetch_add(1, Ordering::SeqCst);
            });

        let on_change_ctrl = control.clone();
        let on_change = move |t: &str| on_change_ctrl.handle_text_input(t);
        let on_blur_ctrl = control.clone();
        let on_blur = move || {
            on_blur_ctrl.mark_touched();
            if !matches!(
                on_blur_ctrl.peek_update_on(),
                crate::forms::UpdateOn::Submit
            ) {
                on_blur_ctrl.commit();
            }
        };

        on_change("3.5");
        on_blur();
        // Submit mode: blur should mark touched but NOT commit.
        assert!(control.touched().peek());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Now an explicit commit (e.g., Enter via on_submit) flushes.
        control.commit();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn error_visibility_requires_touched_and_invalid() {
        let control =
            FormControl::<f32>::from_str_display(1.0_f32).validator(Validators::min(0.0_f32));
        // Invalid text but not touched -> no error visual.
        control.handle_text_input("-1");
        control.commit();
        assert_eq!(control.peek_status(), FormStatus::Invalid);
        assert!(!control.touched().peek());
        // Adapter computes `touched && Invalid`; here it would be false.
        let show_error =
            control.touched().peek() && matches!(control.peek_status(), FormStatus::Invalid);
        assert!(!show_error);

        // After mark_touched, error should be visible.
        control.mark_touched();
        let show_error =
            control.touched().peek() && matches!(control.peek_status(), FormStatus::Invalid);
        assert!(show_error);
    }
}
