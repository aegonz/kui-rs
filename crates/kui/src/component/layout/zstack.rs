//! Z-axis stack layout container for layering views.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle, RebuildOutcome, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::interaction::ElementId;
use crate::layout::{Alignment, BoxConstraints, Point, Rect, Size, Transform2D};
use crate::lifecycle::LifecycleContext;
use crate::render::RenderContext;

/// A stack that layers children on top of each other (z-axis).
///
/// Children are rendered in order: first child at the bottom, last child on top.
/// All children share the same bounds and are aligned according to the alignment setting.
///
/// # Example
///
/// ```ignore
/// ZStack::new((
///     // Background (bottom)
///     RectView::filled(Color::BLUE),
///     // Content (middle)
///     Text::new("Hello"),
///     // Overlay (top)
///     Badge::new("3"),
/// ))
/// .alignment(Alignment::TOP_TRAILING)
/// ```
#[derive(Debug, Clone)]
pub struct ZStack<C> {
    /// The children to layer.
    children: C,
    /// Alignment of children within the stack bounds.
    alignment: Alignment,
}

impl<C: ViewTuple> ZStack<C> {
    /// Create a new z-stack with the given children.
    #[inline]
    pub fn new(children: C) -> Self {
        Self {
            children,
            alignment: Alignment::CENTER,
        }
    }

    /// Set the alignment of children within the stack.
    ///
    /// Accepts any type that can be converted to Alignment, including:
    /// - `Alignment` constants (e.g., `Alignment::TOP_TRAILING`)
    /// - `HorizontalAlignment` (uses center vertical)
    /// - `VerticalAlignment` (uses center horizontal)
    /// - `Align2` for backwards compatibility
    #[inline]
    pub fn alignment(mut self, alignment: impl Into<Alignment>) -> Self {
        self.alignment = alignment.into();
        self
    }
}

impl<C: ViewTuple> View for ZStack<C> {
    type Element = ZStackElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children = self.children.build_all(ctx);
        ZStackElement {
            id: ElementId::new(),
            alignment: self.alignment,
            children,
            retained_removals: RetainedRemovals::default(),
            child_sizes: Vec::new(),
            child_bounds: Vec::new(),
            z_order: Vec::new(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Phase 3 override (ADR-021): same pattern as VStack/HStack —
    /// `any_replaced` or `reordered` lifts to `StructureChanged`,
    /// content-only updates report `ContentChanged`.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let alignment_changed = element.alignment != self.alignment;
        element.alignment = self.alignment;

        let result = self.children.rebuild_all_retaining(
            &mut element.children,
            &element.child_bounds,
            &mut element.retained_removals,
            ctx,
        );

        if alignment_changed || result.changed {
            element.invalidate_layout();
        }

        // `any_replaced` (add/remove/type-mismatch) or `reordered` (keyed
        // sibling slot swap) are both topology mutations that re-path every
        // moved element — see VStack's `rebuild_outcome` for the rationale.
        // For a ZStack a reorder also changes paint/hit z-order, so escalating
        // is doubly correct.
        if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else if alignment_changed || result.changed {
            // Merge the children's outcome (audit G1 step 2): a deep
            // descendant's StructureChanged must not decay here.
            RebuildOutcome::ContentChanged.merge(result.outcome)
        } else {
            RebuildOutcome::NoChange
        }
    }
}

/// Element backing for [`ZStack`].
pub struct ZStackElement {
    id: ElementId,
    alignment: Alignment,
    children: Vec<ElementNode>,
    retained_removals: RetainedRemovals,
    child_sizes: Vec<Size>,
    child_bounds: Vec<Rect>,
    /// Reusable buffer holding child indices sorted by `z_index` ascending.
    /// Rebuilt at the top of every paint/event pass; bounded by child count
    /// and stable so equal z-values preserve declaration order.
    z_order: Vec<usize>,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
}

impl ZStackElement {
    /// Invalidate layout cache, forcing recomputation on next layout pass.
    ///
    /// Call this when children change or layout properties change.
    #[inline]
    pub fn invalidate_layout(&mut self) {
        self.dirty.mark_layout();
    }
}

impl Element for ZStackElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: measure every child under the same constraints (the
        // owner caches each), take the max as our own size, then align each
        // child within the final local box and store its LOCAL Rect in
        // `child_bounds` (read by render + hit-test). The owner now provides the
        // per-node layout cache, so the ZStack keeps no self-cache of its own.
        //
        // Only build a `LifecycleContext` (which clones/constructs a
        // `RuntimeContext`) when there is actually something to prune — the
        // common no-exit-transition path skips it (audit H8; same gate as
        // `StackElement::layout`).
        if !self.retained_removals.is_empty() {
            self.retained_removals
                .prune_completed(&ctx.lifecycle_context());
        }
        self.child_sizes.clear();
        self.child_sizes.reserve(self.children.len());
        self.child_bounds.clear();
        self.child_bounds.reserve(self.children.len());

        if self.children.is_empty() {
            return constraints.constrain(Size::ZERO);
        }

        let mut max_width: f32 = 0.0;
        let mut max_height: f32 = 0.0;

        // layout-v2: measure children under LOOSE constraints (min 0, same
        // max) so each returns its natural size and the ZStack hugs its
        // largest child — then the ZStack's OWN size clamps into the incoming
        // box. Passing the incoming (possibly tight) constraints straight
        // through would force every child to the container size, tripping the
        // owner's `constrain(returned) == returned` invariant for any child
        // smaller than a tight box and collapsing the natural-size hug. A
        // fill-capable child still fills (loose max == incoming max); a fixed
        // child keeps its size and is aligned within the resolved box below.
        let child_constraints = BoxConstraints::loose(constraints.max);
        for child in &mut self.children {
            let child_size = ctx.layout_child(child, child_constraints, true);
            max_width = max_width.max(child_size.width);
            max_height = max_height.max(child_size.height);
            self.child_sizes.push(child_size);
        }

        let size = constraints.constrain(Size::new(max_width, max_height));

        // Position each child within the final LOCAL box (origin at 0,0) using
        // SwiftUI-style alignment guides. `ctx.layout_child` already laid out
        // each child's whole subtree; we only record the local Rects here.
        let local_bounds = Rect::new(Point::ZERO, size);
        for child_size in &self.child_sizes {
            let child_bounds = self.alignment.align_rect(*child_size, local_bounds);
            self.child_bounds.push(child_bounds);
        }

        size
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained_removals.render(ctx);
        // Render children low-z first → high-z last so higher z-index paints on
        // top. Stable sort preserves declaration order on ties, matching CSS
        // and SwiftUI semantics.
        let order = z_sorted_indices(&self.children);
        for &i in &order {
            let child_bounds = self.child_bounds[i];
            ctx.push_transform(Transform2D::from_translation(child_bounds.origin));
            self.children[i].render_culled(ctx, child_bounds.size);
            ctx.pop_transform();
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    // on_mount and on_unmount are handled by Reconciler::mount_tree/unmount_tree
    // which traverse children via children() - no custom implementation needed.

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn set_child_bound(&mut self, index: usize, bounds: Rect) {
        if index >= self.children.len() {
            return;
        }

        if self.child_bounds.len() < self.children.len() {
            self.child_bounds.resize(self.children.len(), Rect::ZERO);
        }

        self.child_bounds[index] = bounds;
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

/// Stable-sort child indices by `z_index` ascending (low z first → painted
/// first → at the bottom). Equal z values keep declaration order.
///
/// Allocates a fresh `Vec<usize>` of size `children.len()`; the caller doesn't
/// have to manage a reusable buffer for the immutable `render` path.
fn z_sorted_indices(children: &[ElementNode]) -> Vec<usize> {
    let mut indices: Vec<usize> = (0..children.len()).collect();
    indices.sort_by_key(|&i| children[i].z_index());
    indices
}

impl Lifecycle for ZStackElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained_removals.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let pruned = self.retained_removals.prune_completed(ctx);
        if pruned {
            self.invalidate_layout();
        }
        pruned
    }
}

impl EventHandler for ZStackElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let is_mouse_moved = matches!(event, InputEvent::MouseMoved { .. });

        // Convert screen coordinates to local once for hit testing
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        // Hit-test order is the reverse of paint order: highest z first, so a
        // floating badge claims the click before content beneath it.
        self.z_order.clear();
        self.z_order.extend(0..self.children.len());
        self.z_order
            .sort_by_key(|&i| std::cmp::Reverse(self.children[i].z_index()));

        // MouseMoved is broadcast so all layered children can clear hover.
        if is_mouse_moved {
            let mut result = EventOutcome::ignored();
            for &i in &self.z_order {
                let child_bounds = self.child_bounds[i];
                let absolute_child_bounds = Rect::new(
                    Point::new(
                        bounds.origin.x + child_bounds.origin.x,
                        bounds.origin.y + child_bounds.origin.y,
                    ),
                    child_bounds.size,
                );
                let child_result = self.children[i].on_event(event, ctx, absolute_child_bounds);
                result = result.or(child_result);
            }
            return result;
        }

        // Route events highest-z first.
        for &i in &self.z_order {
            let child_bounds = self.child_bounds[i];
            let in_bounds = match local_pos {
                Some(pos) => child_bounds.contains(pos),
                None => true,
            };

            if in_bounds {
                let absolute_child_bounds = Rect::new(
                    Point::new(
                        bounds.origin.x + child_bounds.origin.x,
                        bounds.origin.y + child_bounds.origin.y,
                    ),
                    child_bounds.size,
                );
                let result = self.children[i].on_event(event, ctx, absolute_child_bounds);
                if result.is_handled() {
                    return result;
                }
            }
        }

        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::Transaction;
    use crate::component::EventTimestamp;
    use crate::component::primitives::Empty;
    use crate::component::traits::Element;
    use crate::composites::{Button, ButtonElement};
    use crate::environment::Environment;
    use crate::layout::LayoutOwner;
    use crate::style::Color;

    #[test]
    fn test_zstack_new() {
        let stack = ZStack::new((Empty, Empty));
        assert_eq!(stack.alignment, Alignment::CENTER);
    }

    #[test]
    fn test_zstack_alignment() {
        let stack = ZStack::new((Empty,)).alignment(Alignment::TOP_LEADING);
        assert_eq!(stack.alignment, Alignment::TOP_LEADING);
    }

    #[test]
    fn test_zstack_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let stack = ZStack::new((Empty, Empty, Empty));
        let element = stack.build(&mut ctx);

        assert_eq!(element.children.len(), 3);
    }

    #[test]
    fn test_zstack_element_accepts_external_child_bounds() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let stack = ZStack::new((Empty, Empty));
        let mut element = stack.build(&mut ctx);

        Element::set_child_bound(&mut element, 1, Rect::from_xywh(9.0, 7.0, 5.0, 3.0));
        Element::set_child_bound(&mut element, 99, Rect::from_xywh(1.0, 1.0, 1.0, 1.0));

        let bounds = Element::cached_child_bounds(&element);
        assert_eq!(bounds.len(), 2);
        assert_eq!(bounds[0], Rect::ZERO);
        assert_eq!(bounds[1], Rect::from_xywh(9.0, 7.0, 5.0, 3.0));
    }

    #[test]
    fn test_zstack_layout_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let stack = ZStack::new(());
        let mut element = stack.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::ZERO);
    }

    #[test]
    fn test_zstack_layout_uses_max_size() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        // Create a custom view that reports a fixed size
        use crate::component::primitives::RectView;

        let stack = ZStack::new((
            RectView::new().size(50.0, 30.0),
            RectView::new().size(80.0, 20.0),
            RectView::new().size(40.0, 60.0),
        ));
        let mut element = stack.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );

        // Should use max width and max height from children
        assert_eq!(size.width, 80.0);
        assert_eq!(size.height, 60.0);
    }

    #[test]
    fn test_zstack_children_aligned() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        use crate::component::primitives::RectView;

        let stack =
            ZStack::new((RectView::new().size(50.0, 50.0),)).alignment(Alignment::TOP_LEADING);
        let mut element = stack.build(&mut build_ctx);

        // layout-v2: single-pass `layout` positions children itself; read the
        // child Rect from `cached_child_bounds` instead of the removed
        // two-phase `layout_children` + `get_child_bounds`.
        Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        let child_bounds = element.cached_child_bounds()[0];
        // TOP_LEADING alignment should place at (0, 0)
        assert_eq!(child_bounds.origin.x, 0.0);
        assert_eq!(child_bounds.origin.y, 0.0);
    }

    #[test]
    fn test_zstack_mouse_move_outside_top_child_clears_hover() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        use crate::component::primitives::RectView;

        let view = ZStack::new((
            RectView::new().size(120.0, 80.0).fill(Color::BLUE),
            Button::text("Hover"),
        ));
        let mut element = view.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(0.0, 0.0, size.width, size.height);
        // layout-v2: single-pass `layout` already populated `child_bounds`.

        let top_bounds = element.child_bounds[1];
        let inside_x = top_bounds.origin.x + top_bounds.size.width * 0.5;
        let inside_y = top_bounds.origin.y + top_bounds.size.height * 0.5;

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: inside_x,
                y: inside_y,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        {
            let top_button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected top zstack child button");
            assert!(top_button.is_hovered());
        }

        crate::component::AnyElement::on_event(
            &mut element,
            &InputEvent::MouseMoved {
                x: 2.0,
                y: 2.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        {
            let top_button = element.children[1]
                .as_any_mut()
                .downcast_mut::<ButtonElement>()
                .expect("expected top zstack child button");
            assert!(!top_button.is_hovered());
        }
    }

    #[test]
    fn z_sorted_indices_is_stable_for_uniform_zero() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let stack = ZStack::new((Empty, Empty, Empty));
        let element = stack.build(&mut ctx);
        // Without any .z_index modifier, all children stay z=0 and sorting
        // preserves declaration order.
        let order = z_sorted_indices(&element.children);
        assert_eq!(order, vec![0, 1, 2]);
    }

    #[test]
    fn z_sorted_indices_orders_low_to_high_stably() {
        use crate::component::LayoutModifiers;
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        // Declared order: [a (z=0), b (z=10), c (z=0), d (z=-5)]
        // Expected ascending: d(-5), a(0), c(0), b(10) — a before c on tie.
        let stack = ZStack::new((Empty, Empty.z_index(10), Empty, Empty.z_index(-5)));
        let element = stack.build(&mut ctx);
        assert_eq!(z_sorted_indices(&element.children), vec![3, 0, 2, 1]);
    }

    #[test]
    // End-to-end z-order scenario test with a long tracking-view setup
    // plus paint+hit assertions; splitting would fragment one user flow.
    #[allow(clippy::too_many_lines)]
    fn z_index_changes_paint_and_hit_order_in_zstack() {
        use crate::component::LayoutModifiers;
        use std::sync::{Arc, Mutex};

        // Tracking view that pushes its label to a shared log every time it
        // renders or sees a positional event.
        #[derive(Clone)]
        struct TrackerView {
            label: &'static str,
            log: Arc<Mutex<Vec<&'static str>>>,
        }
        struct TrackerElement {
            label: &'static str,
            log: Arc<Mutex<Vec<&'static str>>>,
            dirty: DirtyFlags,
            id: ElementId,
        }
        impl crate::component::traits::View for TrackerView {
            type Element = TrackerElement;
            fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
                TrackerElement {
                    label: self.label,
                    log: self.log.clone(),
                    dirty: DirtyFlags::default(),
                    id: ElementId::new(),
                }
            }
            fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
                element.label = self.label;
                element.log = self.log.clone();
                false
            }
        }
        impl crate::component::traits::Element for TrackerElement {
            fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
                Size::new(40.0, 40.0)
            }
            fn render(&self, _ctx: &mut crate::render::RenderContext, _size: Size) {
                self.log.lock().unwrap().push(self.label);
            }
            fn as_event_handler(&self) -> Option<&dyn crate::component::traits::EventHandler> {
                Some(self)
            }
            fn as_event_handler_mut(
                &mut self,
            ) -> Option<&mut dyn crate::component::traits::EventHandler> {
                Some(self)
            }
            fn children(&self) -> &[ElementNode] {
                &[]
            }
            fn children_mut(&mut self) -> &mut [ElementNode] {
                &mut []
            }
            fn cached_child_bounds(&self) -> &[Rect] {
                &[]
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
        impl crate::component::traits::EventHandler for TrackerElement {
            fn on_event(
                &mut self,
                _event: &InputEvent,
                _ctx: &EventContext,
                _bounds: Rect,
            ) -> EventOutcome {
                self.log.lock().unwrap().push(self.label);
                EventOutcome::handled()
            }
        }

        let render_log = Arc::new(Mutex::new(Vec::new()));
        let stack = ZStack::new((
            TrackerView {
                label: "bottom",
                log: render_log.clone(),
            },
            TrackerView {
                label: "middle",
                log: render_log.clone(),
            }
            .z_index(10),
            TrackerView {
                label: "top",
                log: render_log.clone(),
            },
        ));
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut element = stack.build(&mut build_ctx);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
        // layout-v2: single-pass `layout` positions children itself. Use an
        // EXACT 100x100 proposal so the ZStack is forced to a 100x100 box
        // (it otherwise sizes to its max 40x40 child); the three centered
        // 40x40 trackers then land at (30,30)-(70,70), so the click at
        // (50,50) overlaps all three — reproducing the old explicit
        // `layout_children(0,0,100,100)` positioning.
        let _ = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 100.0)),
            &mut layout_ctx,
        );

        // Render order: lowest z first → highest z last. The middle view has
        // z=10 so it should render after both z=0 siblings (paints on top).
        let mut render_ctx = crate::render::RenderContext::with_capacity(16);
        Element::render(&element, &mut render_ctx, Size::new(100.0, 100.0));
        let log = std::mem::take(&mut *render_log.lock().unwrap());
        assert_eq!(log, vec!["bottom", "top", "middle"]);

        // Hit-test: highest z-index gets the event first. Send a click that
        // overlaps all three (they all sit at the alignment center).
        let click = InputEvent::MouseButton {
            button: crate::input::MouseButton::Left,
            pressed: true,
            x: 50.0,
            y: 50.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        };
        let outcome = crate::component::AnyElement::on_event(
            &mut element,
            &click,
            &EventContext::test_default(),
            Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
        );
        assert!(outcome.is_handled());
        let log = std::mem::take(&mut *render_log.lock().unwrap());
        assert_eq!(log, vec!["middle"]); // middle (z=10) consumes the click
    }
}
