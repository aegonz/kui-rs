//! One-shot automatic focus wrapper.

use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Element, EventContext, EventHandler, EventOutcome, Focusable, InputEvent, Lifecycle, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Process-wide, monotonically increasing count of auto-focus ARM events
/// — every site that sets `AutoFocusElement::pending = true` bumps this.
/// The view host compares the generation against the value it last
/// claimed to decide whether its post-layout `apply_pending_auto_focus`
/// tree walk can be skipped (audit G8): pending auto-focus can only
/// appear through these arm sites (build-with-enabled, disabled→enabled
/// flip, child replace), so an unchanged generation proves the walk
/// would find nothing. Monotonic like the focus-request census — no
/// decrement, no leak on drop; an arm landing mid-frame at worst costs
/// one extra empty walk.
static AUTO_FOCUS_ARM_GENERATION: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);

/// Read the current auto-focus arm generation. See
/// [`AUTO_FOCUS_ARM_GENERATION`].
#[inline]
pub(crate) fn auto_focus_arm_generation() -> u64 {
    AUTO_FOCUS_ARM_GENERATION.load(std::sync::atomic::Ordering::Acquire)
}

#[inline]
fn bump_auto_focus_arm_generation() {
    AUTO_FOCUS_ARM_GENERATION.fetch_add(1, std::sync::atomic::Ordering::Release);
    #[cfg(test)]
    THREAD_AUTO_FOCUS_ARM_GENERATION.with(|generation| generation.set(generation.get() + 1));
}

#[cfg(test)]
thread_local! {
    /// The auto-focus arms made on this thread: the census a test
    /// container gates on once scoped to its thread
    /// (`ViewContainer::scope_focus_censuses_to_thread`), so that no
    /// other test's arm can open its gate.
    static THREAD_AUTO_FOCUS_ARM_GENERATION: std::cell::Cell<u64> =
        const { std::cell::Cell::new(0) };
}

/// Read the calling thread's auto-focus arm generation. See
/// [`THREAD_AUTO_FOCUS_ARM_GENERATION`].
#[cfg(test)]
pub(crate) fn thread_auto_focus_arm_generation() -> u64 {
    THREAD_AUTO_FOCUS_ARM_GENERATION.with(std::cell::Cell::get)
}

/// Record an auto-focus arm made OUTSIDE the [`AutoFocus`] wrapper.
///
/// Covers custom
/// [`Focusable::auto_focus_pending`](crate::component::Focusable::auto_focus_pending)
/// implementations backed by element fields.
///
/// The host's post-layout `apply_pending_auto_focus` scan is
/// census-gated (audit G8): it only walks the tree when this
/// process-wide arm generation moved since the host's last claim.
/// `AutoFocus` bumps it at every internal arm site; every other arm
/// site MUST call this function after setting its pending flag, or the
/// scan provably-skips the frame and the auto-focus never applies.
/// Debug builds verify the contract: a skipped scan that would have
/// found a pending arm panics at the gate.
///
/// Re-exported as `kui::state::notify_auto_focus_armed` next to its
/// programmatic-request twin
/// [`notify_focus_request_armed`](crate::state::notify_focus_request_armed).
pub fn notify_auto_focus_armed() {
    bump_auto_focus_arm_generation();
}

/// A wrapper that focuses the first focusable descendant once when enabled.
#[derive(Clone)]
pub struct AutoFocus<V> {
    child: V,
    enabled: bool,
}

impl<V: View> AutoFocus<V> {
    /// Create a one-shot automatic focus wrapper.
    #[must_use]
    pub fn new(child: V, enabled: bool) -> Self {
        Self { child, enabled }
    }
}

impl<V: View> View for AutoFocus<V> {
    type Element = AutoFocusElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        if self.enabled {
            // Arm event: the host's census-gated post-layout scan must
            // run for this element (audit G8).
            bump_auto_focus_arm_generation();
        }
        AutoFocusElement {
            id: ElementId::new(),
            child: ElementNode::from_view(&self.child, ctx),
            enabled: self.enabled,
            pending: self.enabled,
            child_bounds: Rect::ZERO,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the enabled flip is
    /// content-level; the child's outcome passes through and a child
    /// type switch is structural.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        if !element.enabled && self.enabled {
            element.pending = true;
            bump_auto_focus_arm_generation();
        } else if !self.enabled {
            element.pending = false;
        }
        let enabled_changed = element.enabled != self.enabled;
        element.enabled = self.enabled;

        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.child, element.child.as_mut(), ctx);
        let outcome = if type_matched {
            let own = if enabled_changed {
                RebuildOutcome::ContentChanged
            } else {
                RebuildOutcome::NoChange
            };
            own.merge(child_outcome)
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.child, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            if self.enabled {
                element.pending = true;
                bump_auto_focus_arm_generation();
            }
            RebuildOutcome::StructureChanged
        };

        element.dirty.clear_rebuild();
        outcome
    }
}

/// Element backing for [`AutoFocus`].
pub struct AutoFocusElement {
    id: ElementId,
    child: ElementNode,
    enabled: bool,
    pending: bool,
    child_bounds: Rect,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl Element for AutoFocusElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: the child fills this element. Lay it out under
        // the same constraints (the owner caches it) and store its LOCAL bounds
        // at origin (0, 0).
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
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

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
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

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }
}

impl Focusable for AutoFocusElement {
    fn auto_focus_pending(&self) -> bool {
        self.enabled && self.pending
    }

    fn clear_auto_focus_pending(&mut self) {
        self.pending = false;
    }
}

impl Lifecycle for AutoFocusElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for AutoFocusElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::primitives::Empty;
    use crate::environment::Environment;

    #[test]
    fn build_starts_pending_when_enabled() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let element = AutoFocus::new(Empty, true).build(&mut ctx);

        assert!(Focusable::auto_focus_pending(&element));
    }

    #[test]
    fn rebuild_sets_pending_when_enabled_turns_on() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AutoFocus::new(Empty, false).build(&mut ctx);

        AutoFocus::new(Empty, true).rebuild(&mut element, &mut ctx);

        assert!(Focusable::auto_focus_pending(&element));
    }

    #[test]
    fn clearing_pending_is_one_shot_while_enabled() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut element = AutoFocus::new(Empty, true).build(&mut ctx);

        Focusable::clear_auto_focus_pending(&mut element);
        AutoFocus::new(Empty, true).rebuild(&mut element, &mut ctx);

        assert!(!Focusable::auto_focus_pending(&element));
    }
}
