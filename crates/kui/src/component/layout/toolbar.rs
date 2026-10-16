//! Three-slot toolbar layout with bounded leading and trailing regions.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, EdgeInsets, Point, Rect, Size, SizeConstraint, Transform2D};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

const LEADING_INDEX: usize = 0;
const CENTER_INDEX: usize = 1;
const TRAILING_INDEX: usize = 2;
const CHILD_COUNT: usize = 3;

/// A horizontal toolbar with stable leading, centered, and trailing slots.
///
/// The center slot remains centered in the toolbar bounds. Leading and
/// trailing content receive bounded finite proposals so overflowing content
/// must clip or scroll within its assigned slot instead of pushing into the
/// center.
#[derive(Debug, Clone)]
pub struct ToolbarLayout<L, C, T> {
    leading: L,
    center: C,
    trailing: T,
    height: f32,
    spacing: f32,
    padding: EdgeInsets,
}

impl<L: View, C: View, T: View> ToolbarLayout<L, C, T> {
    /// Create a toolbar from leading, center, and trailing views.
    #[inline]
    pub fn new(leading: L, center: C, trailing: T) -> Self {
        Self {
            leading,
            center,
            trailing,
            height: 44.0,
            spacing: 8.0,
            padding: EdgeInsets::ZERO,
        }
    }

    /// Set the toolbar height.
    #[inline]
    #[must_use]
    pub fn height(mut self, height: f32) -> Self {
        self.height = height.max(0.0);
        self
    }

    /// Set spacing between side slots and the center slot.
    #[inline]
    #[must_use]
    pub fn spacing(mut self, spacing: f32) -> Self {
        self.spacing = spacing.max(0.0);
        self
    }

    /// Set toolbar content padding.
    #[inline]
    #[must_use]
    pub fn padding(mut self, padding: EdgeInsets) -> Self {
        self.padding = padding;
        self
    }
}

impl<L: View, C: View, T: View> View for ToolbarLayout<L, C, T> {
    type Element = ToolbarLayoutElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ToolbarLayoutElement {
            id: ElementId::new(),
            children: vec![
                ElementNode::from_view(&self.leading, ctx),
                ElementNode::from_view(&self.center, ctx),
                ElementNode::from_view(&self.trailing, ctx),
            ],
            height: self.height,
            spacing: self.spacing,
            padding: self.padding,
            child_bounds: vec![Rect::ZERO; CHILD_COUNT],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the toolbar's own fields
    /// are content-level; the three fixed child slots merge their
    /// outcomes (slot replacement on type switch is structural).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let layout_changed = element.height != self.height
            || element.spacing != self.spacing
            || element.padding != self.padding;

        element.height = self.height;
        element.spacing = self.spacing;
        element.padding = self.padding;

        let mut outcome = if layout_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        outcome = outcome.merge(reconcile_child(
            &self.leading,
            &mut element.children[LEADING_INDEX],
            ctx,
        ));
        outcome = outcome.merge(reconcile_child(
            &self.center,
            &mut element.children[CENTER_INDEX],
            ctx,
        ));
        outcome = outcome.merge(reconcile_child(
            &self.trailing,
            &mut element.children[TRAILING_INDEX],
            ctx,
        ));

        element.dirty.clear_rebuild();
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        outcome
    }
}

fn reconcile_child<V: View>(
    view: &V,
    element: &mut ElementNode,
    ctx: &mut BuildContext,
) -> crate::component::RebuildOutcome {
    let (child_outcome, type_matched) =
        Reconciler::reconcile_any_with_outcome(view, element.as_mut(), ctx);
    if type_matched {
        return child_outcome;
    }

    Reconciler::unmount_tree_with_cleanup(
        element.as_mut(),
        ctx.state_storage(),
        ctx.runtime_context()
            .expect("Toolbar reconcile_child requires runtime"),
    );
    *element = Reconciler::build_settled(view, ctx);
    crate::component::RebuildOutcome::StructureChanged
}

/// Element backing for [`ToolbarLayout`].
pub struct ToolbarLayoutElement {
    id: ElementId,
    children: Vec<ElementNode>,
    height: f32,
    spacing: f32,
    padding: EdgeInsets,
    child_bounds: Vec<Rect>,
    dirty: DirtyFlags,
}

impl Element for ToolbarLayoutElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single pass: derive the resolved toolbar box from the constraints
        // (height resolves toward `self.height`; an unbounded width measures the
        // center slot's natural width), then position+measure all three slots
        // via `ctx.layout_child` inside `layout_slots`, storing each slot's LOCAL
        // bounds. `ctx.layout_child` already laid each slot's subtree out, so the
        // old `layout_children` absolute-bounds recursion is gone.
        let resolved_height = if constraints.has_bounded_height() {
            constraints.constrain_height(self.height).max(0.0)
        } else {
            self.height.max(0.0)
        };
        let width = if constraints.has_bounded_width() {
            constraints.max.width.max(0.0)
        } else {
            self.measure_natural_width(resolved_height, ctx)
        };

        self.layout_slots(Size::new(width, resolved_height), ctx);
        self.dirty.needs_layout = false;

        constraints.constrain(Size::new(width, resolved_height))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        for (child, child_bounds) in self.children.iter().zip(&self.child_bounds) {
            ctx.push_transform(Transform2D::from_translation(child_bounds.origin));
            child.render_culled(ctx, child_bounds.size);
            ctx.pop_transform();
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

impl ToolbarLayoutElement {
    fn measure_natural_width(&mut self, height: f32, ctx: &mut LayoutCtx) -> f32 {
        // Leading and trailing are bounded slots whose width is derived from
        // the toolbar's actual width — their content (e.g. an overflowing
        // scroll view) is not allowed to drive the toolbar's intrinsic size.
        // Reporting their natural widths here propagates content like a
        // scroll view full of tabs back up to a flexible parent, which
        // then sizes the toolbar past its available slot and shifts the
        // centered slot off-screen. Only the center slot contributes.
        let content_height = content_height(height, self.padding);
        let center = ctx.layout_child(
            &mut self.children[CENTER_INDEX],
            bc_from_constraints(
                SizeConstraint::Unconstrained,
                SizeConstraint::Exact(content_height),
            ),
            true,
        );
        center.width + self.padding.horizontal()
    }

    fn layout_slots(&mut self, size: Size, ctx: &mut LayoutCtx) {
        let content_width = (size.width - self.padding.horizontal()).max(0.0);
        let content_height = content_height(size.height, self.padding);
        let content_left = self.padding.left;
        let content_right = content_left + content_width;

        let center_size = clamp_size(
            ctx.layout_child(
                &mut self.children[CENTER_INDEX],
                bc_from_constraints(
                    SizeConstraint::AtMost(content_width),
                    SizeConstraint::Exact(content_height),
                ),
                true,
            ),
            content_width,
            content_height,
        );
        let center_left = content_left + ((content_width - center_size.width) / 2.0).max(0.0);
        let center_right = center_left + center_size.width;
        let gap = if center_size.width > 0.0 {
            self.spacing
        } else {
            0.0
        };

        let leading_max = (center_left - gap - content_left).max(0.0);
        let trailing_start = (center_right + gap).min(content_right);
        let trailing_max = (content_right - trailing_start).max(0.0);

        let leading_size = self.layout_side_child(LEADING_INDEX, leading_max, content_height, ctx);
        let trailing_size =
            self.layout_side_child(TRAILING_INDEX, trailing_max, content_height, ctx);

        self.child_bounds[LEADING_INDEX] = Rect::from_xywh(
            content_left,
            centered_y(size.height, leading_size, self.padding),
            leading_size.width,
            leading_size.height,
        );
        self.child_bounds[CENTER_INDEX] = Rect::from_xywh(
            center_left,
            centered_y(size.height, center_size, self.padding),
            center_size.width,
            center_size.height,
        );
        self.child_bounds[TRAILING_INDEX] = Rect::from_xywh(
            content_right - trailing_size.width,
            centered_y(size.height, trailing_size, self.padding),
            trailing_size.width,
            trailing_size.height,
        );
    }

    fn layout_side_child(
        &mut self,
        index: usize,
        max_width: f32,
        content_height: f32,
        ctx: &mut LayoutCtx,
    ) -> Size {
        // layout-v2: the side slot's width is a CEILING, not a contract — a
        // side child keeps its natural width and is then aligned (leading
        // left, trailing right) inside its slot by `layout_slots`. A tight
        // `Exact(max_width)` would stretch a fixed-width child to the full
        // slot (e.g. a 120px button blown up to a 312px slot) and trip the
        // owner's `constrain(returned) == returned` invariant when the child
        // reports something smaller. `AtMost` preserves the old two-phase
        // behavior where the `Exact` width was merely a measurement hint.
        clamp_size(
            ctx.layout_child(
                &mut self.children[index],
                bc_from_constraints(
                    SizeConstraint::AtMost(max_width.max(0.0)),
                    SizeConstraint::Exact(content_height),
                ),
                true,
            ),
            max_width,
            content_height,
        )
    }
}

fn content_height(height: f32, padding: EdgeInsets) -> f32 {
    (height - padding.vertical()).max(0.0)
}

/// Build [`BoxConstraints`] from a per-axis width/height [`SizeConstraint`]:
/// `Exact(v)` pins both bounds, `AtMost(v)` is loose `[0, v]`, and
/// `Unconstrained` is unbounded `[0, ∞]`. Inverse of the
/// [`BoxConstraints::from_proposed`] mapping the slots used previously.
fn bc_from_constraints(wc: SizeConstraint, hc: SizeConstraint) -> BoxConstraints {
    let lo = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) => v,
        _ => 0.0,
    };
    let hi = |c: SizeConstraint| match c {
        SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
        SizeConstraint::Unconstrained => f32::INFINITY,
    };
    BoxConstraints::new(Size::new(lo(wc), lo(hc)), Size::new(hi(wc), hi(hc)))
}

fn clamp_size(size: Size, max_width: f32, max_height: f32) -> Size {
    Size::new(
        size.width.min(max_width).max(0.0),
        size.height.min(max_height).max(0.0),
    )
}

fn centered_y(toolbar_height: f32, child_size: Size, padding: EdgeInsets) -> f32 {
    padding.top + ((content_height(toolbar_height, padding) - child_size.height) / 2.0).max(0.0)
}

impl EventHandler for ToolbarLayoutElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. }
            | InputEvent::MouseButton { x, y, .. }
            | InputEvent::PointerEntered { x, y, .. } => {
                Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        let mut result = EventOutcome::ignored();

        for (index, child_bounds) in self.child_bounds.iter().copied().enumerate().rev() {
            let in_bounds =
                is_mouse_moved || local_pos.is_none_or(|point| child_bounds.contains(point));
            if !in_bounds {
                continue;
            }

            let absolute_bounds = Rect::new(
                Point::new(
                    bounds.origin.x + child_bounds.origin.x,
                    bounds.origin.y + child_bounds.origin.y,
                ),
                child_bounds.size,
            );
            let child_result = self.children[index].on_event(event, ctx, absolute_bounds);
            if child_result.is_handled() {
                return child_result;
            }
            result = result.or(child_result);
        }

        result
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::traits::Element;
    use crate::environment::Environment;
    use crate::style::Color;

    fn layout_toolbar<L: View, C: View, T: View>(
        view: ToolbarLayout<L, C, T>,
        width: f32,
    ) -> ToolbarLayoutElement {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        let mut element = view.build(&mut build_ctx);

        // layout-v2: single-pass `layout` measures and arranges all three slots
        // (it calls `layout_slots` internally), populating `cached_child_bounds`.
        // The old `layout_children` placement step is gone.
        let _size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(width, 44.0)),
            &mut layout_ctx,
        );

        element
    }

    #[test]
    fn toolbar_keeps_center_centered_with_empty_sides() {
        let element = layout_toolbar(
            ToolbarLayout::new(
                Empty,
                RectView::new().fill(Color::RED).size(360.0, 30.0),
                Empty,
            ),
            1000.0,
        );

        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds[CENTER_INDEX].origin.x, 320.0);
        assert_eq!(bounds[CENTER_INDEX].width(), 360.0);
        assert_eq!(bounds[CENTER_INDEX].center().x, 500.0);
    }

    #[test]
    fn toolbar_bounds_leading_before_center_gap() {
        let element = layout_toolbar(
            ToolbarLayout::new(
                RectView::new().fill(Color::BLUE).size(800.0, 30.0),
                RectView::new().fill(Color::RED).size(360.0, 30.0),
                Empty,
            )
            .spacing(8.0),
            1000.0,
        );

        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds[CENTER_INDEX].center().x, 500.0);
        assert!(bounds[LEADING_INDEX].right() <= bounds[CENTER_INDEX].left() - 8.0);
        assert_eq!(bounds[LEADING_INDEX].width(), 312.0);
    }

    #[test]
    fn toolbar_right_aligns_trailing_without_moving_center() {
        let element = layout_toolbar(
            ToolbarLayout::new(
                Empty,
                RectView::new().fill(Color::RED).size(360.0, 30.0),
                RectView::new().fill(Color::BLUE).size(120.0, 30.0),
            )
            .spacing(8.0),
            1000.0,
        );

        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds[CENTER_INDEX].center().x, 500.0);
        assert_eq!(bounds[TRAILING_INDEX].right(), 1000.0);
        assert_eq!(bounds[TRAILING_INDEX].width(), 120.0);
        assert!(bounds[TRAILING_INDEX].left() >= bounds[CENTER_INDEX].right() + 8.0);
    }
}
