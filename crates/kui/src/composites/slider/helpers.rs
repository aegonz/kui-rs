//! Internal helpers shared by [`SliderElement`] and [`StepperElement`]:
//! value formatting and `Binding<bool>` provisioning for stepper's two
//! widget-specific hover zones.
//!
//! [`SliderElement`]: super::SliderElement
//! [`StepperElement`]: super::StepperElement

use std::sync::Arc;

use crate::component::BuildContext;
use crate::interaction::ElementId;
use crate::state::{Binding, OwnerInvalidation, get_or_init_positional_bool_batch};

/// Shared boxed callback type for the `on_change(...)` builder hooks on
/// [`Slider`], [`VerticalSlider`], and [`Stepper`].
///
/// [`Slider`]: super::Slider
/// [`VerticalSlider`]: super::VerticalSlider
/// [`Stepper`]: super::Stepper
pub(super) type OnChangeFn = Arc<dyn Fn(f32) + Send + Sync>;

pub(super) fn format_value(value: f32) -> String {
    if (value - value.round()).abs() < 1e-4 {
        format!("{}", value as i64)
    } else {
        format!("{value:.3}")
    }
}

/// Provision the four bindings backing a [`Stepper`]: `hovered_minus`,
/// `hovered_plus`, `focused`, `focus_visible`.
///
/// Stepper is an intentional exception to the canonical
/// `InteractionBindings` bundle (see ADR-010): its `hovered_*` slots track
/// two distinct hit zones — the minus and plus buttons — rather than the
/// single-region `hovered` state the bundle exposes. Slots 0 and 1 are
/// stepper-specific zone hovers, not the canonical
/// `InteractionSlot::Hovered` / `Pressed` keyspace; the helper keeps the
/// reservation localised to this widget so future canonical work doesn't
/// have to learn about per-zone hover. All four slots are provisioned under
/// one state-storage write lock.
///
/// [`Stepper`]: super::Stepper
pub(super) fn create_stepper_bindings(
    ctx: &BuildContext,
    element_id: ElementId,
) -> (Binding<bool>, Binding<bool>, Binding<bool>, Binding<bool>) {
    let storage = ctx
        .state_storage()
        .expect("Stepper requires BuildContext::with_state_support");
    let state_ref = ctx.state_ref();
    // The stepper paints its zone hovers from these cells. Focus guards
    // keyboard stepping and feeds the accessibility node, and the stepper
    // draws no focus ring, so neither focus cell marks it for paint.
    let mut signals = get_or_init_positional_bool_batch(
        storage,
        element_id,
        &[
            (0, OwnerInvalidation::AlwaysWithPaint),
            (1, OwnerInvalidation::AlwaysWithPaint),
            (2, OwnerInvalidation::Always),
            (3, OwnerInvalidation::Always),
        ],
    )
    .into_iter();
    let m = signals.next().expect("stepper minus-hover slot");
    let p = signals.next().expect("stepper plus-hover slot");
    let f = signals.next().expect("stepper focus slot");
    let fv = signals.next().expect("stepper focus-visible slot");
    (
        Binding::new(m, state_ref.clone()),
        Binding::new(p, state_ref.clone()),
        Binding::new(f, state_ref.clone()),
        Binding::new(fv, state_ref),
    )
}
