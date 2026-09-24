//! `.key(...)` view modifier.
//!
//! Attaches a stable user-supplied [`Key`] to a view so the framework — and
//! tests — can identify the element across rebuilds. Built with the same
//! layout-passthrough pattern as
//! [`AccessibilityModifier`](super::AccessibilityModifier): the wrapper
//! never alters measurement, render, or hit testing — it only records a
//! key hash on its own element which descendants and queries can read.
//!
//! # Where the key is honored
//!
//! Every child-list reconciler in the framework consults the wrapper's
//! `Element::key_hash`:
//!
//! - **`find_by_key`** in `kui-test` walks the element tree and returns
//!   the wrapper's element id. Used by tests to address specific
//!   children in dynamic lists regardless of accessibility metadata.
//! - **`ForEach` / `KeyedListElement`** match items by key for stateful
//!   dynamic lists. Reordering items, inserting in the middle, removing
//!   from the head — all preserve per-item element identity (and the
//!   state stored in those elements) as long as the keys are stable.
//! - **Tuple children of `HStack` / `VStack` / `ZStack`** — the
//!   [`ViewTuple`](crate::component::ViewTuple) reconciler honors the
//!   wrapper's `View::key_hash` too. See the `keyed_tuple_reconcile`
//!   helper in `crate::component::view_tuple` for the algorithm.
//!   Briefly: keyed siblings migrate to the slot that asks for their
//!   key; changing the key forces a remount; `Key::unique()` tears
//!   down on every rebuild.
//!
//! # Use cases
//!
//! - **Stable identity in `ForEach`** for `TextField`s, scrollable rows,
//!   editable cards — anything whose state would be jarring to lose
//!   when an item moves up or down the list. This is the dominant use
//!   of `.key(...)`.
//! - **Same-type sibling swap in a tuple.** Two panes of the same Rust
//!   type whose logical roles can swap (`(editor, preview)` flipping
//!   sides, `(master, detail)` reordering) preserve per-pane state
//!   when keyed. Without keys, positional reconciliation reuses the
//!   wrapper in place and silently lets state migrate to the wrong
//!   logical pane.
//! - **`Key::unique()` to force a fresh subtree.** Useful for form
//!   reset (wrap the form in `.key(Key::unique())` regenerated on
//!   reset), restarting an animation, or unconditionally clearing
//!   internal state. Each rebuild generates a different key, so the
//!   keyed-tuple slow path treats the old element as removed and
//!   builds fresh.
//! - **Test addressing.** Items in a dynamic list often share labels
//!   and roles; `.key(...)` gives the test harness a stable handle.
//!
//! # What `.key(...)` cannot do
//!
//! - **Cross-parent migration.** Dragging an element from one
//!   `VStack`/`ForEach`/`HStack` into another tears the source element
//!   down and builds a fresh one at the destination. Preserving state
//!   across that boundary requires a global element registry — a
//!   `GlobalKey`-style feature and explicitly out of scope.
//! - **Recovering state across `length` changes inside a fixed tuple.**
//!   Tuples are fixed-arity; an `if` returning `(A, B)` vs `(A,)`
//!   routes through the all-replaced fallback and loses state. Use
//!   `ForEach` for length-varying sequences.
//! - **Changing what the wrapped element is.** `.key(...)` does not
//!   affect type matching. If the wrapped view's type changes, the
//!   element is replaced regardless of the key — the key only governs
//!   matching among siblings whose wrappers share the same `KeyedView<V>`
//!   instantiation.
//!
//! The wrapper itself is a pure passthrough — adding `.key(...)` to a
//! view never changes its layout, paint, or accessibility output.

use crate::accessibility::AccessibilityNode;
use crate::component::ElementNode;
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::key::Key;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    Accessible, AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
    View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::LifecycleContext;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// View wrapper produced by
/// [`ViewExt::key`](crate::component::modifiers::ViewExt::key).
///
/// See the module docs for semantics. Cloneable when the wrapped view
/// is cloneable.
#[derive(Debug, Clone)]
pub struct KeyedView<V> {
    content: V,
    key: Key,
}

impl<V: View> KeyedView<V> {
    /// Wrap `content` with the user-supplied [`Key`].
    #[inline]
    pub fn new(content: V, key: impl Into<Key>) -> Self {
        Self {
            content,
            key: key.into(),
        }
    }

    /// Return the key attached to this wrapper.
    #[inline]
    #[must_use]
    pub fn key(&self) -> &Key {
        &self.key
    }

    /// Chain-friendly inherent method that shadows
    /// [`crate::component::modifiers::ViewExt::key`] on
    /// [`KeyedView`] so `.key(a).key(b)` replaces the key instead of
    /// double-wrapping.
    #[inline]
    #[must_use]
    pub fn key_replace(mut self, key: impl Into<Key>) -> Self {
        self.key = key.into();
        self
    }
}

impl<V: View> View for KeyedView<V> {
    type Element = KeyedViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        KeyedViewElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            key_hash: self.key.hash_to_u64(),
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
        let new_hash = self.key.hash_to_u64();
        let key_changed = element.key_hash != new_hash;
        element.key_hash = new_hash;
        let child_outcome = Reconciler::reconcile_child_outcome(
            &self.content,
            &mut element.child,
            element.child_bounds,
            &mut element.retained,
            ctx,
        );
        let own = if key_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        element.dirty.clear_rebuild();
        own.merge(child_outcome)
    }

    #[inline]
    fn key_hash(&self) -> Option<u64> {
        Some(self.key.hash_to_u64())
    }
}

/// Element backing [`KeyedView`].
pub struct KeyedViewElement {
    id: ElementId,
    child: ElementNode,
    child_bounds: Rect,
    key_hash: u64,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl KeyedViewElement {
    /// Stored key hash for the wrapper. Always `Some` once the wrapper
    /// is built; the type returns `u64` rather than `Option<u64>`
    /// because the wrapper unconditionally carries a key.
    #[inline]
    #[must_use]
    pub fn key_hash_value(&self) -> u64 {
        self.key_hash
    }
}

impl Element for KeyedViewElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Pure passthrough: lay the child out under the same constraints (the
        // owner caches it), record its LOCAL bounds at the origin (folded in
        // from the old `layout_children`), and return the child's size.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        self.child_bounds = Rect::new(Point::ZERO, child_size);
        constraints.constrain(child_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render(ctx, size);
    }

    fn min_intrinsic_width(&self, height: f32) -> f32 {
        self.child.min_intrinsic_width(height)
    }

    fn max_intrinsic_width(&self, height: f32) -> f32 {
        self.child.max_intrinsic_width(height)
    }

    fn min_intrinsic_height(&self, width: f32) -> f32 {
        self.child.min_intrinsic_height(width)
    }

    fn max_intrinsic_height(&self, width: f32) -> f32 {
        self.child.max_intrinsic_height(width)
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

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn key_hash(&self) -> Option<u64> {
        Some(self.key_hash)
    }
}

impl Accessible for KeyedViewElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        // The wrapper is intentionally invisible to accessibility: it
        // does not introduce a Generic node above the child.
        None
    }
}

impl EventHandler for KeyedViewElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        self.child.on_event(event, ctx, bounds)
    }
}

impl Lifecycle for KeyedViewElement {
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
    use crate::component::traits::AnyElement;
    use crate::environment::Environment;

    struct IntrinsicView;

    struct IntrinsicElement {
        id: ElementId,
    }

    impl View for IntrinsicView {
        type Element = IntrinsicElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            IntrinsicElement {
                id: ElementId::new(),
            }
        }

        fn rebuild(&self, _element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            false
        }
    }

    impl Element for IntrinsicElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            constraints.constrain(Size::new(17.0, 19.0))
        }

        fn min_intrinsic_width(&self, _height: f32) -> f32 {
            11.0
        }

        fn max_intrinsic_width(&self, _height: f32) -> f32 {
            17.0
        }

        fn min_intrinsic_height(&self, _width: f32) -> f32 {
            13.0
        }

        fn max_intrinsic_height(&self, _width: f32) -> f32 {
            19.0
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn element_id(&self) -> ElementId {
            self.id
        }
    }

    #[test]
    fn keyed_element_reports_its_key_hash() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = KeyedView::new(Empty, "row-1").build(&mut ctx);
        let h = Key::Static("row-1").hash_to_u64();
        assert_eq!(Element::key_hash(&element), Some(h));
        assert_eq!(AnyElement::key_hash(&element), Some(h));
    }

    #[test]
    fn keyed_view_emits_no_accessibility_node() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = KeyedView::new(Empty, Key::Int(42)).build(&mut ctx);
        assert!(<KeyedViewElement as Accessible>::accessibility(&element).is_none());
    }

    #[test]
    fn rebuild_updates_key_hash_on_change() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view_a = KeyedView::new(Empty, "a");
        let mut element = view_a.build(&mut ctx);
        let h_a = Key::Static("a").hash_to_u64();
        assert_eq!(element.key_hash_value(), h_a);

        let view_b = KeyedView::new(Empty, "b");
        let changed = view_b.rebuild(&mut element, &mut ctx);
        let h_b = Key::Static("b").hash_to_u64();
        assert_eq!(element.key_hash_value(), h_b);
        assert!(changed, "rebuild must signal change when key flips");
    }

    #[test]
    fn key_replace_swaps_the_stored_key() {
        let v = KeyedView::new(Empty, "first").key_replace(Key::Int(7));
        assert_eq!(v.key(), &Key::Int(7));
    }

    #[test]
    fn key_attribute_does_not_intrude_on_layout() {
        // Building a Keyed wrapper around Empty must not change the
        // child's basic role: the wrapper has exactly one child element.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let element = KeyedView::new(Empty, "x").build(&mut ctx);
        assert_eq!(Element::children(&element).len(), 1);
    }

    #[test]
    fn key_attribute_forwards_the_complete_intrinsic_contract() {
        let env = Environment::new();
        let harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = harness.build_context(&env);
        let element = KeyedView::new(IntrinsicView, "intrinsic").build(&mut ctx);

        assert_eq!(Element::min_intrinsic_width(&element, 100.0), 11.0);
        assert_eq!(Element::max_intrinsic_width(&element, 100.0), 17.0);
        assert_eq!(Element::min_intrinsic_height(&element, 100.0), 13.0);
        assert_eq!(Element::max_intrinsic_height(&element, 100.0), 19.0);
    }
}
