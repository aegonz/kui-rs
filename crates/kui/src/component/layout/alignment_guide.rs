//! Alignment guide modifier for customizing alignment guide values.
//!
//! This module provides the `AlignmentGuide` view modifier that allows
//! customizing where alignment guides are positioned for a specific view.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, LayoutGuide, RebuildOutcome,
    View,
};
use crate::interaction::ElementId;
use crate::layout::{
    BoxConstraints, GuideValue, HorizontalAlignment, Point, Rect, Size, VerticalAlignment,
};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Stores custom guide overrides for a view.
///
/// Used by containers to query custom alignment guide positions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct AlignmentGuideOverride {
    /// Custom horizontal alignment guide (alignment type and value).
    pub horizontal: Option<(HorizontalAlignment, GuideValue)>,
    /// Custom vertical alignment guide (alignment type and value).
    pub vertical: Option<(VerticalAlignment, GuideValue)>,
}

impl AlignmentGuideOverride {
    /// Create an empty override (no customization).
    pub const fn none() -> Self {
        Self {
            horizontal: None,
            vertical: None,
        }
    }

    /// Create a horizontal guide override.
    pub const fn horizontal(align: HorizontalAlignment, value: GuideValue) -> Self {
        Self {
            horizontal: Some((align, value)),
            vertical: None,
        }
    }

    /// Create a vertical guide override.
    pub const fn vertical(align: VerticalAlignment, value: GuideValue) -> Self {
        Self {
            horizontal: None,
            vertical: Some((align, value)),
        }
    }

    /// Returns true if this has any overrides.
    pub fn has_override(&self) -> bool {
        self.horizontal.is_some() || self.vertical.is_some()
    }
}

/// A view modifier that customizes alignment guide values.
///
/// This modifier wraps a child view and overrides its alignment guide
/// for a specific alignment. The override only affects how the parent
/// container positions this view when using that alignment.
///
/// # Example
///
/// ```ignore
/// // Move the leading guide to 25% of the view width
/// TextView::new("Indented")
///     .alignment_guide_h(HorizontalAlignment::Leading, GuideValue::Fraction(0.25))
/// ```
#[derive(Debug, Clone)]
pub struct AlignmentGuide<V> {
    child: V,
    horizontal: Option<(HorizontalAlignment, GuideValue)>,
    vertical: Option<(VerticalAlignment, GuideValue)>,
}

impl<V> AlignmentGuide<V> {
    /// Create a new alignment guide modifier with a horizontal override.
    pub fn horizontal(child: V, align: HorizontalAlignment, value: impl Into<GuideValue>) -> Self {
        Self {
            child,
            horizontal: Some((align, value.into())),
            vertical: None,
        }
    }

    /// Create a new alignment guide modifier with a vertical override.
    pub fn vertical(child: V, align: VerticalAlignment, value: impl Into<GuideValue>) -> Self {
        Self {
            child,
            horizontal: None,
            vertical: Some((align, value.into())),
        }
    }

    /// Create a new alignment guide modifier with both horizontal and vertical overrides.
    pub fn both(
        child: V,
        h_align: HorizontalAlignment,
        h_value: impl Into<GuideValue>,
        v_align: VerticalAlignment,
        v_value: impl Into<GuideValue>,
    ) -> Self {
        Self {
            child,
            horizontal: Some((h_align, h_value.into())),
            vertical: Some((v_align, v_value.into())),
        }
    }
}

impl<V: View> View for AlignmentGuide<V> {
    type Element = AlignmentGuideElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        AlignmentGuideElement {
            id: ElementId::new(),
            child: crate::component::ElementNode::from_view(&self.child, ctx),
            horizontal: self.horizontal,
            vertical: self.vertical,
            child_size: Size::ZERO,
            child_bounds: Rect::ZERO,
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let h_changed = element.horizontal != self.horizontal;
        let v_changed = element.vertical != self.vertical;

        element.horizontal = self.horizontal;
        element.vertical = self.vertical;

        let (child_outcome, matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        if !matched {
            ctx.unmount_tree(element.child.as_mut());
            element.child = Reconciler::build_settled(&self.child, ctx);
            return RebuildOutcome::StructureChanged;
        }

        // The parent stack reads the guide when it places this element, and
        // places it again after any change here: every ancestor on the
        // reconciled path merges this outcome and is itself recorded as
        // layout-changed, so the stack is laid out again even when this
        // element is a relayout boundary. A changed guide is reported as
        // structural, which also lays the whole tree out from an empty owner.
        if h_changed || v_changed {
            RebuildOutcome::StructureChanged
        } else {
            child_outcome
        }
    }
}

/// Element backing for [`AlignmentGuide`].
pub struct AlignmentGuideElement {
    id: ElementId,
    child: ElementNode,
    horizontal: Option<(HorizontalAlignment, GuideValue)>,
    vertical: Option<(VerticalAlignment, GuideValue)>,
    child_size: Size,
    child_bounds: Rect,
}

impl AlignmentGuideElement {
    /// Get the alignment guide override for this element.
    pub fn guide_override(&self) -> AlignmentGuideOverride {
        AlignmentGuideOverride {
            horizontal: self.horizontal,
            vertical: self.vertical,
        }
    }
}

impl Element for AlignmentGuideElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Pass through — the alignment guide doesn't affect size. Measure the
        // child (the owner caches it), record its LOCAL bounds at origin, and
        // return its size unchanged.
        self.child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, self.child_size);
        self.child_size
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Child renders at local origin - no transform needed (already at 0,0)
        self.child.render_culled(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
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

    fn as_layout_guide(&self) -> Option<&dyn LayoutGuide> {
        Some(self)
    }

    fn as_layout_guide_mut(&mut self) -> Option<&mut dyn LayoutGuide> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl LayoutGuide for AlignmentGuideElement {
    fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue> {
        // Return the guide value only if it matches the requested alignment
        self.horizontal
            .filter(|(stored_align, _)| *stored_align == alignment)
            .map(|(_, value)| value)
    }

    fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue> {
        // Return the guide value only if it matches the requested alignment
        self.vertical
            .filter(|(stored_align, _)| *stored_align == alignment)
            .map(|(_, value)| value)
    }
}

impl EventHandler for AlignmentGuideElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Pass ABSOLUTE bounds to child (child fills entire container)
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    struct StatefulChild;

    struct StatefulChildElement {
        id: ElementId,
        state: usize,
    }

    impl View for StatefulChild {
        type Element = StatefulChildElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            StatefulChildElement {
                id: ElementId::new(),
                state: 0,
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for StatefulChildElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(20.0, 20.0))
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn equal_guide_keeps_child_identity_and_state() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let view = AlignmentGuide::vertical(StatefulChild, VerticalAlignment::Top, 4.0);
        let mut element = view.build(&mut ctx);
        let id = element.child.element_id();
        element
            .child
            .as_any_mut()
            .downcast_mut::<StatefulChildElement>()
            .unwrap()
            .state = 73;

        assert_eq!(
            view.rebuild_outcome(&mut element, &mut ctx),
            crate::component::RebuildOutcome::NoChange
        );
        assert_eq!(element.child.element_id(), id);
        assert_eq!(
            element
                .child
                .as_any()
                .downcast_ref::<StatefulChildElement>()
                .unwrap()
                .state,
            73
        );
    }

    #[test]
    fn equal_guide_keeps_mount_bookkeeping() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut mount = crate::lifecycle::MountContext::new(
            runtime.handle().clone(),
            harness.scheduler.clone(),
        );
        let mut reconciler = crate::reconciler::Reconciler::for_test_only();
        let view = AlignmentGuide::vertical(StatefulChild, VerticalAlignment::Top, 4.0);
        reconciler.reconcile(&view, &mut ctx, &mut mount);
        let child_id = reconciler.root().unwrap().children()[0].element_id();
        let visits = reconciler.mount_walk_visits();
        reconciler.force_full_tree_reconcile();
        reconciler.reconcile(&view, &mut ctx, &mut mount);
        assert_eq!(
            reconciler.root().unwrap().children()[0].element_id(),
            child_id
        );
        assert!(reconciler.root().unwrap().children()[0].is_mounted());
        assert_eq!(reconciler.mount_walk_visits(), visits);
    }

    #[test]
    fn child_content_outcome_passes_through_the_guide() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let view = |text| {
            AlignmentGuide::vertical(crate::TextView::new(text), VerticalAlignment::Top, 4.0)
        };
        let mut element = view("before").build(&mut ctx);
        assert_eq!(
            view("after").rebuild_outcome(&mut element, &mut ctx),
            crate::component::RebuildOutcome::ContentChanged
        );
    }

    #[test]
    fn changed_guide_is_reported_as_structural() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let guide =
            |offset: f32| AlignmentGuide::vertical(StatefulChild, VerticalAlignment::Top, offset);
        let mut element = guide(4.0).build(&mut ctx);
        assert!(
            guide(9.0)
                .rebuild_outcome(&mut element, &mut ctx)
                .is_structural()
        );
    }

    /// Lays its child out at exactly `size` and passes the child's guide on
    /// to the stack, so a guide below it is a relayout boundary.
    struct Pinned<V> {
        child: V,
        size: Size,
    }

    struct PinnedElement {
        id: ElementId,
        child: ElementNode,
        size: Size,
        child_bounds: Rect,
    }

    impl<V: View> View for Pinned<V> {
        type Element = PinnedElement;

        fn build(&self, ctx: &mut BuildContext) -> Self::Element {
            PinnedElement {
                id: ElementId::new(),
                child: ElementNode::from_view(&self.child, ctx),
                size: self.size,
                child_bounds: Rect::ZERO,
            }
        }

        fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
            self.rebuild_outcome(element, ctx).any_change()
        }

        fn rebuild_outcome(
            &self,
            element: &mut Self::Element,
            ctx: &mut BuildContext,
        ) -> RebuildOutcome {
            let (outcome, matched) =
                Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
            assert!(matched, "the child keeps its type");
            outcome
        }
    }

    impl Element for PinnedElement {
        fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
            let size = ctx.layout_child(&mut self.child, BoxConstraints::tight(self.size), true);
            self.child_bounds = Rect::new(Point::ZERO, size);
            constraints.constrain(size)
        }

        fn render(&self, ctx: &mut RenderContext, size: Size) {
            self.child.render(ctx, size);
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

        fn as_layout_guide(&self) -> Option<&dyn LayoutGuide> {
            Some(self)
        }

        fn as_layout_guide_mut(&mut self) -> Option<&mut dyn LayoutGuide> {
            Some(self)
        }

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    impl LayoutGuide for PinnedElement {
        fn horizontal_guide_override(&self, alignment: HorizontalAlignment) -> Option<GuideValue> {
            self.child.horizontal_guide_override(alignment)
        }

        fn vertical_guide_override(&self, alignment: VerticalAlignment) -> Option<GuideValue> {
            self.child.vertical_guide_override(alignment)
        }
    }

    /// Mount a centred row of a tall rect and a guided small one, change the
    /// guide by seven points, and require the guided element to move by them.
    /// With `guide_is_boundary` the guide element is laid out under tight
    /// constraints, so re-laying it alone would leave it where it was.
    fn changed_guide_moves_the_child(guide_is_boundary: bool) {
        use crate::component::{AnyElement, AnyView};
        use crate::state::Observable;
        use crate::style::Color;
        use crate::view_host::{ViewContainer, ViewFactory};
        use crate::{DynView, HStack, Reactive, RectView};

        fn guide_id(element: &dyn AnyElement) -> Option<ElementId> {
            if element.as_any().is::<AlignmentGuideElement>() {
                Some(element.element_id())
            } else {
                element
                    .children()
                    .iter()
                    .find_map(|child| guide_id(child.as_ref()))
            }
        }

        let offset = Observable::new(0.0_f32);
        let source = offset.clone();
        let factory: ViewFactory = Box::new(move || {
            Box::new(Reactive::scope(move |ctx| {
                let tall = RectView::filled(Color::BLUE).size(20.0, 100.0);
                let guide = AlignmentGuide::vertical(
                    RectView::filled(Color::RED).size(20.0, 20.0),
                    VerticalAlignment::Center,
                    GuideValue::Offset(ctx.read(&source)),
                );
                let row: Box<dyn AnyView> = if guide_is_boundary {
                    let pinned = Pinned {
                        child: guide,
                        size: Size::new(20.0, 20.0),
                    };
                    Box::new(HStack::new((tall, pinned)).align_center())
                } else {
                    Box::new(HStack::new((tall, guide)).align_center())
                };
                DynView::new(row)
            }))
        });
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let mut container = ViewContainer::new(
            factory,
            runtime.handle().clone(),
            crate::app::wake::WakeSlot::new(),
        );
        container.resize(Size::new(300.0, 150.0));
        container.rebuild();
        container.layout();
        let id = guide_id(container.reconciler().root().unwrap()).unwrap();
        let before = container.element_bounds(id).unwrap();

        offset.set(7.0);
        container.rebuild();
        container.layout();
        let after = container.element_bounds(id).unwrap();
        assert_eq!(after.origin.y, before.origin.y - 7.0);
        assert_eq!(after.size, before.size);
    }

    #[test]
    fn changed_guide_moves_the_child_when_the_guide_is_a_relayout_boundary() {
        changed_guide_moves_the_child(true);
    }

    #[test]
    fn changed_guide_moves_the_child_under_a_loose_parent() {
        changed_guide_moves_the_child(false);
    }

    #[test]
    fn test_alignment_guide_override_none() {
        let override_ = AlignmentGuideOverride::none();
        assert!(!override_.has_override());
        assert!(override_.horizontal.is_none());
        assert!(override_.vertical.is_none());
    }

    #[test]
    fn test_alignment_guide_override_horizontal() {
        let override_ = AlignmentGuideOverride::horizontal(
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.25),
        );
        assert!(override_.has_override());
        assert!(override_.horizontal.is_some());
        assert!(override_.vertical.is_none());

        let (align, value) = override_.horizontal.unwrap();
        assert_eq!(align, HorizontalAlignment::Leading);
        assert_eq!(value, GuideValue::Fraction(0.25));
    }

    #[test]
    fn test_alignment_guide_override_vertical() {
        let override_ =
            AlignmentGuideOverride::vertical(VerticalAlignment::Top, GuideValue::Absolute(10.0));
        assert!(override_.has_override());
        assert!(override_.horizontal.is_none());
        assert!(override_.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_horizontal() {
        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.5),
        );
        assert!(guide.horizontal.is_some());
        assert!(guide.vertical.is_none());
    }

    #[test]
    fn test_alignment_guide_vertical() {
        let guide =
            AlignmentGuide::vertical(Empty, VerticalAlignment::Center, GuideValue::Offset(5.0));
        assert!(guide.horizontal.is_none());
        assert!(guide.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_both() {
        let guide = AlignmentGuide::both(
            Empty,
            HorizontalAlignment::Trailing,
            GuideValue::Fraction(0.75),
            VerticalAlignment::Bottom,
            GuideValue::Absolute(20.0),
        );
        assert!(guide.horizontal.is_some());
        assert!(guide.vertical.is_some());
    }

    #[test]
    fn test_alignment_guide_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.25),
        );
        let element = guide.build(&mut ctx);

        let override_ = element.guide_override();
        assert!(override_.horizontal.is_some());
    }

    #[test]
    fn test_alignment_guide_element_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let guide = AlignmentGuide::horizontal(
            Empty,
            HorizontalAlignment::Leading,
            GuideValue::Fraction(0.5),
        );
        let mut element = guide.build(&mut build_ctx);

        // Layout should pass through to child
        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 50.0)),
            &mut layout_ctx,
        );

        // Empty view returns Size::ZERO
        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_alignment_guide_from_f32() {
        // Test that f32 converts to GuideValue::Absolute
        let guide = AlignmentGuide::horizontal(Empty, HorizontalAlignment::Leading, 25.0);
        let (_, value) = guide.horizontal.unwrap();
        assert_eq!(value, GuideValue::Absolute(25.0));
    }
}
