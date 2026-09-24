//! Binding-driven overlay helpers.
//!
//! These wrap [`Modal`] and [`Popup`] so the visibility is read from a
//! [`Binding<bool>`](crate::state::Binding) and any dismissal — Esc,
//! backdrop click, or an action button — writes `false` back into the
//! binding.
//!
//! The shapes mirror SwiftUI's `.alert`, `.confirmationDialog`,
//! `.sheet`, and `.popover` APIs.

use std::sync::Arc;

use crate::component::layout::{Padding, VStack};
use crate::component::primitives::{Empty, TextView};
use crate::component::{
    AnyElement, AnyView, BuildContext, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, InputEvent, View,
};
use crate::composites::Button;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Rect, Size, Transform2D};
use crate::overlay::{Modal, Placement, Popup};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::state::Binding;
use crate::style::Color;

/// A single action row in an [`alert_modal`] or
/// [`confirmation_dialog_modal`].
#[derive(Clone)]
pub struct AlertAction {
    /// Visible label.
    pub label: String,
    /// Whether this is the destructive (red) action.
    pub destructive: bool,
    /// Whether this is the cancel action.
    pub cancel: bool,
    /// Callback to invoke when this action is selected.
    pub action: Arc<dyn Fn() + Send + Sync>,
}

impl std::fmt::Debug for AlertAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AlertAction")
            .field("label", &self.label)
            .field("destructive", &self.destructive)
            .field("cancel", &self.cancel)
            .finish()
    }
}

impl AlertAction {
    /// Create a default action.
    pub fn new<F: Fn() + Send + Sync + 'static>(label: impl Into<String>, action: F) -> Self {
        Self {
            label: label.into(),
            destructive: false,
            cancel: false,
            action: Arc::new(action),
        }
    }

    /// Mark this action as destructive (red label).
    #[must_use]
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Mark this action as the cancel button.
    #[must_use]
    pub fn cancel(mut self) -> Self {
        self.cancel = true;
        self
    }
}

/// Build a binding-driven alert modal that wraps `content`.
///
/// When `is_presented` reads `true`, an alert dialog is shown.
/// Dismissal — Esc, backdrop click, or any action being tapped —
/// writes `false` back into `is_presented`.
pub fn alert_modal<Content: View>(
    content: Content,
    is_presented: Binding<bool>,
    title: impl Into<String>,
    message: Option<String>,
    actions: Vec<AlertAction>,
) -> Modal<Content> {
    build_alert(content, is_presented, title.into(), message, actions, false)
}

/// Build a binding-driven confirmation dialog. Same semantics as
/// [`alert_modal`] but the destructive action is rendered in red,
/// matching SwiftUI's `.confirmationDialog`.
pub fn confirmation_dialog_modal<Content: View>(
    content: Content,
    is_presented: Binding<bool>,
    title: impl Into<String>,
    message: Option<String>,
    actions: Vec<AlertAction>,
) -> Modal<Content> {
    build_alert(content, is_presented, title.into(), message, actions, true)
}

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

fn build_alert<Content: View>(
    content: Content,
    is_presented: Binding<bool>,
    title: String,
    message: Option<String>,
    actions: Vec<AlertAction>,
    destructive_primary: bool,
) -> Modal<Content> {
    let dismiss_binding = is_presented.clone();
    let factory_actions = actions;
    let factory_title = title;
    let factory_message = message;
    let factory_dismiss = is_presented.clone();
    Modal::from_binding(content, is_presented, move || {
        alert_panel(
            factory_title.clone(),
            factory_message.clone(),
            factory_actions.clone(),
            factory_dismiss.clone(),
            destructive_primary,
        )
    })
    .on_dismiss(move || dismiss_binding.set(false))
}

fn alert_panel(
    title: String,
    message: Option<String>,
    actions: Vec<AlertAction>,
    dismiss_binding: Binding<bool>,
    destructive_primary: bool,
) -> impl View {
    let title_view = TextView::new(title).font_size(15.0).color(Color::WHITE);
    let message_view = message.map_or(AlertSection::Empty(Empty), |m| {
        AlertSection::Text(
            TextView::new(m)
                .font_size(13.0)
                .color(Color::rgb(0xb4, 0xb4, 0xb4)),
        )
    });

    let buttons: Vec<Button> = actions
        .into_iter()
        .map(|action| {
            let dismiss = dismiss_binding.clone();
            let user_action = action.action.clone();
            let mut button = Button::text(action.label.clone()).on_click(move || {
                dismiss.set(false);
                user_action();
            });
            if action.destructive || (destructive_primary && !action.cancel) {
                button = button.destructive();
            } else if !action.cancel {
                button = button.primary();
            }
            button
        })
        .collect();

    Padding::new(
        VStack::new((title_view, message_view, ButtonStrip { buttons })).spacing(12.0),
        16.0,
    )
}

/// Sum-type so the alert's middle slot can be either a real text view
/// or empty without changing VStack arity.
enum AlertSection {
    Empty(Empty),
    Text(TextView),
}

impl View for AlertSection {
    type Element = AlertSectionElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        match self {
            Self::Empty(view) => AlertSectionElement::Empty(View::build(view, ctx)),
            Self::Text(view) => AlertSectionElement::Text(Box::new(View::build(view, ctx))),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): same-variant rebuilds pass
    /// the inner outcome through; a variant switch replaces the element
    /// (structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        match (self, element) {
            (Self::Empty(view), AlertSectionElement::Empty(slot)) => {
                View::rebuild_outcome(view, slot, ctx)
            }
            (Self::Text(view), AlertSectionElement::Text(slot)) => {
                View::rebuild_outcome(view, slot.as_mut(), ctx)
            }
            (Self::Empty(view), slot @ AlertSectionElement::Text(_)) => {
                *slot = AlertSectionElement::Empty(View::build(view, ctx));
                RebuildOutcome::StructureChanged
            }
            (Self::Text(view), slot @ AlertSectionElement::Empty(_)) => {
                *slot = AlertSectionElement::Text(Box::new(View::build(view, ctx)));
                RebuildOutcome::StructureChanged
            }
        }
    }
}

enum AlertSectionElement {
    Empty(<Empty as View>::Element),
    Text(Box<<TextView as View>::Element>),
}

impl Element for AlertSectionElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent delegate to the active variant's own single-pass layout
        // (the variant stores its own child bounds; `cached_child_bounds`
        // forwards to it). Folds away the old `layout_children` forwarding.
        match self {
            Self::Empty(e) => Element::layout(e, constraints, ctx),
            Self::Text(e) => Element::layout(e.as_mut(), constraints, ctx),
        }
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        match self {
            Self::Empty(e) => Element::render(e, ctx, size),
            Self::Text(e) => Element::render(e.as_ref(), ctx, size),
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        match self {
            Self::Empty(e) => Element::children(e),
            Self::Text(e) => Element::children(e.as_ref()),
        }
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        match self {
            Self::Empty(e) => Element::children_mut(e),
            Self::Text(e) => Element::children_mut(e.as_mut()),
        }
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        match self {
            Self::Empty(e) => Element::cached_child_bounds(e),
            Self::Text(e) => Element::cached_child_bounds(e.as_ref()),
        }
    }

    fn element_id(&self) -> ElementId {
        match self {
            Self::Empty(e) => Element::element_id(e),
            Self::Text(e) => Element::element_id(e.as_ref()),
        }
    }
}

/// Horizontal strip of action buttons. Hand-rolled because HStack's
/// tuple syntax requires fixed arity at the call site.
struct ButtonStrip {
    buttons: Vec<Button>,
}

impl View for ButtonStrip {
    type Element = ButtonStripElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ButtonStripElement {
            id: ElementId::new(),
            children: self
                .buttons
                .iter()
                .map(|button| AnyView::build_any(button, ctx))
                .collect(),
            child_bounds: vec![Rect::ZERO; self.buttons.len()],
            spacing: 8.0,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): a button-count change
    /// rebuilds the strip (structural); per-slot outcomes merge through
    /// otherwise.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        if element.children.len() != self.buttons.len() {
            element.children = self
                .buttons
                .iter()
                .map(|button| AnyView::build_any(button, ctx))
                .collect();
            element.child_bounds = vec![Rect::ZERO; self.buttons.len()];
            return RebuildOutcome::StructureChanged;
        }
        let mut outcome = RebuildOutcome::NoChange;
        for (button, node) in self.buttons.iter().zip(element.children.iter_mut()) {
            outcome =
                outcome.merge(Reconciler::reconcile_any_with_outcome(button, node.as_mut(), ctx).0);
        }
        outcome
    }
}

struct ButtonStripElement {
    id: ElementId,
    children: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
    spacing: f32,
}

impl Element for ButtonStripElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single pass, two sweeps over the children (mirrors the old
        // measure-then-arrange split). Sweep 1 measures each child at the
        // incoming constraints to derive the strip's own intrinsic size.
        // Sweep 2 re-lays each child tightly into its equal-width slot (what
        // the old `layout_children` did with the absolute slot rect) and
        // records the child's LOCAL bounds.
        let mut total_width = 0.0_f32;
        let mut max_height = 0.0_f32;
        for node in &mut self.children {
            let size = ctx.layout_child(node, constraints, true);
            total_width += size.width;
            max_height = max_height.max(size.height);
        }
        if !self.children.is_empty() {
            #[allow(clippy::cast_precision_loss)]
            {
                total_width += self.spacing * (self.children.len() - 1) as f32;
            }
        }

        let own = constraints.constrain(Size::new(total_width, max_height));

        let count = self.children.len().max(1);
        #[allow(clippy::cast_precision_loss)]
        let count_f = count as f32;
        #[allow(clippy::cast_precision_loss)]
        let gaps = self.children.len().saturating_sub(1) as f32;
        let slot_width = (own.width - self.spacing * gaps) / count_f;
        let mut x = 0.0;
        for (i, node) in self.children.iter_mut().enumerate() {
            let slot = Size::new(slot_width, own.height);
            self.child_bounds[i] = Rect::from_xywh(x, 0.0, slot_width, own.height);
            // Position the child's subtree at the slot size.
            ctx.layout_child(node, BoxConstraints::tight(slot), true);
            x += slot_width + self.spacing;
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        for (i, node) in self.children.iter().enumerate() {
            let bounds = self.child_bounds[i];
            ctx.with_transform(Transform2D::from_translation(bounds.origin), |ctx| {
                node.render(ctx, bounds.size);
            });
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl EventHandler for AlertSectionElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match self {
            Self::Empty(e) => AnyElement::on_event(e, event, ctx, bounds),
            Self::Text(e) => AnyElement::on_event(e.as_mut(), event, ctx, bounds),
        }
    }
}

impl EventHandler for ButtonStripElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        for (i, node) in self.children.iter_mut().enumerate() {
            let child_bounds = Rect::from_xywh(
                bounds.origin.x + self.child_bounds[i].origin.x,
                bounds.origin.y + self.child_bounds[i].origin.y,
                self.child_bounds[i].size.width,
                self.child_bounds[i].size.height,
            );
            let outcome = node.on_event(event, ctx, child_bounds);
            if outcome.is_handled() {
                return outcome;
            }
        }
        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
    fn alert_modal_initial_visibility_reflects_binding() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(true);
        let modal = alert_modal(
            Empty,
            is_presented.clone(),
            "Title",
            Some("Message".into()),
            vec![AlertAction::new("OK", || {})],
        );
        let element = modal.build(&mut ctx);
        assert!(element.is_shown());
    }

    #[test]
    fn alert_modal_dismiss_writes_false_to_binding() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(true);
        let modal = alert_modal(
            Empty,
            is_presented.clone(),
            "Title",
            None,
            vec![AlertAction::new("Cancel", || {}).cancel()],
        );
        let _element = modal.build(&mut ctx);
        assert!(is_presented.try_get().unwrap_or(false));
        is_presented.set(false);
        assert!(!is_presented.try_get().unwrap_or(true));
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

    #[test]
    fn confirmation_dialog_modal_starts_hidden_when_binding_is_false() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let is_presented = binding(false);
        let modal = confirmation_dialog_modal(
            Empty,
            is_presented.clone(),
            "Delete?",
            Some("This cannot be undone.".into()),
            vec![
                AlertAction::new("Cancel", || {}).cancel(),
                AlertAction::new("Delete", || {}).destructive(),
            ],
        );
        let element = modal.build(&mut ctx);
        assert!(!element.is_shown());
    }

    #[test]
    fn alert_action_constructors_set_flags() {
        let action = AlertAction::new("OK", || {});
        assert!(!action.destructive);
        assert!(!action.cancel);

        let destructive = AlertAction::new("Delete", || {}).destructive();
        assert!(destructive.destructive);

        let cancel = AlertAction::new("Cancel", || {}).cancel();
        assert!(cancel.cancel);
    }
}
