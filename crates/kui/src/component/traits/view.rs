//! The [`View`] trait — lightweight, immutable description of UI.
//!
//! Views are cheap value types that describe what the UI should look like.
//! They are rebuilt every time state changes; the reconciler diffs them
//! against the existing [`Element`](super::Element) tree to decide what to
//! mutate.

use std::any::TypeId;

use super::super::context::BuildContext;
use super::Element;
use super::any_view::RebuildOutcome;

/// A lightweight description of UI.
///
/// Views are cheap, immutable value types that describe what the UI should look like.
/// They are rebuilt every time state changes, and the framework diffs them to
/// determine what actually needs to change.
///
/// # Design Principles
///
/// - **Cheap to create**: Views should be simple structs with minimal allocation
/// - **Immutable**: Views describe UI, they don't mutate state
/// - **Structural identity**: Views are identified by position in the tree
///
/// # Lifecycle
///
/// ```text
/// 1. build()   - Create the backing Element (first render)
/// 2. rebuild() - Update existing Element (subsequent renders)
/// ```
///
/// # Example
///
/// ```ignore
/// struct MyButton {
///     label: String,
///     color: Color,
/// }
///
/// impl View for MyButton {
///     type Element = MyButtonElement;
///
///     fn build(&self, ctx: &mut BuildContext) -> Self::Element {
///         MyButtonElement {
///             label: self.label.clone(),
///             color: self.color,
///             hovered: false,
///         }
///     }
///
///     fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
///         let changed = element.label != self.label || element.color != self.color;
///         element.label = self.label.clone();
///         element.color = self.color;
///         changed
///     }
/// }
/// ```
pub trait View: Send + 'static {
    /// The element type that backs this view.
    type Element: Element;

    /// Create the backing element.
    ///
    /// Called once when the view is first inserted into the tree.
    fn build(&self, ctx: &mut BuildContext) -> Self::Element;

    /// Update an existing element with new view data.
    ///
    /// Called on subsequent renders when this view's position in the tree
    /// matches an existing element.
    ///
    /// Returns `true` if the element changed and needs re-layout/re-render.
    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool;

    /// Rebuild an element and report the *kind* of change that occurred.
    ///
    /// # The delegation contract
    ///
    /// Every implementation classifies its frame's work with three
    /// clauses, applied in order — this is THE norm, not an
    /// optimization:
    ///
    /// 1. **Own-field changes** (text, color, captured config, …) →
    ///    [`RebuildOutcome::ContentChanged`]. The element tree's shape
    ///    is untouched, so topology-keyed caches stay hot.
    /// 2. **Topology mutations** — a child's view type, branch, or
    ///    [`Key`](crate::component::key::Key) switched; the slot count
    ///    changed; children were replaced or reordered →
    ///    [`RebuildOutcome::StructureChanged`].
    /// 3. **Otherwise** merge the child outcomes upward via
    ///    [`RebuildOutcome::merge`] and return the strictest.
    ///    Single-child wrappers get clauses 2–3 in one call from
    ///    [`Reconciler::reconcile_child_outcome`](crate::reconciler::Reconciler::reconcile_child_outcome),
    ///    which also performs the type-mismatch replacement for them.
    ///
    /// Wrapper and container Views MUST override this method with that
    /// rule (the audit G1 sweep did so for every in-tree
    /// wrapper/container). The default calls [`Self::rebuild`] and maps
    /// `false` to `NoChange`. A changed element that is childless both
    /// before and after rebuild reports `ContentChanged`; its intrinsic
    /// size is remeasured through the incremental layout owner. All
    /// other changes conservatively report `StructureChanged`.
    ///
    /// An element with mutable layout traits consumed by its parent
    /// (such as a divider's fill axis or an alignment guide) must
    /// override this classification when those traits change. Retained
    /// child elements must be exposed through [`Element::children`].
    ///
    /// A wrapper that skips the override decays every content tick
    /// that crosses it into a reported structure change: the
    /// reconciler bumps `structural_version` each frame, so the
    /// topology-keyed caches (dirty-path index, spatial/hit-test
    /// index, incremental-relayout owner cache) are torn down and
    /// rebuilt per frame — O(tree) work on every text tick, the exact
    /// regression the audit G1/G8 gates exist to prevent.
    ///
    /// Implementations that override this method should NOT also call
    /// [`Self::rebuild`] — the two are mutually exclusive (the blanket
    /// `<V: View> AnyView for V` impl invokes `rebuild_outcome`, never
    /// `rebuild` directly). The standard idiom for an override is:
    ///
    /// ```ignore
    /// fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
    ///     self.rebuild_outcome(element, ctx).any_change()
    /// }
    /// fn rebuild_outcome(...) -> RebuildOutcome {
    ///     // ... the three-clause classification ...
    /// }
    /// ```
    ///
    /// See ADR-021.
    #[inline]
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let childless_before = element.children().is_empty();
        if !self.rebuild(element, ctx) {
            RebuildOutcome::NoChange
        } else if childless_before && element.children().is_empty() {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::StructureChanged
        }
    }

    /// Get the type ID for this view type.
    ///
    /// Used by the reconciler to determine if a view can update an existing element.
    /// Default implementation returns the concrete type's TypeId.
    #[inline]
    fn view_type_id(&self) -> TypeId {
        TypeId::of::<Self>()
    }

    /// User-supplied [`Key`](crate::component::key::Key) hash attached to
    /// this view, if any. The
    /// [`KeyedView`](crate::component::layout::KeyedView) wrapper produced
    /// by [`ViewExt::key`](crate::component::modifiers::ViewExt::key)
    /// overrides this to return `Some(hash)`; every other view returns
    /// `None`.
    ///
    /// Consumed by child-list reconcilers (notably
    /// [`ViewTuple::rebuild_all_retaining`](crate::component::ViewTuple::rebuild_all_retaining))
    /// so children that carry a key are matched by key across rebuilds
    /// instead of by position.
    #[inline]
    fn key_hash(&self) -> Option<u64> {
        None
    }
}
