//! [`ViewThatFits`] fit-switching multi-branch layout.

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::lifecycle::ElementNode;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    CommandProvider, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
    OverlayProvider, View,
};
use crate::component::view_tuple::ViewTuple;
use crate::input::CommandBinding;
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::overlay::OverlayRequest;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

use super::shared::collect_overlay_requests_recursive;

/// Pick the first child that fits the current layout proposal.
#[derive(Clone, Debug)]
pub struct ViewThatFits<C> {
    children: C,
}

impl<C: ViewTuple> ViewThatFits<C> {
    /// Create a fit-switching layout.
    #[inline]
    pub const fn new(children: C) -> Self {
        Self { children }
    }
}

impl<C: ViewTuple> View for ViewThatFits<C> {
    type Element = ViewThatFitsElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let children = self.children.build_all(ctx);
        let count = children.len();
        ViewThatFitsElement {
            id: ElementId::new(),
            children,
            active_index: 0,
            child_sizes: vec![Size::ZERO; count],
            child_bounds: vec![Rect::ZERO; count],
            retained: RetainedRemovals::default(),
            mount_ctx: None,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Container delegation (audit G1 step 3): same lift as the stacks —
    /// own replace/reorder escalates, otherwise the merged child outcome
    /// decides.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let result = self.children.rebuild_all_retaining(
            &mut element.children,
            &element.child_bounds,
            &mut element.retained,
            ctx,
        );
        if result.any_replaced {
            let count = element.children.len();
            element.child_sizes.resize(count, Size::ZERO);
            element.child_bounds.resize(count, Rect::ZERO);
            element.active_index = element.active_index.min(count.saturating_sub(1));
        }
        let outcome = if result.any_replaced || result.reordered {
            RebuildOutcome::StructureChanged
        } else {
            result.outcome
        };
        if outcome.any_change() {
            element.dirty.mark_layout();
        }
        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing [`ViewThatFits`].
pub struct ViewThatFitsElement {
    id: ElementId,
    children: Vec<ElementNode>,
    active_index: usize,
    child_sizes: Vec<Size>,
    child_bounds: Vec<Rect>,
    retained: RetainedRemovals,
    /// Retained while this element is live so a candidate selected during
    /// layout can be mounted before it becomes the exposed branch. The normal
    /// reconciler walk sees only `active_index`; layout is the operation that
    /// can switch that index after the walk has already completed.
    mount_ctx: Option<MountContext>,
    dirty: DirtyFlags,
}

impl Element for ViewThatFitsElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        if self.children.is_empty() {
            return constraints.constrain(Size::ZERO);
        }

        // Bounded maxima (already `f32::INFINITY` on an unbounded axis), so the
        // `<= max + ε` fit test below matches the old `max_value().unwrap_or(∞)`.
        let max_width = constraints.max.width;
        let max_height = constraints.max.height;
        self.child_sizes.fill(Size::ZERO);
        self.child_bounds.fill(Rect::ZERO);

        // Probe each branch UNCONSTRAINED to learn its natural size; pick the
        // first that fits, else the last branch.
        let last = self.children.len() - 1;
        let previous_active = self.active_index.min(last);
        self.active_index = last;
        for (index, child) in self.children.iter_mut().enumerate() {
            let size = ctx.layout_child(child, BoxConstraints::unbounded(), true);
            self.child_sizes[index] = size;
            if size.width <= max_width + 0.001 && size.height <= max_height + 0.001 {
                self.active_index = index;
                break;
            }
        }
        // layout-v2: lay the chosen branch out under LOOSE constraints
        // (min 0, same max) so it keeps the natural/declared size that made it
        // "fit" — a 200-wide candidate selected for a 300-wide proposal must
        // stay 200, not stretch to fill. Passing the incoming (tight) constraint
        // straight through would force the branch to the full proposal box.
        // `ViewThatFits` then hugs the branch via `constrain`.
        let active = self.active_index;
        if active != previous_active
            && let Some(mount_ctx) = self.mount_ctx.as_mut()
        {
            Reconciler::mount_tree(self.children[active].as_mut(), mount_ctx);
        }
        let child_constraints = BoxConstraints::loose(constraints.max);
        let size = ctx.layout_child(&mut self.children[active], child_constraints, true);
        self.child_sizes[active] = size;
        self.child_bounds[active] = Rect::new(Point::ZERO, size);
        constraints.constrain(size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.children[self.active_index].render(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn as_command_provider(&self) -> Option<&dyn CommandProvider> {
        Some(self)
    }

    fn as_command_provider_mut(&mut self) -> Option<&mut dyn CommandProvider> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    /// Only expose the **active** branch. See the matching note on
    /// `ResponsiveSwitchElement::children` — eager-built sibling branches
    /// must not leak into focus walks, hit-tests, or accessibility.
    fn children(&self) -> &[ElementNode] {
        if self.children.is_empty() {
            return &self.children;
        }
        let active = self.active_index.min(self.children.len() - 1);
        std::slice::from_ref(&self.children[active])
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        if self.children.is_empty() {
            return &mut self.children;
        }
        let active = self.active_index.min(self.children.len() - 1);
        std::slice::from_mut(&mut self.children[active])
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        if self.child_bounds.is_empty() {
            return &self.child_bounds;
        }
        let active = self.active_index.min(self.child_bounds.len() - 1);
        std::slice::from_ref(&self.child_bounds[active])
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

impl OverlayProvider for ViewThatFitsElement {
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        collect_overlay_requests_recursive(self.children[self.active_index].as_ref(), requests);
    }

    fn allows_overlay_descendant_collection(&self) -> bool {
        false
    }
}

impl CommandProvider for ViewThatFitsElement {
    fn collect_keyboard_commands(&self, commands: &mut Vec<CommandBinding>) {
        self.children[self.active_index].collect_keyboard_commands(commands);
    }
}

impl Lifecycle for ViewThatFitsElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        let mut retained = ctx.clone();
        retained.set_current_element_id(None);
        self.mount_ctx = Some(retained);
    }

    fn on_unmount(&mut self, ctx: &LifecycleContext) {
        self.mount_ctx = None;

        // `children_mut()` intentionally exposes only the active candidate,
        // which the reconciler unmount walk has already visited before this
        // hook. Candidates that were active during an earlier layout are now
        // hidden from that walk and require the same state-aware deep teardown.
        if !self.children.is_empty() {
            let active = self.active_index.min(self.children.len() - 1);
            for (index, child) in self.children.iter_mut().enumerate() {
                if index != active {
                    Reconciler::unmount_tree_with_cleanup(
                        child.as_mut(),
                        ctx.state_storage(),
                        ctx.runtime(),
                    );
                }
            }
        }
        self.retained.unmount_all();
    }
}

impl EventHandler for ViewThatFitsElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.children[self.active_index].on_event(event, ctx, bounds)
    }
}
