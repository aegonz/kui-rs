//! Shared keyed-list element and reconciliation backend.

use crate::component::ElementNode;
use crate::lifecycle::LifecycleContext;
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};

use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::dirty::DirtyFlags;
use crate::component::retained::RetainedRemovals;
use crate::component::traits::{
    AnyView, Element, EventContext, EventHandler, EventOutcome, InputEvent, Lifecycle,
    RebuildOutcome,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, CheckLocalBounds as _, Rect, Size, Transform2D};
use crate::metrics;
use crate::reconciler::Reconciler;
use crate::render::RenderContext;

/// Element backing keyed list views.
#[doc(hidden)]
pub struct KeyedListElement {
    /// Stable element id.
    id: ElementId,
    /// Child elements.
    children: Vec<ElementNode>,
    /// Metadata for each child, parallel to `children`.
    child_metadata: Vec<ChildMetadata>,
    /// Cached bounds for each child, parallel to `children`.
    child_bounds: Vec<Rect>,
    /// Children retained after keyed removal for exit transitions.
    retained_removals: RetainedRemovals,
    /// Map from key hash to child index for fast lookup.
    key_to_index: FxHashMap<u64, usize>,
    /// Total size after layout.
    total_size: Size,
    /// Dirty flags for rebuild/layout tracking.
    dirty: DirtyFlags,
    /// Persistent scratch buffer for the incoming `(key_hash, view)` pairs
    /// during reconcile. Cleared on each call; capacity is reused so
    /// steady-state reconcile does not allocate this scratch buffer.
    scratch_new_views: Vec<(u64, Box<dyn AnyView>)>,
    /// Persistent scratch buffer for the incoming key sequence.
    scratch_new_keys: Vec<u64>,
    /// Persistent scratch buffer for the previous key sequence.
    scratch_old_key_order: Vec<u64>,
    /// Persistent scratch map for drained old children, keyed by hash.
    scratch_old_elements: FxHashMap<u64, (ElementNode, ChildMetadata, Rect)>,
}

/// Metadata for a keyed-list child.
struct ChildMetadata {
    /// Hash of the item's key.
    key_hash: u64,
}

impl KeyedListElement {
    /// Build a keyed-list element from keyed type-erased views.
    pub(super) fn from_views<I>(views: I, ctx: &mut BuildContext) -> Self
    where
        I: IntoIterator<Item = (u64, Box<dyn AnyView>)>,
    {
        let iter = views.into_iter();
        let (lower, _) = iter.size_hint();
        let mut children = Vec::with_capacity(lower);
        let mut child_metadata = Vec::with_capacity(lower);
        let mut child_bounds = Vec::with_capacity(lower);
        let mut key_to_index = FxHashMap::default();

        for (index, (key_hash, view)) in iter.enumerate() {
            let element = view.build_any(ctx);

            key_to_index.insert(key_hash, index);
            children.push(element);
            child_metadata.push(ChildMetadata { key_hash });
            child_bounds.push(Rect::ZERO);
        }

        Self {
            id: ElementId::new(),
            children,
            child_metadata,
            child_bounds,
            retained_removals: RetainedRemovals::default(),
            key_to_index,
            total_size: Size::ZERO,
            dirty: DirtyFlags::needs_rebuild(),
            scratch_new_views: Vec::new(),
            scratch_new_keys: Vec::new(),
            scratch_old_key_order: Vec::new(),
            scratch_old_elements: FxHashMap::default(),
        }
    }

    /// Reconcile keyed type-erased views against the existing keyed children.
    //
    // `drain(..)` is used intentionally on scratch buffers to clear contents
    // while preserving the backing-buffer capacity — `into_iter()` would
    // consume the Vec and force a fresh allocation on the next call, which
    // is exactly what Phase 3 Step 1 is trying to eliminate.
    #[allow(clippy::iter_with_drain)]
    /// Reconcile keyed type-erased views and report the
    /// [`RebuildOutcome`] of the rebuild.
    ///
    /// `StructureChanged` iff any child was created fresh, replaced by
    /// type-mismatch, or unmounted (i.e. the keyed set changed), OR
    /// the key sequence reordered. `ContentChanged` when the keyed
    /// children are stable but at least one child reported a content
    /// rebuild. `NoChange` when every child dirty-skipped. See ADR-021.
    pub(super) fn reconcile_views<I>(&mut self, views: I, ctx: &mut BuildContext) -> RebuildOutcome
    where
        I: IntoIterator<Item = (u64, Box<dyn AnyView>)>,
    {
        profiling::scope!("KeyedList::reconcile_views");

        // Move every working buffer out of `self` into locals so the per-
        // element loop avoids aliasing `self` and the compiler can keep the
        // hot pushes in registers. All buffers are capacity-preserving:
        // backing storage is restored at end so subsequent calls do not
        // reallocate. (`HashMap::clear` + `extend` is faster on this hot
        // path than fresh allocation — see Phase 3 Step 1 bench log.)
        let mut new_views = std::mem::take(&mut self.scratch_new_views);
        let mut new_keys = std::mem::take(&mut self.scratch_new_keys);
        let mut old_key_order = std::mem::take(&mut self.scratch_old_key_order);
        let mut old_elements = std::mem::take(&mut self.scratch_old_elements);
        let mut new_children = std::mem::take(&mut self.children);
        let mut new_metadata = std::mem::take(&mut self.child_metadata);
        let mut new_bounds = std::mem::take(&mut self.child_bounds);
        let mut new_key_to_index = std::mem::take(&mut self.key_to_index);

        new_views.clear();
        new_views.extend(views);
        new_keys.clear();
        new_keys.extend(new_views.iter().map(|(key_hash, _)| *key_hash));
        old_key_order.clear();
        old_key_order.extend(new_metadata.iter().map(|metadata| metadata.key_hash));

        old_elements.clear();
        old_elements.extend(
            new_children
                .drain(..)
                .zip(new_metadata.drain(..))
                .zip(new_bounds.drain(..))
                .map(|((elem, meta), bounds)| (meta.key_hash, (elem, meta, bounds))),
        );

        new_key_to_index.clear();
        let new_len = new_views.len();
        new_children.reserve(new_len);
        new_metadata.reserve(new_len);
        new_bounds.reserve(new_len);

        let mut outcome = RebuildOutcome::NoChange;
        for (index, (key_hash, view)) in new_views.drain(..).enumerate() {
            if let Some((mut elem, meta, old_bounds)) = old_elements.remove(&key_hash) {
                metrics::metrics().inc_foreach_reuse();

                let (child_outcome, type_matched) =
                    Reconciler::reconcile_any_with_outcome(view.as_ref(), elem.as_mut(), ctx);

                let bounds = if type_matched {
                    outcome = outcome.merge(child_outcome);
                    old_bounds
                } else {
                    // Type-mismatch replace is a structural mutation.
                    self.retained_removals.retain_or_unmount(
                        elem,
                        old_bounds,
                        ctx.transaction(),
                        &ctx.lifecycle_context(),
                    );
                    elem = Reconciler::build_settled(view.as_ref(), ctx);
                    outcome = RebuildOutcome::StructureChanged;
                    Rect::ZERO
                };

                new_key_to_index.insert(key_hash, index);
                new_children.push(elem);
                new_metadata.push(meta);
                new_bounds.push(bounds);
            } else {
                // Fresh element for a new key — structural mutation.
                metrics::metrics().inc_foreach_create();
                let element = Reconciler::build_settled(view.as_ref(), ctx);

                new_key_to_index.insert(key_hash, index);
                new_children.push(element);
                new_metadata.push(ChildMetadata { key_hash });
                new_bounds.push(Rect::ZERO);
                outcome = RebuildOutcome::StructureChanged;
            }
        }

        for (_, (elem, _, bounds)) in old_elements.drain() {
            // Element disappeared from the keyed set — structural mutation.
            self.retained_removals.retain_or_unmount(
                elem,
                bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            outcome = RebuildOutcome::StructureChanged;
        }

        // Reorder detection: same key set but different order is still
        // a structural mutation for layout/hit-test purposes — the
        // child element node order changed under this parent.
        if !outcome.is_structural() && old_key_order.len() == new_keys.len() {
            let reordered = old_key_order
                .iter()
                .zip(new_keys.iter())
                .any(|(old_key, new_key)| old_key != new_key);
            if reordered {
                outcome = RebuildOutcome::StructureChanged;
            }
        }

        self.dirty.clear_rebuild();

        // Restore — `Vec::drain(..)` / `HashMap::drain()` leave capacity
        // intact, and the loop pushes refilled new_children etc to their
        // pre-reserved buffers. All restored containers keep their max-seen
        // capacity for the next call.
        self.children = new_children;
        self.child_metadata = new_metadata;
        self.child_bounds = new_bounds;
        self.key_to_index = new_key_to_index;
        self.scratch_new_views = new_views;
        self.scratch_new_keys = new_keys;
        self.scratch_old_key_order = old_key_order;
        self.scratch_old_elements = old_elements;

        outcome
    }

    /// Get the number of children.
    #[inline]
    pub fn len(&self) -> usize {
        self.children.len()
    }

    /// Check if empty.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    /// Check whether this element contains a key hash.
    #[cfg(test)]
    #[inline]
    pub(crate) fn contains_key_hash(&self, key_hash: u64) -> bool {
        self.key_to_index.contains_key(&key_hash)
    }
}

impl Element for KeyedListElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass vertical stack: prune exit-transition removals, then
        // measure each keyed child via the owner (which caches it) and store
        // its LOCAL bounds stacked top-to-bottom. The old `layout_children`
        // overflow check folds in here against the final total size.
        //
        // Only build a `LifecycleContext` (which clones/constructs a
        // `RuntimeContext`) when there is actually something to prune — the
        // common no-exit-transition path skips it (audit H8; same gate as
        // `StackElement::layout`).
        if !self.retained_removals.is_empty() {
            self.retained_removals
                .prune_completed(&ctx.lifecycle_context());
        }
        let mut y: f32 = 0.0;
        let mut max_width: f32 = 0.0;

        for (child, bounds) in self.children.iter_mut().zip(self.child_bounds.iter_mut()) {
            // Mirror the old verbatim proposal pass-through: each child is
            // measured under the same constraints handed to this list.
            let child_size = ctx.layout_child(child, constraints, true);
            *bounds = Rect::from_xywh(0.0, y, child_size.width, child_size.height);
            y += child_size.height;
            max_width = max_width.max(child_size.width);
        }

        self.total_size = constraints.constrain(Size::new(max_width, y));

        // Report-only overflow check (no panic), now that the total extent
        // is known.
        for bounds in &self.child_bounds {
            bounds.check_local_bounds(self.total_size, "KeyedList");
        }

        self.total_size
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        self.retained_removals.render(ctx);
        for (child, child_bounds) in self.children.iter().zip(self.child_bounds.iter()) {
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
        if index < self.child_bounds.len() {
            self.child_bounds[index] = bounds;
        }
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

/// Hash a key to u64 for storage.
pub(super) fn hash_key<K: Hash>(key: &K) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    key.hash(&mut hasher);
    hasher.finish()
}

impl Lifecycle for KeyedListElement {
    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained_removals.unmount_all();
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained_removals.prune_completed(ctx)
    }
}

impl EventHandler for KeyedListElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some((*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        if let Some((lx, ly)) = local_pos {
            for (child, local_child_bounds) in
                self.children.iter_mut().zip(self.child_bounds.iter()).rev()
            {
                if local_child_bounds.contains((lx, ly).into()) {
                    let absolute_child_bounds = Rect::from_xywh(
                        bounds.origin.x + local_child_bounds.origin.x,
                        bounds.origin.y + local_child_bounds.origin.y,
                        local_child_bounds.size.width,
                        local_child_bounds.size.height,
                    );
                    let result = child.on_event(event, ctx, absolute_child_bounds);
                    if result.is_handled() {
                        return result;
                    }
                }
            }
        } else {
            for (child, local_child_bounds) in
                self.children.iter_mut().zip(self.child_bounds.iter())
            {
                let absolute_child_bounds = Rect::from_xywh(
                    bounds.origin.x + local_child_bounds.origin.x,
                    bounds.origin.y + local_child_bounds.origin.y,
                    local_child_bounds.size.width,
                    local_child_bounds.size.height,
                );
                let result = child.on_event(event, ctx, absolute_child_bounds);
                if result.is_handled() {
                    return result;
                }
            }
        }

        EventOutcome::ignored()
    }
}
