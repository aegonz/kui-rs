//! Generic `.accessibility_label` / `.accessibility_role` / `.accessibility_value`
//! modifier wrapper.
//!
//! Promotes the per-control labelling pattern (`Button::accessibility_label`,
//! `Switch::accessibility_label`, …) to a view-tree wrapper that can apply to
//! *any* view. The wrapper is a layout-passthrough — it never alters
//! measurement, positioning, render output, or hit testing — and only adds a
//! second accessibility node above the wrapped subtree.
//!
//! # Semantics
//!
//! `view.accessibility_label("Save")` produces a new accessibility node whose
//! bounds match the wrapped subtree and whose name is "Save". The wrapped
//! view's own accessibility node (if any) becomes a child of the wrapper's
//! node in the tree.
//!
//! When no fields are set the wrapper emits no accessibility node at all,
//! making it a pure no-op. The role defaults to
//! [`AccessibilityRole::Generic`] when only a label / value is supplied; an
//! explicit `.accessibility_role(...)` overrides it.

use crate::accessibility::{AccessibilityNode, AccessibilityRole};
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Accessible, AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
    View,
};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, FlexItemStyle, Flexibility, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::responsive::StyleContext;

/// View wrapper that attaches accessibility metadata to any subtree.
///
/// Use the `.accessibility_label`, `.accessibility_role`, and
/// `.accessibility_value` modifiers on [`crate::component::ViewExt`] to build
/// one of these. See the module docs for the precise semantics.
#[derive(Debug, Clone)]
pub struct AccessibilityModifier<V> {
    content: V,
    label: Option<String>,
    role: Option<AccessibilityRole>,
    value: Option<String>,
}

impl<V: View> AccessibilityModifier<V> {
    /// Wrap `content` with no accessibility overrides yet. Apply
    /// `.label(...)`, `.role(...)`, `.value(...)` to set fields.
    #[inline]
    pub fn new(content: V) -> Self {
        Self {
            content,
            label: None,
            role: None,
            value: None,
        }
    }

    /// Set the accessible name (label) for this subtree.
    #[inline]
    #[must_use]
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = Some(label.into());
        self
    }

    /// Override the accessibility role for this subtree.
    #[inline]
    #[must_use]
    pub fn role(mut self, role: AccessibilityRole) -> Self {
        self.role = Some(role);
        self
    }

    /// Set the accessible value (used by editable / valued controls).
    #[inline]
    #[must_use]
    pub fn value(mut self, value: impl Into<String>) -> Self {
        self.value = Some(value.into());
        self
    }

    /// Chain-friendly alias for [`Self::label`].
    ///
    /// Shadows [`crate::component::ViewExt::accessibility_label`] when applied
    /// to an existing [`AccessibilityModifier`], so chains such as
    /// `view.accessibility_label("X").accessibility_role(role)` merge into a
    /// single wrapper instead of stacking two of them.
    #[inline]
    #[must_use]
    pub fn accessibility_label(self, label: impl Into<String>) -> Self {
        self.label(label)
    }

    /// Chain-friendly alias for [`Self::role`]. See
    /// [`Self::accessibility_label`] for the merging semantics.
    #[inline]
    #[must_use]
    pub fn accessibility_role(self, role: AccessibilityRole) -> Self {
        self.role(role)
    }

    /// Chain-friendly alias for [`Self::value`]. See
    /// [`Self::accessibility_label`] for the merging semantics.
    #[inline]
    #[must_use]
    pub fn accessibility_value(self, value: impl Into<String>) -> Self {
        self.value(value)
    }
}

impl<V: View> View for AccessibilityModifier<V> {
    type Element = AccessibilityModifierElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AccessibilityModifierElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            label: self.label.clone(),
            role: self.role,
            value: self.value.clone(),
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): own-field updates are
    /// content-level; the child's outcome passes through (type switch
    /// replaces the element — structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let label_changed = element.label != self.label;
        let role_changed = element.role != self.role;
        let value_changed = element.value != self.value;
        element.label = self.label.clone();
        element.role = self.role;
        element.value = self.value.clone();
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if label_changed || role_changed || value_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }
}

/// Element backing [`AccessibilityModifier`].
pub struct AccessibilityModifierElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    label: Option<String>,
    role: Option<AccessibilityRole>,
    value: Option<String>,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl AccessibilityModifierElement {
    /// Returns the configured accessible label, if any.
    #[inline]
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    /// Returns the configured accessibility role override, if any.
    #[inline]
    pub fn role(&self) -> Option<AccessibilityRole> {
        self.role
    }

    /// Returns the configured accessible value, if any.
    #[inline]
    pub fn value(&self) -> Option<&str> {
        self.value.as_deref()
    }
}

impl Element for AccessibilityModifierElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Layout-passthrough wrapper: forward constraints to the child, record
        // its LOCAL bounds at origin, return the child's size unchanged.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    // Layout passthrough: forward the child's stack/flex participation hints so
    // an `.accessibility_label(...)` wrapper never changes how the subtree sizes
    // inside a stack or flex container.
    fn flexibility(&self) -> Flexibility {
        self.child.flexibility()
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        self.child.wants_fill(axis)
    }

    fn min_main_size(&self, axis: Axis) -> Option<f32> {
        self.child.min_main_size(axis)
    }

    fn flex_item_style(&self, ctx: &StyleContext) -> Option<FlexItemStyle> {
        self.child.flex_item_style(ctx)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Accessible for AccessibilityModifierElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        if self.label.is_none() && self.role.is_none() && self.value.is_none() {
            return None;
        }
        let role = self.role.unwrap_or(AccessibilityRole::Generic);
        let mut node = AccessibilityNode::new(role).element_id(self.id);
        if let Some(label) = &self.label {
            node = node.name(label.clone());
        }
        if let Some(value) = &self.value {
            node = node.value(value.clone());
        }
        Some(node)
    }
}

impl EventHandler for AccessibilityModifierElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl Lifecycle for AccessibilityModifierElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    #[test]
    fn empty_wrapper_emits_no_accessibility_node() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = AccessibilityModifier::new(Empty).build(&mut ctx);
        assert!(<AccessibilityModifierElement as Accessible>::accessibility(&element).is_none());
        assert!(!element.children().is_empty());
    }

    #[test]
    fn label_only_emits_generic_node_with_name() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = AccessibilityModifier::new(Empty)
            .label("Save")
            .build(&mut ctx);
        let node = <AccessibilityModifierElement as Accessible>::accessibility(&element)
            .expect("a label should produce a node");
        assert_eq!(node.name.as_deref(), Some("Save"));
        assert_eq!(node.role, AccessibilityRole::Generic);
        assert_eq!(node.element_id, Some(element.element_id()));
    }

    #[test]
    fn role_override_replaces_generic_role() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = AccessibilityModifier::new(Empty)
            .label("Search")
            .role(AccessibilityRole::SearchField)
            .build(&mut ctx);
        let node = <AccessibilityModifierElement as Accessible>::accessibility(&element).unwrap();
        assert_eq!(node.role, AccessibilityRole::SearchField);
        assert_eq!(node.name.as_deref(), Some("Search"));
    }

    #[test]
    fn value_field_propagates() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = AccessibilityModifier::new(Empty)
            .label("Volume")
            .value("42%")
            .build(&mut ctx);
        let node = <AccessibilityModifierElement as Accessible>::accessibility(&element).unwrap();
        assert_eq!(node.value.as_deref(), Some("42%"));
    }

    #[test]
    fn rebuild_picks_up_field_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AccessibilityModifier::new(Empty)
            .label("Old")
            .build(&mut ctx);
        assert_eq!(element.label(), Some("Old"));

        AccessibilityModifier::new(Empty)
            .label("New")
            .role(AccessibilityRole::Button)
            .rebuild(&mut element, &mut ctx);

        assert_eq!(element.label(), Some("New"));
        assert_eq!(element.role(), Some(AccessibilityRole::Button));
        let node = <AccessibilityModifierElement as Accessible>::accessibility(&element).unwrap();
        assert_eq!(node.role, AccessibilityRole::Button);
        assert_eq!(node.name.as_deref(), Some("New"));
    }

    #[test]
    fn layout_passes_through_to_child() {
        use crate::component::primitives::RectView;
        use crate::style::Color;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = AccessibilityModifier::new(RectView::filled(Color::RED).size(80.0, 40.0))
            .label("photo");
        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::new(80.0, 40.0));
    }

    #[test]
    fn render_passes_through_to_child() {
        use crate::component::primitives::RectView;
        use crate::style::Color;

        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut render_ctx = RenderContext::new();

        let view = AccessibilityModifier::new(RectView::filled(Color::BLUE).size(40.0, 30.0))
            .label("hello");
        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        Element::render(&element, &mut render_ctx, size);
        assert_eq!(render_ctx.len(), 1);
    }
}
