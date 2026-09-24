//! Binding-driven overlay helpers.
//!
//! These wrap [`Modal`] and [`Popup`] so the visibility is read from a
//! [`Binding<bool>`](crate::state::Binding) and any dismissal — Esc or a
//! backdrop click — writes `false` back into the binding.
//!
//! The shapes mirror SwiftUI's `.sheet` and `.popover` APIs.

use crate::component::View;
use crate::overlay::{Modal, Placement, Popup};
use crate::state::Binding;

/// Build a binding-driven sheet modal — a full-screen modal with a
/// caller-provided content factory.
pub fn sheet_modal<Content, F, V>(
    content: Content,
    is_presented: Binding<bool>,
    sheet_content: F,
) -> Modal<Content>
where
    Content: View,
    F: Fn() -> V + Send + Sync + 'static,
    V: View + 'static,
{
    let dismiss_binding = is_presented.clone();
    Modal::from_binding(content, is_presented, sheet_content)
        .on_dismiss(move || dismiss_binding.set(false))
}

/// Build a binding-driven popover anchored to `anchor`.
pub fn popover<Anchor, F, V>(
    anchor: Anchor,
    is_presented: Binding<bool>,
    placement: Placement,
    popover_content: F,
) -> Popup<Anchor>
where
    Anchor: View,
    F: Fn() -> V + Send + Sync + 'static,
    V: View + 'static,
{
    let dismiss_binding = is_presented.clone();
    Popup::from_binding(anchor, is_presented, popover_content)
        .placement(placement)
        .on_dismiss(move || dismiss_binding.set(false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::Element;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    fn binding(initial: bool) -> Binding<bool> {
        let h = crate::test_redraw::test_redraw_harness();
        let owner = crate::interaction::ElementId::new();
        let (signal, _) = crate::state::get_or_init_state(
            &h.storage,
            owner,
            crate::state::StateSlot::Positional(0),
            crate::state::OwnerInvalidation::Never,
            || initial,
        );
        Binding::new(signal, h.state_ref)
    }

    #[test]
    fn sheet_modal_initial_visibility_reflects_binding() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(true);
        let modal = sheet_modal(Empty, is_presented.clone(), || Empty);
        let element = modal.build(&mut ctx);
        assert!(element.is_shown());
    }

    #[test]
    fn sheet_modal_starts_hidden_when_binding_is_false() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(false);
        let modal = sheet_modal(Empty, is_presented.clone(), || Empty);
        let element = modal.build(&mut ctx);
        assert!(!element.is_shown());
    }

    #[test]
    fn binding_visibility_write_invalidates_exact_modal_element() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let is_presented = binding(false);
        let modal = sheet_modal(Empty, is_presented.clone(), || Empty);
        let element = modal.build(&mut ctx);
        let id = Element::element_id(&element);
        assert_eq!(is_presented.dependency_edge_count(), 1);
        harness.registry.clear();

        is_presented.set(true);

        assert!(harness.registry.is_dirty(id));
    }

    #[test]
    fn popover_initial_visibility_reflects_binding() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(true);
        let popup = popover(Empty, is_presented.clone(), Placement::BottomStart, || {
            Empty
        });
        let element = popup.build(&mut ctx);
        assert!(element.is_shown());
    }
}
