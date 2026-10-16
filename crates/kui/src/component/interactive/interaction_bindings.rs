//! Canonical interaction-state bindings for composite widgets.
//!
//! Seven composite widgets used to roll their own ~identical helper that
//! returned an anonymous tuple of `Binding<bool>` for hover / press /
//! focus / focus-visible state. Slot indices were bare integer literals
//! and the conventions diverged — four different orderings across one
//! module. This bundle replaces those helpers with a typed struct keyed
//! by a stable enum: slot indices become enum-named, slot ordering at
//! the call site no longer matters, and the `state_storage` write lock
//! is acquired exactly once per element regardless of slot count.
//!
//! Stepper remains an intentional exception — its two widget-specific
//! hover zones (`hovered_minus` / `hovered_plus`) don't map to the
//! single canonical `hovered` field, so `create_stepper_bindings` is
//! kept verbatim. See `wiki/engineering/kui/adr/adr-010-interaction-bindings.md`.
//!
//! # Example
//!
//! ```ignore
//! let InteractionBindings { hovered, pressed, focused, focus_visible, .. } =
//!     InteractionBindings::builder(ctx, id)
//!         .hovered()
//!         .pressed()
//!         .focused()
//!         .focus_visible()
//!         .build();
//! ```

use crate::component::context::BuildContext;
use crate::interaction::ElementId;
use crate::state::{Binding, OwnerInvalidation};
use smallvec::SmallVec;

/// Canonical slot indices for interaction-state bindings.
///
/// The discriminant doubles as the internal state slot index, so slot
/// uniqueness across the canonical interaction set is enforced by the type
/// system — a composite that asks for both `.hovered()` and `.pressed()` is
/// guaranteed slots `0` and `1` and no future canonical slot can collide.
#[repr(u16)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum InteractionSlot {
    /// Pointer is inside the widget's hit region.
    Hovered = 0,
    /// Primary pointer/key activation is in flight.
    Pressed = 1,
    /// Widget owns keyboard focus.
    Focused = 2,
    /// Focus is visible (focus ring should render).
    FocusVisible = 3,
    /// Widget is in a disabled state (no input accepted).
    Disabled = 4,
    /// An active pointer drag is in progress (sliders, draggable handles).
    Dragging = 5,
    /// Widget is in a selected state (selectable rows, toggles).
    Selected = 6,
}

impl InteractionSlot {
    /// The slot's raw `u16` index, matching its enum discriminant.
    #[inline]
    pub fn raw(self) -> u16 {
        self as u16
    }

    /// What a write to the slot marks on its owner. A control paints hover,
    /// press and the focus ring from these cells while the view that
    /// describes it stays equal, so a write marks paint as well. Focus only
    /// guards keyboard activation and feeds the accessibility node, so a
    /// focus write marks rebuild alone and leaves the repaint boundaries
    /// above the owner replaying.
    #[inline]
    fn owner_invalidation(self) -> OwnerInvalidation {
        match self {
            Self::Focused => OwnerInvalidation::Always,
            _ => OwnerInvalidation::AlwaysWithPaint,
        }
    }
}

/// Bundle of per-element interaction-state bindings.
///
/// Each field is `Some(_)` only if the composite requested that slot via
/// [`InteractionBindings::builder`]; otherwise it's `None`. Composites
/// destructure with field-named patterns
/// (`InteractionBindings { hovered: Some(hovered), .. }`) so a typo or
/// reordered slot surfaces as a compile error rather than silent miswiring.
#[derive(Clone, Debug)]
pub struct InteractionBindings {
    /// `true` while the pointer is inside the widget's hit region.
    pub hovered: Option<Binding<bool>>,
    /// `true` while a primary press is in flight.
    pub pressed: Option<Binding<bool>>,
    /// `true` while the widget owns keyboard focus.
    pub focused: Option<Binding<bool>>,
    /// `true` while the focus ring should be visible.
    pub focus_visible: Option<Binding<bool>>,
    /// `true` while the widget is non-interactive.
    pub disabled: Option<Binding<bool>>,
    /// `true` while a pointer drag is in progress.
    pub dragging: Option<Binding<bool>>,
    /// `true` while the widget is in a selected state.
    pub selected: Option<Binding<bool>>,
}

impl InteractionBindings {
    /// Begin building a bundle. Chain slot methods
    /// (`.hovered()` / `.pressed()` / …) then call `.build()`.
    ///
    /// The builder reserves slots in any order; `.build()` acquires the
    /// state-storage write lock once and constructs every requested
    /// `Binding<bool>` in canonical slot order.
    #[inline]
    pub fn builder<'a, 'b>(
        ctx: &'a BuildContext<'b>,
        element_id: ElementId,
    ) -> InteractionBindingsBuilder<'a, 'b> {
        InteractionBindingsBuilder {
            ctx,
            element_id,
            slots: SlotMask::default(),
        }
    }
}

/// Builder accumulating requested slots before lock acquisition.
///
/// See [`InteractionBindings::builder`].
pub struct InteractionBindingsBuilder<'a, 'b> {
    ctx: &'a BuildContext<'b>,
    element_id: ElementId,
    slots: SlotMask,
}

#[derive(Default, Clone, Copy)]
struct SlotMask {
    bits: u8,
}

impl SlotMask {
    #[inline]
    fn set(&mut self, slot: InteractionSlot) {
        self.bits |= 1 << slot.raw();
    }

    #[inline]
    fn contains(self, slot: InteractionSlot) -> bool {
        self.bits & (1 << slot.raw()) != 0
    }
}

const CANONICAL_SLOTS: [InteractionSlot; 7] = [
    InteractionSlot::Hovered,
    InteractionSlot::Pressed,
    InteractionSlot::Focused,
    InteractionSlot::FocusVisible,
    InteractionSlot::Disabled,
    InteractionSlot::Dragging,
    InteractionSlot::Selected,
];

impl InteractionBindingsBuilder<'_, '_> {
    /// Reserve the [`InteractionSlot::Hovered`] slot.
    #[inline]
    #[must_use]
    pub fn hovered(mut self) -> Self {
        self.slots.set(InteractionSlot::Hovered);
        self
    }

    /// Reserve the [`InteractionSlot::Pressed`] slot.
    #[inline]
    #[must_use]
    pub fn pressed(mut self) -> Self {
        self.slots.set(InteractionSlot::Pressed);
        self
    }

    /// Reserve the [`InteractionSlot::Focused`] slot.
    #[inline]
    #[must_use]
    pub fn focused(mut self) -> Self {
        self.slots.set(InteractionSlot::Focused);
        self
    }

    /// Reserve the [`InteractionSlot::FocusVisible`] slot.
    #[inline]
    #[must_use]
    pub fn focus_visible(mut self) -> Self {
        self.slots.set(InteractionSlot::FocusVisible);
        self
    }

    /// Reserve the [`InteractionSlot::Disabled`] slot.
    #[inline]
    #[must_use]
    pub fn disabled(mut self) -> Self {
        self.slots.set(InteractionSlot::Disabled);
        self
    }

    /// Reserve the [`InteractionSlot::Dragging`] slot.
    #[inline]
    #[must_use]
    pub fn dragging(mut self) -> Self {
        self.slots.set(InteractionSlot::Dragging);
        self
    }

    /// Reserve the [`InteractionSlot::Selected`] slot.
    #[inline]
    #[must_use]
    pub fn selected(mut self) -> Self {
        self.slots.set(InteractionSlot::Selected);
        self
    }

    /// Acquire the state-storage write lock once and materialise every
    /// requested slot's `Binding<bool>`. Unrequested slots are `None`.
    ///
    /// # Panics
    ///
    /// Panics if `BuildContext::state_storage()` is unavailable — every
    /// interactive composite requires the context to be built with state
    /// support. Production wires this in `ViewContainer`; tests use
    /// `kui::test_redraw::test_redraw_harness`.
    pub fn build(self) -> InteractionBindings {
        let storage = self.ctx.state_storage().expect(
            "interactive composite requires BuildContext::with_state_support — \
             ViewContainer wires this in production; tests must use \
             kui::test_redraw::test_redraw_harness",
        );
        let state_ref = self.ctx.state_ref();
        let mut bindings = InteractionBindings {
            hovered: None,
            pressed: None,
            focused: None,
            focus_visible: None,
            disabled: None,
            dragging: None,
            selected: None,
        };
        let requested_slots: SmallVec<[InteractionSlot; 8]> = CANONICAL_SLOTS
            .into_iter()
            .filter(|slot| self.slots.contains(*slot))
            .collect();
        let positional_slots: SmallVec<[(usize, OwnerInvalidation); 8]> = requested_slots
            .iter()
            .map(|slot| (usize::from(slot.raw()), slot.owner_invalidation()))
            .collect();
        let signals = crate::state::get_or_init_positional_bool_batch(
            storage,
            self.element_id,
            &positional_slots,
        );
        for (slot, signal) in requested_slots.into_iter().zip(signals) {
            let binding = Binding::new(signal, state_ref.clone());
            match slot {
                InteractionSlot::Hovered => bindings.hovered = Some(binding),
                InteractionSlot::Pressed => bindings.pressed = Some(binding),
                InteractionSlot::Focused => bindings.focused = Some(binding),
                InteractionSlot::FocusVisible => bindings.focus_visible = Some(binding),
                InteractionSlot::Disabled => bindings.disabled = Some(binding),
                InteractionSlot::Dragging => bindings.dragging = Some(binding),
                InteractionSlot::Selected => bindings.selected = Some(binding),
            }
        }
        bindings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environment::Environment;

    #[test]
    fn builder_returns_only_requested_slots() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let ctx = harness.build_context(&env);
        let id = ElementId::new();
        let bindings = InteractionBindings::builder(&ctx, id)
            .hovered()
            .focused()
            .build();
        assert!(bindings.hovered.is_some());
        assert!(bindings.focused.is_some());
        assert!(bindings.pressed.is_none());
        assert!(bindings.focus_visible.is_none());
        assert!(bindings.disabled.is_none());
        assert!(bindings.dragging.is_none());
        assert!(bindings.selected.is_none());
    }

    #[test]
    fn slot_order_is_independent_of_builder_call_order() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let ctx = harness.build_context(&env);
        let id = ElementId::new();

        let a = InteractionBindings::builder(&ctx, id)
            .hovered()
            .pressed()
            .focused()
            .focus_visible()
            .build();
        let b = InteractionBindings::builder(&ctx, id)
            .focus_visible()
            .focused()
            .pressed()
            .hovered()
            .build();
        assert_eq!(a.hovered.unwrap().key(), b.hovered.unwrap().key());
        assert_eq!(a.pressed.unwrap().key(), b.pressed.unwrap().key());
        assert_eq!(a.focused.unwrap().key(), b.focused.unwrap().key());
        assert_eq!(
            a.focus_visible.unwrap().key(),
            b.focus_visible.unwrap().key()
        );
    }

    #[test]
    fn rebuild_preserves_binding_value() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let ctx = harness.build_context(&env);
        let id = ElementId::new();

        let first = InteractionBindings::builder(&ctx, id).hovered().build();
        first.hovered.as_ref().unwrap().set(true);

        let second = InteractionBindings::builder(&ctx, id).hovered().build();
        assert_eq!(second.hovered.unwrap().get(), Some(true));
    }

    // The owner paints from the cell while its view stays equal, so the
    // rebuild a write asks for reports no change. The paint mark is what
    // tells a repaint boundary above the owner to capture it again.
    #[test]
    fn a_write_marks_the_owner_for_rebuild_and_for_paint() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let ctx = harness.build_context(&env);
        let id = ElementId::new();
        let hovered = InteractionBindings::builder(&ctx, id)
            .hovered()
            .build()
            .hovered
            .unwrap();
        let _ = harness.registry.drain_all();

        hovered.set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.contains(&id));
        assert!(paint.contains(&id));

        hovered.set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.is_empty() && paint.is_empty(), "an equal write");

        harness.registry.mark_dirty(id);
        hovered.set(false);
        let (_, paint) = harness.registry.drain_all();
        assert!(paint.contains(&id), "behind a pending rebuild mark");
    }

    // No control paints from `focused`: it guards keyboard activation and
    // feeds the accessibility node, while the focus ring is painted from
    // `focus_visible`. A focus write rebuilds the owner and leaves the
    // repaint boundaries above it replaying.
    #[test]
    fn a_focus_write_marks_the_owner_for_rebuild_only() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let ctx = harness.build_context(&env);
        let id = ElementId::new();
        let bindings = InteractionBindings::builder(&ctx, id)
            .focused()
            .focus_visible()
            .build();
        let _ = harness.registry.drain_all();

        bindings.focused.unwrap().set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.contains(&id));
        assert!(!paint.contains(&id), "nothing paints from focus");

        bindings.focus_visible.unwrap().set(true);
        let (rebuild, paint) = harness.registry.drain_all();
        assert!(rebuild.contains(&id));
        assert!(paint.contains(&id), "the focus ring is painted");
    }

    #[test]
    fn slot_indices_match_enum_discriminants() {
        // Pins the on-disk slot keyspace so a reorder of the enum (which
        // would silently shift production state keys across releases)
        // surfaces as a test failure rather than a runtime regression.
        assert_eq!(InteractionSlot::Hovered.raw(), 0);
        assert_eq!(InteractionSlot::Pressed.raw(), 1);
        assert_eq!(InteractionSlot::Focused.raw(), 2);
        assert_eq!(InteractionSlot::FocusVisible.raw(), 3);
        assert_eq!(InteractionSlot::Disabled.raw(), 4);
        assert_eq!(InteractionSlot::Dragging.raw(), 5);
        assert_eq!(InteractionSlot::Selected.raw(), 6);
    }
}
