//! The [`AnyView`] type-erased trait and its blanket impl over [`View`].
//!
//! Reconciler-owned trees and dyn-erased children (e.g. lists, conditionals)
//! interact with views through this trait so they can store heterogeneous
//! view types in the same collection. The blanket impl on every `View`
//! wires up build/rebuild through a one-shot
//! [`ElementNode`](super::super::lifecycle::ElementNode) trampoline.

use std::any::TypeId;

use super::super::context::BuildContext;
use super::super::lifecycle::ElementNode;
use super::{AnyElement, View};

/// Outcome of a [`AnyView::rebuild_any`] call.
///
/// Distinguishes structural changes (which invalidate hit-test indices,
/// dirty-path entries, and other topology-keyed caches) from content-only
/// changes (which invalidate only render output / per-element layout).
///
/// Phase 3 of the sub-ms frame budget plan splits the single
/// `tree_version` counter on `Reconciler` into a strict
/// `structural_version` (bumps only on [`RebuildOutcome::StructureChanged`])
/// and a looser `content_version` (bumps on any non-`NoChange` outcome).
/// The topology-keyed caches (`hit_test`, `dirty_path`) gate on
/// `structural_version`; content-keyed caches gate on `content_version`.
///
/// See ADR-021.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RebuildOutcome {
    /// No change occurred — the element's tree shape AND content are
    /// unchanged from the prior frame. Caches stay hot.
    #[default]
    NoChange,
    /// A field value changed (text content, color, etc.) but the
    /// element tree's shape is unchanged. Topology-keyed caches stay
    /// valid; content-keyed caches invalidate.
    ContentChanged,
    /// An element was added, removed, or replaced by type-mismatch.
    /// Topology-keyed caches invalidate.
    StructureChanged,
}

impl RebuildOutcome {
    /// True if anything changed (was: `rebuild_any() -> bool`).
    #[inline]
    #[must_use]
    pub fn any_change(self) -> bool {
        !matches!(self, Self::NoChange)
    }

    /// True if topology changed (the stricter signal).
    #[inline]
    #[must_use]
    pub fn is_structural(self) -> bool {
        matches!(self, Self::StructureChanged)
    }

    /// Combine two outcomes, taking the strictest of the pair.
    /// `StructureChanged > ContentChanged > NoChange`.
    #[inline]
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        use RebuildOutcome::{ContentChanged, NoChange, StructureChanged};
        match (self, other) {
            (StructureChanged, _) | (_, StructureChanged) => StructureChanged,
            (ContentChanged, _) | (_, ContentChanged) => ContentChanged,
            (NoChange, NoChange) => NoChange,
        }
    }

    /// Conservative mapping from legacy `View::rebuild() -> bool`.
    /// `true → StructureChanged`, `false → NoChange`.
    #[inline]
    #[must_use]
    pub fn from_bool_conservative(changed: bool) -> Self {
        if changed {
            Self::StructureChanged
        } else {
            Self::NoChange
        }
    }
}

/// Type-erased view for heterogeneous containers.
pub trait AnyView: Send + 'static {
    /// Build the element into a framework-owned lifecycle node.
    fn build_any(&self, ctx: &mut BuildContext) -> ElementNode;

    /// Rebuild an existing element if type matches.
    ///
    /// Returns `Some(outcome)` if the rebuild succeeded (types matched),
    /// or `None` if the element type doesn't match this view.
    fn rebuild_any(
        &self,
        element: &mut dyn AnyElement,
        ctx: &mut BuildContext,
    ) -> Option<RebuildOutcome>;

    /// Get the view type ID.
    fn view_type_id(&self) -> TypeId;

    /// Get the expected element type ID.
    fn expected_element_type_id(&self) -> TypeId;

    /// User-supplied [`Key`](crate::component::key::Key) hash attached.
    fn key_hash(&self) -> Option<u64>;
}

impl<V: View> AnyView for V {
    #[inline]
    fn build_any(&self, ctx: &mut BuildContext) -> ElementNode {
        let pending = crate::interaction::ElementId::next_unique();
        let prev_tls = crate::interaction::ElementId::set_pending_for_build(Some(pending));
        let prev_ctx = ctx.current_element_id();
        ctx.set_current_element(Some(pending));
        ctx.reset_slot_counter();
        let element = self.build(ctx);
        ctx.finish_slot_recording();
        ctx.set_current_element(prev_ctx);
        crate::interaction::ElementId::set_pending_for_build(prev_tls);
        ElementNode::new(element)
    }

    fn rebuild_any(
        &self,
        element: &mut dyn AnyElement,
        ctx: &mut BuildContext,
    ) -> Option<RebuildOutcome> {
        if element.element_type_id() == TypeId::of::<<Self as View>::Element>() {
            let concrete = element
                .as_any_mut()
                .downcast_mut::<<Self as View>::Element>()
                .expect("type_id matched but downcast failed");
            Some(self.rebuild_outcome(concrete, ctx))
        } else {
            None
        }
    }

    #[inline]
    fn view_type_id(&self) -> TypeId {
        View::view_type_id(self)
    }

    #[inline]
    fn expected_element_type_id(&self) -> TypeId {
        TypeId::of::<<Self as View>::Element>()
    }

    #[inline]
    fn key_hash(&self) -> Option<u64> {
        View::key_hash(self)
    }
}
