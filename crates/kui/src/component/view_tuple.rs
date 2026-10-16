//! ViewTuple trait and implementations for composing multiple views.
//!
//! This module provides the [`ViewTuple`] trait which allows treating
//! tuples of views as a single unit. This is used by layout containers
//! like VStack, HStack, and ZStack to accept multiple children.
//!
//! # Reconciliation model
//!
//! Tuple children are reconciled by two paths chosen at runtime:
//!
//! 1. **Positional fast path** (the default for most call sites). For a
//!    tuple of arity *N* the `impl_view_tuple!` macro expands to *N*
//!    unrolled calls to
//!    [`Reconciler::reconcile_any`](crate::reconciler::Reconciler::reconcile_any),
//!    one per slot. No allocations, no hashing, no dyn dispatch beyond
//!    what the reconciler itself performs. This is what runs when the
//!    tuple has no [`.key(...)`](crate::component::modifiers::ViewExt::key)
//!    children on either side of the rebuild.
//!
//! 2. **Keyed slow path** ([`keyed_tuple_reconcile`]). Entered as soon
//!    as **any** child on the new side or any element on the old side
//!    carries a [`Key`](crate::component::Key). Matches keyed children
//!    by their key hash (so an element follows its key across sibling
//!    positions), and matches unkeyed children positionally inside the
//!    leftover pool. See that function's docs for the full algorithm.
//!
//! The two paths produce identical observable behavior for unkeyed
//! tuples; the gate is a runtime check (one virtual `key_hash()` call
//! per element, plus a single linear pass over a stack-allocated
//! `[Option<u64>; N]`), so the per-rebuild overhead for unkeyed code
//! is on the order of tens of nanoseconds.
//!
//! # When keyed reconciliation in tuples matters
//!
//! The interesting case is **same Rust type at multiple tuple slots
//! whose logical identities can rearrange between rebuilds.** Examples:
//!
//! ```text
//! // Swappable side-by-side panes (same wrapper type at both slots).
//! HStack(if editor_left {
//!     (EditorPane::new(state).key("editor"),
//!      PreviewPane::new(state).key("preview"))
//! } else {
//!     (PreviewPane::new(state).key("preview"),
//!      EditorPane::new(state).key("editor"))
//! })
//! ```
//!
//! Without keyed reconciliation, positional matching would reuse the
//! wrapper at slot 0 and overwrite its inner state with the new sibling
//! — caret position, scroll offset, in-flight animation, anything
//! stored in the wrapped element's local state would silently jump to
//! the wrong logical pane. With keys, each element follows its key to
//! its new slot and its state stays consistent with what it represents.
//!
//! Other patterns this catches:
//!
//! - **Z-order swap in a `ZStack`** when both layers share a type
//!   (e.g. two `Popover` overlays whose priority can flip).
//! - **Master/detail reorder** when the master and detail are the same
//!   pane type and the user toggles which side leads.
//! - **`Key::unique()` on a tuple child** for "tear this subtree down
//!   on every rebuild" semantics (form-reset, animation restart). The
//!   wrapper sees a different key every time, the slow path treats it
//!   as a removed element and a fresh insertion.
//!
//! # When *not* to use tuple keys
//!
//! Tuples are fixed-arity. Any of these cases should go through
//! [`ForEach`](crate::component::data::ForEach) instead:
//!
//! - Lists whose length varies at runtime (insert / remove / reorder).
//! - Drag-and-drop reordering within a list (`ForEach` already
//!   preserves state per key via its shared `KeyedListElement` backend).
//!
//! And these tuple cases do **not** require keyed reconciliation —
//! positional matching is already correct:
//!
//! - Different Rust types at each slot (`(Header, Body, Footer)`).
//!   Type mismatch already replaces the wrong slot.
//! - Same type at one slot whose content varies (a single
//!   `TextField` whose contents change). Positional reuse plus the
//!   element's own dirty tracking is enough.
//!
//! Cross-parent reparenting (e.g. dragging a card from one column's
//! `VStack` into another column's `VStack` while preserving state)
//! requires a global element registry — that is a `GlobalKey`-style
//! feature and is **out of scope** for this module. The boundary
//! `keyed_tuple_reconcile` enforces is *the parent's child list*.
//!
//! # Length mismatch
//!
//! Tuples cannot grow or shrink, but a single arm of an `if`/`else`
//! returning different tuple types (e.g. `(A,)` vs `(A, B)`) routes
//! through the all-replaced fallback. Both paths converge on the same
//! drain-and-rebuild behavior in that case, so length-mismatch never
//! enters the keyed slow path.

use crate::component::ElementNode;
use crate::reconciler::Reconciler;
use rustc_hash::FxHashMap;

use super::context::BuildContext;
use super::retained::RetainedRemovals;
use super::traits::{AnyView, RebuildOutcome, View};
use crate::layout::Rect;

/// Result of a `rebuild_all()` operation.
///
/// This struct provides detailed information about what happened during
/// the rebuild, allowing containers to make informed decisions about
/// mounting and layout invalidation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RebuildResult {
    /// True if any child changed (was rebuilt or replaced).
    pub changed: bool,
    /// True if any child was replaced (type mismatch or length change).
    /// When true, container must set `needs_mount = true`.
    pub any_replaced: bool,
    /// True if the child slot *order* changed under this parent — a keyed
    /// sibling reorder that reused the same elements at new child indices
    /// (`changed = true`, `any_replaced = false`). Distinct from
    /// `any_replaced`: nothing was added, removed, or replaced, but every
    /// moved element now sits at a new path, so the topology-keyed
    /// hit-test / dirty-path caches must be rebuilt. Stacks lift
    /// `any_replaced || reordered` to `RebuildOutcome::StructureChanged`,
    /// while a pure content update (`reordered = false`) stays
    /// `ContentChanged` (ADR-021). Only the keyed-tuple slow path sets
    /// this; positional reconcile reuses each slot in place and so never
    /// reorders.
    pub reordered: bool,
    /// Strictest [`RebuildOutcome`] across the whole child reconcile
    /// (audit G1 step 2): the per-child outcomes from
    /// [`Reconciler::reconcile_any_with_outcome`] merged with this
    /// level's own replacements / removals / reorders. Containers MUST
    /// fold this into their `rebuild_outcome` (merge, not overwrite) —
    /// a `StructureChanged` reported by a deep descendant otherwise
    /// decays to `ContentChanged` at the first ancestor that flattened
    /// the child signal to a bool, leaving `structural_version` pinned
    /// while the topology-keyed hit-test / dirty-path caches hold paths
    /// the mutation just invalidated.
    pub outcome: RebuildOutcome,
}

impl RebuildResult {
    /// Create a result indicating no changes.
    #[inline]
    pub const fn unchanged() -> Self {
        Self {
            changed: false,
            any_replaced: false,
            reordered: false,
            outcome: RebuildOutcome::NoChange,
        }
    }

    /// Create a result indicating all children were replaced.
    #[inline]
    pub const fn all_replaced() -> Self {
        Self {
            changed: true,
            any_replaced: true,
            reordered: false,
            outcome: RebuildOutcome::StructureChanged,
        }
    }
}

/// A tuple of views that can be converted to a vector of boxed elements.
///
/// This trait is implemented for tuples of up to 12 views, allowing
/// layout containers to accept multiple children.
///
/// Tuple children are positional. Removing or reordering stateful children can
/// reuse an element at the same position for a different logical child. Use
/// [`ForEach`](crate::component::data::ForEach) for stateful dynamic lists.
///
/// # Example
///
/// ```ignore
/// fn view(&self) -> impl View {
///     VStack::new((
///         Text::new("Hello"),
///         Text::new("World"),
///         Button::text("Click me"),
///     ))
/// }
/// ```
pub trait ViewTuple: Send + 'static {
    /// Build all views in the tuple into a vector of boxed elements.
    fn build_all(&self, ctx: &mut BuildContext) -> Vec<ElementNode>;

    /// Rebuild existing elements in place.
    ///
    /// This method attempts to update existing elements rather than creating new ones,
    /// which is more efficient for the common case where view types don't change.
    ///
    /// # Returns
    ///
    /// - `changed`: true if any child was rebuilt or replaced
    /// - `any_replaced`: true if any child was replaced (requires mount pass)
    ///
    /// # Behavior
    ///
    /// - If `elements.len() == self.len()`, attempt in-place rebuilds.
    /// - If lengths differ, unmount old children and replace with `build_all()`.
    /// - Elements are assumed to be in positional order.
    ///
    /// Unmounting is done via the reconciler's crate-owned lifecycle traversal.
    fn rebuild_all(
        &self,
        elements: &mut Vec<ElementNode>,
        ctx: &mut BuildContext,
    ) -> RebuildResult {
        let mut retained = RetainedRemovals::default();
        self.rebuild_all_retaining(elements, &[], &mut retained, ctx)
    }

    /// Rebuild existing elements while retaining transition-capable removals
    /// in the caller-owned retained-removal store.
    fn rebuild_all_retaining(
        &self,
        elements: &mut Vec<ElementNode>,
        previous_bounds: &[Rect],
        retained: &mut RetainedRemovals,
        ctx: &mut BuildContext,
    ) -> RebuildResult;

    /// Get the number of views in the tuple.
    fn len(&self) -> usize;

    /// Check if the tuple is empty.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Reconcile a child list (same length on both sides) when at least
/// one slot carries a user-supplied [`Key`](crate::component::Key).
///
/// Only invoked from the `ViewTuple::rebuild_all_retaining` macro and
/// the `(V,)` / `Vec<Box<dyn AnyView>>` impls, and only when their
/// per-impl gate detects a key on either side of the rebuild. The
/// unkeyed-stable case never enters this function.
///
/// # Algorithm
///
/// Two-pool reconciliation, modeled on `KeyedListElement::reconcile_views`
/// (the `ForEach` backend in `crate::component::data::keyed_list`) but
/// adapted so unkeyed slots in a mixed tuple still match positionally:
///
/// 1. **Snapshot** the old key sequence (`Vec<Option<u64>>`) before
///    draining `elements`. Used at the end to detect pure reorders —
///    cases where the slot-by-slot key sequence differs but no view's
///    content changed. The container still needs `changed = true` in
///    that case so it can invalidate its layout.
/// 2. **Drain `elements`** into two pools:
///    - `keyed_old: FxHashMap<u64, (ElementNode, Rect)>` — keyed
///      children, indexed by their `Element::key_hash()`. Stores their
///      previous bounds so retained-removal animations can start from
///      the right rectangle.
///    - `unkeyed_old: Vec<Option<(ElementNode, Rect)>>` — unkeyed
///      children, in their drained order. `Option` is used so the
///      cursor walk in step 3 can `take()` slots in place and skip
///      `None` holes (a tuple with no unkeyed slots simply leaves this
///      empty).
/// 3. **Walk `new_views` in order.** For each slot:
///    - `Some(k)` → `keyed_old.remove(&k)`. If present, the matched
///      element is the candidate for reuse; if absent, the slot needs
///      a fresh element.
///    - `None` → take the next still-`Some` entry from `unkeyed_old`
///      by advancing a cursor. This preserves the relative ordering of
///      unkeyed slots while letting keyed slots float past them.
///    - **Reuse** runs
///      [`Reconciler::reconcile_any`](crate::reconciler::Reconciler::reconcile_any).
///      A type match means the element survives; a type mismatch
///      hands the old element to
///      [`RetainedRemovals::retain_or_unmount`](crate::component::retained::RetainedRemovals::retain_or_unmount)
///      (which either schedules a leave transition or unmounts
///      immediately) and builds the new view fresh.
///    - **No candidate** means the new view builds a fresh element.
/// 4. **Drain leftovers.** Any keyed elements still in `keyed_old`
///    (their key disappeared from the new side) and any still-`Some`
///    entries in `unkeyed_old` (the new side had more keyed slots than
///    old) are handed to `retain_or_unmount`.
/// 5. **Reorder detection.** If nothing was rebuilt or replaced but
///    the slot-by-slot key sequence changed (`old_keys != new_keys`
///    pointwise), set `changed = true` so containers see a layout
///    invalidation signal.
///
/// # Worked example
///
/// Starting tuple `(.key("a") A, .key("b") A, A)` rebuilt as
/// `(.key("b") A, A, .key("a") A)` (a 3-slot reorder where the trailing
/// unkeyed slot stays put and the two keyed slots swap to slots 0 and
/// 2, with the unkeyed slot 1 in the middle):
///
/// ```text
/// old elements:  [a→E0, b→E1, none→E2]
/// new_keys:      [Some("b"), None, Some("a")]
///
/// drain:
///   keyed_old   = { a: (E0, b0), b: (E1, b1) }
///   unkeyed_old = [Some((E2, b2))]
///
/// loop:
///   slot 0  new_keys[0] = Some("b")  → keyed_old.remove("b") → (E1, b1)  reuse
///   slot 1  new_keys[1] = None       → cursor 0 → (E2, b2)               reuse
///   slot 2  new_keys[2] = Some("a")  → keyed_old.remove("a") → (E0, b0)  reuse
///
/// leftovers: keyed_old empty, unkeyed_old all consumed
/// reorder check: old_keys [Some(a), Some(b), None]
///                new_keys [Some(b), None,    Some(a)]  → changed = true
///
/// result: elements = [E1, E2, E0]
///         changed = true, any_replaced = false
/// ```
///
/// Element ids E0, E1, E2 follow their keys (or, for E2, its position
/// among unkeyed slots), so any state owned by those elements —
/// `TextField` caret, scroll offset, in-flight animation, focus state
/// — moves with the element rather than staying tied to a slot index.
///
/// # Complexity
///
/// O(*n*) over the tuple length, plus one hash-map insert and one
/// lookup per keyed slot. The hash table allocation can be elided by
/// `FxHashMap`'s small-capacity behavior in many cases, but the worst
/// case is a single heap allocation for the map and one for the
/// rebuilt `Vec<ElementNode>`. For *n* ≤ 12 (the macro-generated tuple
/// arities) the runtime is dominated by the per-slot
/// `Reconciler::reconcile_any` call, exactly like the positional fast
/// path.
///
/// # Why two pools?
///
/// Pure key-only matching (the `KeyedListElement` shape) requires
/// every child to have a key — `ForEach` enforces this. Tuples make no
/// such guarantee: a developer can attach `.key(...)` to one slot and
/// leave the others untouched. Tracking those unkeyed slots in a
/// positional pool preserves the principle that **adding a key to one
/// child should not destabilize its unkeyed siblings.**
///
/// Concretely, in `(.key("a") A, A)` → `(.key("b") A, A)`:
/// - keyed_old has `a`, the new side asks for `b` → `a` is unmounted,
///   slot 0 builds fresh.
/// - The unkeyed slot 1 element is taken from `unkeyed_old` by cursor
///   and reused in place. Its state survives.
///
/// Without the unkeyed pool, the same operation would have to either
/// drop the unkeyed child or carry a fragile parallel-positional
/// fallback.
///
/// # Edge cases
///
/// - **Duplicate keys in a tuple.** `FxHashMap::insert` overwrites
///   silently, matching `KeyedListElement`'s policy. The first
///   occurrence in drain order is retained; later duplicates trigger
///   `retain_or_unmount` of the overwritten old element. Users should
///   treat duplicate keys among siblings as a bug.
/// - **More keyed slots than the new side asks for.** Old keyed
///   elements with no matching new key fall through to step 4 and are
///   retained-or-unmounted.
/// - **More keyed slots on the new side than the old.** Unmatched new
///   keys build fresh and set `any_replaced = true`.
/// - **Mix of keyed and unkeyed where positions exchange.**
///   `(.key("a") A, A)` → `(A, .key("a") A)`: the unkeyed pool yields
///   the old slot-1 element for the new slot 0; the keyed map yields
///   the old slot-0 element for the new slot 1. Both elements survive
///   with their state intact.
///
/// # Cross-parent identity
///
/// `keyed_tuple_reconcile` only reasons about siblings under a single
/// parent. Migrating an element from one parent's tuple to another's
/// (e.g. drag-and-drop between columns) requires a global element
/// registry — that is a `GlobalKey`-style feature and is out of scope
/// here. The element under the source parent is unmounted; the target
/// parent builds a fresh element.
pub(crate) fn keyed_tuple_reconcile(
    new_views: &[&dyn AnyView],
    new_keys: &[Option<u64>],
    elements: &mut Vec<ElementNode>,
    previous_bounds: &[Rect],
    retained: &mut RetainedRemovals,
    ctx: &mut BuildContext,
) -> RebuildResult {
    debug_assert_eq!(new_views.len(), new_keys.len());
    debug_assert_eq!(new_views.len(), elements.len());

    let old_keys: Vec<Option<u64>> = elements.iter().map(|e| e.as_ref().key_hash()).collect();

    let mut keyed_old: FxHashMap<u64, (ElementNode, Rect)> = FxHashMap::default();
    let mut unkeyed_old: Vec<Option<(ElementNode, Rect)>> = Vec::new();

    for (index, child) in elements.drain(..).enumerate() {
        let bounds = previous_bounds.get(index).copied().unwrap_or(Rect::ZERO);
        match child.as_ref().key_hash() {
            Some(k) => {
                keyed_old.insert(k, (child, bounds));
            }
            None => {
                unkeyed_old.push(Some((child, bounds)));
            }
        }
    }

    let mut new_children: Vec<ElementNode> = Vec::with_capacity(new_views.len());
    let mut unkeyed_cursor = 0_usize;
    let mut any_changed = false;
    let mut any_replaced = false;
    // Merged child outcomes (audit G1 step 2): replacements / removals
    // at this level merge StructureChanged; reused children merge
    // whatever their own reconcile reported, so a deep descendant's
    // StructureChanged survives to the container.
    let mut outcome = RebuildOutcome::NoChange;

    for (idx, view) in new_views.iter().enumerate() {
        let reused = match new_keys[idx] {
            Some(k) => keyed_old.remove(&k),
            None => loop {
                if unkeyed_cursor >= unkeyed_old.len() {
                    break None;
                }
                let slot = unkeyed_old[unkeyed_cursor].take();
                unkeyed_cursor += 1;
                if slot.is_some() {
                    break slot;
                }
            },
        };

        if let Some((mut elem, old_bounds)) = reused {
            let (child_outcome, type_matched) =
                Reconciler::reconcile_any_with_outcome(*view, elem.as_mut(), ctx);
            if type_matched {
                any_changed |= child_outcome.any_change();
                outcome = outcome.merge(child_outcome);
                new_children.push(elem);
            } else {
                retained.retain_or_unmount(
                    elem,
                    old_bounds,
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
                new_children.push(Reconciler::build_settled(*view, ctx));
                any_changed = true;
                any_replaced = true;
                outcome = RebuildOutcome::StructureChanged;
            }
        } else {
            new_children.push(Reconciler::build_settled(*view, ctx));
            any_changed = true;
            any_replaced = true;
            outcome = RebuildOutcome::StructureChanged;
        }
    }

    for (_, (elem, bounds)) in keyed_old.drain() {
        retained.retain_or_unmount(elem, bounds, ctx.transaction(), &ctx.lifecycle_context());
        any_changed = true;
        outcome = RebuildOutcome::StructureChanged;
    }
    for (elem, bounds) in unkeyed_old.into_iter().flatten() {
        retained.retain_or_unmount(elem, bounds, ctx.transaction(), &ctx.lifecycle_context());
        any_changed = true;
        outcome = RebuildOutcome::StructureChanged;
    }

    // A pure reorder — same elements, reused at new slot indices — leaves
    // `any_changed`/`any_replaced` untouched above, yet every moved element
    // now sits at a new child index. That is a topology change the stacks
    // must lift to `StructureChanged` so the topology-keyed hit-test /
    // dirty-path caches rebuild fresh paths. Detect it from the positional
    // key sequence and surface it as `reordered`, computed independently of
    // `any_changed` (a reorder can coincide with content edits). This
    // mirrors the reorder escalation in `KeyedListElement::reconcile_views`.
    let reordered = old_keys
        .iter()
        .zip(new_keys.iter())
        .any(|(old, new)| old != new);
    if reordered {
        any_changed = true;
        outcome = RebuildOutcome::StructureChanged;
    }

    *elements = new_children;
    RebuildResult {
        changed: any_changed,
        any_replaced,
        reordered,
        outcome,
    }
}

/// Settle the children a tuple built again because its child count changed.
/// See [`Reconciler::settle_built_tree`].
fn settle_built(elements: &mut [ElementNode]) {
    for element in elements {
        Reconciler::settle_built_tree(element.as_mut());
    }
}

// Implementation for empty tuple
impl ViewTuple for () {
    #[inline]
    fn build_all(&self, _ctx: &mut BuildContext) -> Vec<ElementNode> {
        Vec::new()
    }

    fn rebuild_all_retaining(
        &self,
        elements: &mut Vec<ElementNode>,
        previous_bounds: &[Rect],
        retained: &mut RetainedRemovals,
        ctx: &mut BuildContext,
    ) -> RebuildResult {
        if elements.is_empty() {
            RebuildResult::unchanged()
        } else {
            for (index, child) in elements.drain(..).enumerate() {
                retained.retain_or_unmount(
                    child,
                    previous_bounds.get(index).copied().unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }
            RebuildResult::all_replaced()
        }
    }

    #[inline]
    fn len(&self) -> usize {
        0
    }
}

// Implementation for single view (not a tuple, but useful)
impl<V: View> ViewTuple for (V,) {
    #[inline]
    fn build_all(&self, ctx: &mut BuildContext) -> Vec<ElementNode> {
        vec![self.0.build_any(ctx)]
    }

    fn rebuild_all_retaining(
        &self,
        elements: &mut Vec<ElementNode>,
        previous_bounds: &[Rect],
        retained: &mut RetainedRemovals,
        ctx: &mut BuildContext,
    ) -> RebuildResult {
        if elements.len() != 1 {
            for (index, child) in elements.drain(..).enumerate() {
                retained.retain_or_unmount(
                    child,
                    previous_bounds.get(index).copied().unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }
            *elements = self.build_all(ctx);
            settle_built(elements);
            return RebuildResult::all_replaced();
        }

        // Gate: if either side carries a key, fall through to the keyed
        // slow path so key changes / `Key::unique()` force remounts.
        let new_key = View::key_hash(&self.0);
        if new_key.is_some() || elements[0].as_ref().key_hash().is_some() {
            let views: [&dyn AnyView; 1] = [&self.0];
            let keys: [Option<u64>; 1] = [new_key];
            return keyed_tuple_reconcile(&views, &keys, elements, previous_bounds, retained, ctx);
        }

        // Use the outcome-preserving reconcile for dirty-skip
        // optimization AND structural propagation (audit G1 step 2).
        let (outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.0, elements[0].as_mut(), ctx);

        if !type_matched {
            // Type mismatch - replace this child
            let old = std::mem::replace(&mut elements[0], Reconciler::build_settled(&self.0, ctx));
            retained.retain_or_unmount(
                old,
                previous_bounds.first().copied().unwrap_or(Rect::ZERO),
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildResult {
                changed: true,
                any_replaced: true,
                reordered: false,
                outcome: RebuildOutcome::StructureChanged,
            }
        } else {
            RebuildResult {
                changed: outcome.any_change(),
                any_replaced: false,
                reordered: false,
                outcome,
            }
        }
    }

    #[inline]
    fn len(&self) -> usize {
        1
    }
}

// Macro to implement ViewTuple for tuples of various sizes
macro_rules! impl_view_tuple {
    ($($idx:tt $T:ident),+) => {
        impl<$($T: View),+> ViewTuple for ($($T,)+) {
            #[inline]
            fn build_all(&self, ctx: &mut BuildContext) -> Vec<ElementNode> {
                vec![
                    $(self.$idx.build_any(ctx),)+
                ]
            }

            fn rebuild_all_retaining(
                &self,
                elements: &mut Vec<ElementNode>,
                previous_bounds: &[Rect],
                retained: &mut RetainedRemovals,
                ctx: &mut BuildContext,
            ) -> RebuildResult {
                if elements.len() != self.len() {
                    for (index, child) in elements.drain(..).enumerate() {
                        retained.retain_or_unmount(
                            child,
                            previous_bounds.get(index).copied().unwrap_or(Rect::ZERO),
                            ctx.transaction(),
                            &ctx.lifecycle_context(),
                        );
                    }
                    *elements = self.build_all(ctx);
                    settle_built(elements);
                    return RebuildResult::all_replaced();
                }

                // Gate: do any new views or any existing elements carry a
                // key? The slow path is opt-in; if every slot is unkeyed
                // we fall through to the macro-unrolled positional loop.
                let new_keys = [$(View::key_hash(&self.$idx),)+];
                let any_new_keyed = new_keys.iter().any(Option::is_some);
                let any_old_keyed = elements.iter().any(|e| e.as_ref().key_hash().is_some());
                if any_new_keyed || any_old_keyed {
                    let views: [&dyn AnyView; impl_view_tuple!(@count $($T)+)] =
                        [$(&self.$idx,)+];
                    return keyed_tuple_reconcile(
                        &views,
                        &new_keys,
                        elements,
                        previous_bounds,
                        retained,
                        ctx,
                    );
                }

                let mut any_changed = false;
                let mut any_replaced = false;
                // Merged child outcomes (audit G1 step 2): a deep
                // descendant's StructureChanged must reach the container.
                let mut outcome = RebuildOutcome::NoChange;

                $(
                    // Use the outcome-preserving reconcile for dirty-skip
                    // optimization AND structural propagation.
                    let (child_outcome, type_matched) = Reconciler::reconcile_any_with_outcome(
                        &self.$idx,
                        elements[$idx].as_mut(),
                        ctx
                    );

                    if !type_matched {
                        // Type mismatch - replace this child
                        let old = std::mem::replace(
                            &mut elements[$idx],
                            Reconciler::build_settled(&self.$idx, ctx)
                        );
                        retained.retain_or_unmount(
                            old,
                            previous_bounds.get($idx).copied().unwrap_or(Rect::ZERO),
                            ctx.transaction(),
                            &ctx.lifecycle_context(),
                        );
                        any_changed = true;
                        any_replaced = true;
                        outcome = RebuildOutcome::StructureChanged;
                    } else {
                        any_changed |= child_outcome.any_change();
                        outcome = outcome.merge(child_outcome);
                    }
                )+

                RebuildResult {
                    changed: any_changed,
                    any_replaced,
                    reordered: false,
                    outcome,
                }
            }

            #[inline]
            fn len(&self) -> usize {
                impl_view_tuple!(@count $($T)+)
            }
        }
    };

    // Helper to count types
    (@count $($T:ident)+) => {
        <[()]>::len(&[$(impl_view_tuple!(@unit $T)),+])
    };
    (@unit $T:ident) => { () };
}

// Implement for tuples of 2 to 12 views
impl_view_tuple!(0 V0, 1 V1);
impl_view_tuple!(0 V0, 1 V1, 2 V2);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6, 7 V7);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6, 7 V7, 8 V8);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6, 7 V7, 8 V8, 9 V9);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6, 7 V7, 8 V8, 9 V9, 10 V10);
impl_view_tuple!(0 V0, 1 V1, 2 V2, 3 V3, 4 V4, 5 V5, 6 V6, 7 V7, 8 V8, 9 V9, 10 V10, 11 V11);

/// A vector of boxed views (for dynamic children).
///
/// Use this when you need a dynamic number of children, such as
/// with ForEach or conditional rendering.
impl ViewTuple for Vec<Box<dyn super::traits::AnyView>> {
    #[inline]
    fn build_all(&self, ctx: &mut BuildContext) -> Vec<ElementNode> {
        self.iter().map(|v| v.build_any(ctx)).collect()
    }

    fn rebuild_all_retaining(
        &self,
        elements: &mut Vec<ElementNode>,
        previous_bounds: &[Rect],
        retained: &mut RetainedRemovals,
        ctx: &mut BuildContext,
    ) -> RebuildResult {
        if elements.len() != self.len() {
            for (index, child) in elements.drain(..).enumerate() {
                retained.retain_or_unmount(
                    child,
                    previous_bounds.get(index).copied().unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
            }
            *elements = self.build_all(ctx);
            settle_built(elements);
            return RebuildResult::all_replaced();
        }

        // Gate: same semantics as the macro-generated impls — slow path
        // is only entered when at least one child carries a key.
        let new_keys: Vec<Option<u64>> = self.iter().map(|v| v.key_hash()).collect();
        let any_new_keyed = new_keys.iter().any(Option::is_some);
        let any_old_keyed = elements.iter().any(|e| e.as_ref().key_hash().is_some());
        if any_new_keyed || any_old_keyed {
            let views: Vec<&dyn AnyView> = self.iter().map(|v| v.as_ref()).collect();
            return keyed_tuple_reconcile(
                &views,
                &new_keys,
                elements,
                previous_bounds,
                retained,
                ctx,
            );
        }

        let mut any_changed = false;
        let mut any_replaced = false;
        // Merged child outcomes (audit G1 step 2): a deep descendant's
        // StructureChanged must reach the container.
        let mut outcome = RebuildOutcome::NoChange;

        for (index, (view, element)) in self.iter().zip(elements.iter_mut()).enumerate() {
            // Use the outcome-preserving reconcile for dirty-skip
            // optimization AND structural propagation.
            let (child_outcome, type_matched) =
                Reconciler::reconcile_any_with_outcome(view.as_ref(), element.as_mut(), ctx);

            if !type_matched {
                // Type mismatch - replace this child
                let old = std::mem::replace(element, Reconciler::build_settled(view.as_ref(), ctx));
                retained.retain_or_unmount(
                    old,
                    previous_bounds.get(index).copied().unwrap_or(Rect::ZERO),
                    ctx.transaction(),
                    &ctx.lifecycle_context(),
                );
                any_changed = true;
                any_replaced = true;
                outcome = RebuildOutcome::StructureChanged;
            } else {
                any_changed |= child_outcome.any_change();
                outcome = outcome.merge(child_outcome);
            }
        }

        RebuildResult {
            changed: any_changed,
            any_replaced,
            reordered: false,
            outcome,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        Vec::len(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::context::LayoutCtx;
    use crate::component::primitives::{Empty, RectView};
    use crate::component::traits::{Element, Lifecycle};
    use crate::environment::Environment;
    use crate::layout::{BoxConstraints, Size};
    use crate::lifecycle::{LifecycleContext, MountContext};
    use crate::render::RenderContext;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn make_ctx() -> BuildContext<'static> {
        // Leak an environment for testing (not ideal but works for tests)
        let env = Box::leak(Box::new(Environment::new()));
        BuildContext::new(env)
    }

    #[test]
    fn test_empty_tuple() {
        let tuple = ();
        assert_eq!(tuple.len(), 0);
        assert!(tuple.is_empty());

        let mut ctx = make_ctx();
        let elements = tuple.build_all(&mut ctx);
        assert!(elements.is_empty());
    }

    #[test]
    fn test_single_tuple() {
        let tuple = (Empty,);
        assert_eq!(tuple.len(), 1);
        assert!(!tuple.is_empty());

        let mut ctx = make_ctx();
        let elements = tuple.build_all(&mut ctx);
        assert_eq!(elements.len(), 1);
    }

    #[test]
    fn test_two_tuple() {
        let tuple = (Empty, Empty);
        assert_eq!(tuple.len(), 2);

        let mut ctx = make_ctx();
        let elements = tuple.build_all(&mut ctx);
        assert_eq!(elements.len(), 2);
    }

    #[test]
    fn test_three_tuple() {
        let tuple = (Empty, Empty, Empty);
        assert_eq!(tuple.len(), 3);

        let mut ctx = make_ctx();
        let elements = tuple.build_all(&mut ctx);
        assert_eq!(elements.len(), 3);
    }

    #[test]
    fn test_twelve_tuple() {
        let tuple = (
            Empty, Empty, Empty, Empty, Empty, Empty, Empty, Empty, Empty, Empty, Empty, Empty,
        );
        assert_eq!(tuple.len(), 12);

        let mut ctx = make_ctx();
        let elements = tuple.build_all(&mut ctx);
        assert_eq!(elements.len(), 12);
    }

    // Test RebuildResult
    #[test]
    fn test_rebuild_result_unchanged() {
        let result = RebuildResult::unchanged();
        assert!(!result.changed);
        assert!(!result.any_replaced);
    }

    #[test]
    fn test_rebuild_result_all_replaced() {
        let result = RebuildResult::all_replaced();
        assert!(result.changed);
        assert!(result.any_replaced);
    }

    // Tracked view for testing rebuild behavior
    // This element has dirty flags to control rebuild behavior
    struct TrackedView {
        value: u32,
        rebuild_count: Arc<AtomicU32>,
    }

    struct TrackedElement {
        id: crate::interaction::ElementId,
        value: u32,
        #[allow(dead_code)]
        rebuild_count: Arc<AtomicU32>,
        dirty: crate::component::dirty::DirtyFlags,
    }

    impl View for TrackedView {
        type Element = TrackedElement;

        fn build(&self, _ctx: &mut BuildContext) -> Self::Element {
            TrackedElement {
                id: crate::interaction::ElementId::new(),
                value: self.value,
                rebuild_count: self.rebuild_count.clone(),
                // New elements are marked dirty so first rebuild works
                dirty: crate::component::dirty::DirtyFlags::needs_rebuild(),
            }
        }

        fn rebuild(&self, element: &mut Self::Element, _ctx: &mut BuildContext) -> bool {
            self.rebuild_count.fetch_add(1, Ordering::SeqCst);
            let changed = element.value != self.value;
            element.value = self.value;
            changed
        }
    }

    impl Element for TrackedElement {
        fn element_id(&self) -> crate::interaction::ElementId {
            self.id
        }

        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
            Some(self)
        }

        fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
            Some(self)
        }

        fn dirty_flags(&self) -> crate::component::dirty::DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut crate::component::dirty::DirtyFlags> {
            Some(&mut self.dirty)
        }
    }
    impl Lifecycle for TrackedElement {
        fn on_mount(&mut self, _ctx: &mut MountContext) {}

        fn on_unmount(&mut self, _ctx: &LifecycleContext) {}
    }

    #[test]
    fn test_rebuild_all_clean_elements_skipped() {
        // With dirty-skip optimization, clean elements are not rebuilt
        let mut ctx = make_ctx();
        let rebuild_count1 = Arc::new(AtomicU32::new(0));
        let rebuild_count2 = Arc::new(AtomicU32::new(0));

        // Build initial elements (starts dirty)
        let tuple1 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        let mut elements = tuple1.build_all(&mut ctx);
        assert_eq!(elements.len(), 2);

        // First rebuild - elements are dirty from build, so they get rebuilt
        let tuple2 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        let result = tuple2.rebuild_all(&mut elements, &mut ctx);

        // Both were rebuilt because they were dirty
        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 1);
        assert!(!result.changed);
        assert!(!result.any_replaced);

        // Second rebuild - elements are now clean (flags cleared after first rebuild)
        let tuple3 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        let result = tuple3.rebuild_all(&mut elements, &mut ctx);

        // No rebuilds - elements were clean (dirty-skip)
        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 1);
        assert!(!result.changed);
        assert!(!result.any_replaced);
    }

    #[test]
    fn test_rebuild_all_dirty_elements_rebuilt() {
        // Dirty elements get rebuilt
        let mut ctx = make_ctx();
        let rebuild_count1 = Arc::new(AtomicU32::new(0));
        let rebuild_count2 = Arc::new(AtomicU32::new(0));

        // Build initial elements
        let tuple1 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        let mut elements = tuple1.build_all(&mut ctx);

        // First rebuild to clear dirty flags
        let tuple2 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        tuple2.rebuild_all(&mut elements, &mut ctx);
        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 1);

        // Mark only second element as dirty
        if let Some(flags) = elements[1].dirty_flags_mut() {
            flags.mark_rebuild();
        }

        // Rebuild with different value for second element
        let tuple3 = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 99,
                rebuild_count: rebuild_count2.clone(),
            },
        );
        let result = tuple3.rebuild_all(&mut elements, &mut ctx);

        // First was skipped (clean), second was rebuilt (dirty)
        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1); // Not rebuilt
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 2); // Rebuilt
        assert!(result.changed);
        assert!(!result.any_replaced);
    }

    #[test]
    fn test_rebuild_all_length_mismatch() {
        let mut ctx = make_ctx();

        // Build with 2 elements
        let tuple1 = (Empty, Empty);
        let mut elements = tuple1.build_all(&mut ctx);
        assert_eq!(elements.len(), 2);

        // Rebuild with 3 elements
        let tuple2 = (Empty, Empty, Empty);
        let result = tuple2.rebuild_all(&mut elements, &mut ctx);

        // All were replaced due to length mismatch
        assert!(result.changed);
        assert!(result.any_replaced);
        assert_eq!(elements.len(), 3);
    }

    #[test]
    fn test_rebuild_all_type_mismatch() {
        let mut ctx = make_ctx();
        let rebuild_count = Arc::new(AtomicU32::new(0));

        // Build with (Empty, TrackedView)
        let tuple1 = (
            Empty,
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count.clone(),
            },
        );
        let mut elements = tuple1.build_all(&mut ctx);

        // Rebuild with (RectView, TrackedView) - first element type changed
        // Note: TrackedElement is still dirty from build, so it will be rebuilt
        let tuple2 = (
            RectView::new(),
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count.clone(),
            },
        );
        let result = tuple2.rebuild_all(&mut elements, &mut ctx);

        // First element was replaced (type mismatch), second was rebuilt (was dirty from build)
        assert!(result.changed);
        assert!(result.any_replaced);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_rebuild_all_type_mismatch_clean_element_still_replaced() {
        // Type mismatch must replace even if element is clean
        let mut ctx = make_ctx();
        let rebuild_count = Arc::new(AtomicU32::new(0));

        // Build with (Empty, TrackedView)
        let tuple1 = (
            Empty,
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count.clone(),
            },
        );
        let mut elements = tuple1.build_all(&mut ctx);

        // First rebuild to clear dirty flags
        let tuple2 = (
            Empty,
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count.clone(),
            },
        );
        tuple2.rebuild_all(&mut elements, &mut ctx);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 1);

        // Now try type mismatch on first element (which is now clean)
        let tuple3 = (
            RectView::new(),
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count.clone(),
            },
        );
        let result = tuple3.rebuild_all(&mut elements, &mut ctx);

        // First element was replaced (type mismatch trumps clean status)
        // Second element was skipped (clean)
        assert!(result.changed);
        assert!(result.any_replaced);
        assert_eq!(rebuild_count.load(Ordering::SeqCst), 1); // Not rebuilt (was clean)
    }

    #[test]
    fn test_rebuild_all_empty_tuple() {
        let mut ctx = make_ctx();

        // Build with empty tuple
        let tuple1 = ();
        let mut elements = tuple1.build_all(&mut ctx);
        assert!(elements.is_empty());

        // Rebuild with empty tuple
        let tuple2 = ();
        let result = tuple2.rebuild_all(&mut elements, &mut ctx);

        assert!(!result.changed);
        assert!(!result.any_replaced);
        assert!(elements.is_empty());
    }

    #[test]
    fn test_rebuild_all_empty_to_non_empty() {
        let mut ctx = make_ctx();

        // Start with non-empty, rebuild to empty
        let tuple1 = (Empty,);
        let mut elements = tuple1.build_all(&mut ctx);
        assert_eq!(elements.len(), 1);

        let tuple2 = ();
        let result = tuple2.rebuild_all(&mut elements, &mut ctx);

        // All replaced (length change)
        assert!(result.changed);
        assert!(result.any_replaced);
        assert!(elements.is_empty());
    }

    // ------------------------------------------------------------------
    // Keyed reconciliation
    // ------------------------------------------------------------------

    use crate::component::InteractionModifiers;
    use crate::component::Key;

    fn tracked(value: u32) -> TrackedView {
        TrackedView {
            value,
            rebuild_count: Arc::new(AtomicU32::new(0)),
        }
    }

    #[test]
    fn keyed_tuple_swap_preserves_element_per_key() {
        let mut ctx = make_ctx();

        // Build (.key("a") tracked(1), .key("b") tracked(2))
        let initial = (tracked(1).key("a"), tracked(2).key("b"));
        let mut elements = initial.build_all(&mut ctx);
        let id_a = elements[0].as_ref().element_id();
        let id_b = elements[1].as_ref().element_id();
        assert_ne!(id_a, id_b);

        // Rebuild with keys swapped — same content, opposite order.
        let swapped = (tracked(2).key("b"), tracked(1).key("a"));
        let result = swapped.rebuild_all(&mut elements, &mut ctx);

        // Slot 0 now hosts the element previously at slot 1; vice versa.
        assert_eq!(elements[0].as_ref().element_id(), id_b);
        assert_eq!(elements[1].as_ref().element_id(), id_a);
        // Pure reorder: not a type replacement, but counted as changed
        // so the container invalidates layout.
        assert!(result.changed);
        assert!(!result.any_replaced);
        // The slot order flipped, so the reorder signal is set — this is
        // what lifts VStack/HStack/ZStack to StructureChanged so their
        // topology-keyed hit-test / dirty-path caches rebuild (ADR-021).
        assert!(result.reordered);
    }

    #[test]
    fn keyed_tuple_same_order_content_update_is_not_reordered() {
        let mut ctx = make_ctx();

        // Build (.key("a") tracked(1), .key("b") tracked(2))
        let initial = (tracked(1).key("a"), tracked(2).key("b"));
        let mut elements = initial.build_all(&mut ctx);
        let id_a = elements[0].as_ref().element_id();
        let id_b = elements[1].as_ref().element_id();

        // Same keys, same order, new inner values: a pure content update.
        let updated = (tracked(9).key("a"), tracked(8).key("b"));
        let result = updated.rebuild_all(&mut elements, &mut ctx);

        // Each element keeps its slot and identity.
        assert_eq!(elements[0].as_ref().element_id(), id_a);
        assert_eq!(elements[1].as_ref().element_id(), id_b);
        // No reorder and no replacement → the stacks keep reporting the
        // finer ContentChanged, preserving the per-tick hit-test cache that
        // ADR-021 exists to protect.
        assert!(!result.reordered);
        assert!(!result.any_replaced);
    }

    #[test]
    fn keyed_tuple_key_change_forces_remount() {
        let mut ctx = make_ctx();

        let before = (tracked(1).key("a"),);
        let mut elements = before.build_all(&mut ctx);
        let id_before = elements[0].as_ref().element_id();

        // Same position, same inner view type, but new key value.
        let after = (tracked(1).key("b"),);
        let result = after.rebuild_all(&mut elements, &mut ctx);

        assert_ne!(elements[0].as_ref().element_id(), id_before);
        assert!(result.changed);
        assert!(result.any_replaced);
    }

    #[test]
    fn keyed_tuple_unique_key_remounts_every_rebuild() {
        let mut ctx = make_ctx();

        let first = (tracked(1).key(Key::unique()),);
        let mut elements = first.build_all(&mut ctx);
        let id_first = elements[0].as_ref().element_id();

        let second = (tracked(1).key(Key::unique()),);
        let _ = second.rebuild_all(&mut elements, &mut ctx);
        let id_second = elements[0].as_ref().element_id();

        let third = (tracked(1).key(Key::unique()),);
        let _ = third.rebuild_all(&mut elements, &mut ctx);
        let id_third = elements[0].as_ref().element_id();

        assert_ne!(id_first, id_second);
        assert_ne!(id_second, id_third);
    }

    #[test]
    fn keyed_tuple_add_key_forces_remount() {
        let mut ctx = make_ctx();

        let before = (tracked(1),);
        let mut elements = before.build_all(&mut ctx);
        let id_before = elements[0].as_ref().element_id();

        let after = (tracked(1).key("a"),);
        let result = after.rebuild_all(&mut elements, &mut ctx);

        assert_ne!(elements[0].as_ref().element_id(), id_before);
        assert!(result.changed);
        assert!(result.any_replaced);
    }

    #[test]
    fn keyed_tuple_remove_key_forces_remount() {
        let mut ctx = make_ctx();

        let before = (tracked(1).key("a"),);
        let mut elements = before.build_all(&mut ctx);
        let id_before = elements[0].as_ref().element_id();

        let after = (tracked(1),);
        let result = after.rebuild_all(&mut elements, &mut ctx);

        assert_ne!(elements[0].as_ref().element_id(), id_before);
        assert!(result.changed);
        assert!(result.any_replaced);
    }

    #[test]
    fn keyed_tuple_mixed_keyed_and_unkeyed() {
        let mut ctx = make_ctx();

        // (.key("a") tracked(1), tracked(2))
        let initial = (tracked(1).key("a"), tracked(2));
        let mut elements = initial.build_all(&mut ctx);
        let id_keyed = elements[0].as_ref().element_id();
        let id_unkeyed = elements[1].as_ref().element_id();

        // Swap so the keyed view lives at position 1 and the unkeyed
        // one moves to position 0.
        let reordered = (tracked(2), tracked(1).key("a"));
        let result = reordered.rebuild_all(&mut elements, &mut ctx);

        assert_eq!(elements[0].as_ref().element_id(), id_unkeyed);
        assert_eq!(elements[1].as_ref().element_id(), id_keyed);
        assert!(result.changed);
        assert!(!result.any_replaced);
    }

    #[test]
    fn keyed_tuple_fast_path_skipped_when_no_keys() {
        // Regression: introducing the gate must not change behavior for
        // wholly-unkeyed tuples. Mirrors `test_rebuild_all_clean_elements_skipped`.
        let mut ctx = make_ctx();
        let rebuild_count1 = Arc::new(AtomicU32::new(0));
        let rebuild_count2 = Arc::new(AtomicU32::new(0));

        let mut elements = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        )
            .build_all(&mut ctx);

        // First rebuild drains the build-time dirty marks.
        let _ = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        )
            .rebuild_all(&mut elements, &mut ctx);
        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 1);

        // Second rebuild: elements are clean, no rebuilds should occur.
        let result = (
            TrackedView {
                value: 1,
                rebuild_count: rebuild_count1.clone(),
            },
            TrackedView {
                value: 2,
                rebuild_count: rebuild_count2.clone(),
            },
        )
            .rebuild_all(&mut elements, &mut ctx);

        assert_eq!(rebuild_count1.load(Ordering::SeqCst), 1);
        assert_eq!(rebuild_count2.load(Ordering::SeqCst), 1);
        assert!(!result.changed);
        assert!(!result.any_replaced);
    }

    #[test]
    fn vec_dyn_anyview_keyed_reconcile() {
        let mut ctx = make_ctx();

        let initial: Vec<Box<dyn AnyView>> =
            vec![Box::new(tracked(1).key("a")), Box::new(tracked(2).key("b"))];
        let mut elements = initial.build_all(&mut ctx);
        let id_a = elements[0].as_ref().element_id();
        let id_b = elements[1].as_ref().element_id();

        let swapped: Vec<Box<dyn AnyView>> =
            vec![Box::new(tracked(2).key("b")), Box::new(tracked(1).key("a"))];
        let result = swapped.rebuild_all(&mut elements, &mut ctx);

        assert_eq!(elements[0].as_ref().element_id(), id_b);
        assert_eq!(elements[1].as_ref().element_id(), id_a);
        assert!(result.changed);
        assert!(!result.any_replaced);
    }
}
