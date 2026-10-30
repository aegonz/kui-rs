use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};
use smallvec::SmallVec;

use super::{
    AnyElement, ElementId, Point, Rect, SpatialEntry, SpatialGeometryAuthority, ViewContainer,
};
use crate::component::TranslatedSubtree;
use crate::interaction::HoverPath;
use crate::scene::SceneId;
use crate::spatial::HitCaps;

/// Reusable buffers for `rebuild_spatial_index`.
///
/// Two roles per index:
/// * `*_current` mirrors the entry set that currently backs the
///   corresponding R-tree. Retained across frames so a rebuild can
///   compare a freshly-collected set against it and skip the
///   `bulk_load` when nothing changed.
/// * `*_next` is filled by the walk each rebuild attempt, then either
///   discarded (skip — entries identical) or swapped into `*_current`
///   (real rebuild). Holding it as a field keeps its capacity across
///   frames so the walk never reallocates the entry vectors.
///
/// Default-constructs to empty vectors; capacity grows on the first
/// rebuild and persists thereafter.
#[derive(Default)]
pub(super) struct SpatialScratch {
    interactive_current: Vec<SpatialEntry>,
    interactive_next: Vec<SpatialEntry>,
    translated_interactive_current: Vec<SpatialEntry>,
    translated_interactive_next: Vec<SpatialEntry>,
    passive_current: Vec<SpatialEntry>,
    passive_next: Vec<SpatialEntry>,
    translated_passive_current: Vec<SpatialEntry>,
    translated_passive_next: Vec<SpatialEntry>,
    /// Every id observed by the latest tree walk. Layout-time virtualizers can
    /// recycle children without advancing the reconciler structural version;
    /// retaining this set lets the walk prune removed ids without rebuilding
    /// every unchanged path allocation.
    live_ids: FxHashSet<ElementId>,
}

/// Result of hit-testing the element tree.
#[derive(Debug)]
pub(super) struct HitTestResult<'a> {
    /// The interactive element's unique ID.
    pub(super) id: ElementId,
    /// Path of child indices from root to element.
    pub(super) path: HitTestPath<'a>,
}

/// Hit-test path storage.
///
/// Spatial-index hits borrow the path directly from the index entry so
/// high-frequency pointer movement does not clone the path unless the hover
/// target actually changes. Recursive fallback hits still own their path.
#[derive(Debug)]
pub(super) enum HitTestPath<'a> {
    Borrowed(&'a [usize]),
    Shared(Arc<[usize]>),
    Owned(SmallVec<[usize; 16]>),
}

impl HitTestPath<'_> {
    #[inline]
    pub(super) fn as_slice(&self) -> &[usize] {
        match self {
            Self::Borrowed(path) => path,
            Self::Shared(path) => path,
            Self::Owned(path) => path.as_slice(),
        }
    }

    #[inline]
    pub(super) fn into_owned(self) -> Vec<usize> {
        match self {
            Self::Borrowed(path) => path.to_vec(),
            Self::Shared(path) => path.as_ref().to_vec(),
            Self::Owned(path) => path.into_vec(),
        }
    }

    /// Move the hit path into allocation-conscious hover storage.
    #[inline]
    pub(super) fn into_hover_path(self) -> HoverPath {
        match self {
            Self::Borrowed(path) => {
                let mut owned = SmallVec::new();
                owned.extend_from_slice(path);
                HoverPath::from_local(owned)
            }
            Self::Shared(path) => HoverPath::from_shared(path),
            Self::Owned(path) => HoverPath::from_local(path),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FreshHitKind {
    Interactive,
    PointerSignal,
    PassiveHover,
}

#[derive(Debug, Clone)]
pub(super) struct SpatialTranslation {
    root_id: ElementId,
    root_path: Arc<[usize]>,
    delta: Point,
}

/// Sum every translation inherited by `group_root`, including the group's own
/// delta. A translation root is the actual moving subtree root, so the root
/// itself and every descendant inherit this value.
fn effective_translation_for_group_root(
    translations: &[SpatialTranslation],
    group_root: &[usize],
) -> Point {
    translations
        .iter()
        .filter(|entry| group_root.starts_with(&entry.root_path))
        .fold(Point::ZERO, |total, entry| {
            Point::new(total.x + entry.delta.x, total.y + entry.delta.y)
        })
}

fn translation_group_for_path(
    translations: &[SpatialTranslation],
    path: &[usize],
) -> Option<usize> {
    translations
        .iter()
        .enumerate()
        // The translation root names the moving content itself. Match it
        // inclusively so direct interaction on that root follows the scroll.
        .filter(|(_, entry)| path.starts_with(&entry.root_path))
        .max_by_key(|(_, entry)| entry.root_path.len())
        .map(|(index, _)| index)
}

impl ViewContainer {
    /// Look up the path for an element by its ID.
    ///
    /// Used by capture routing and `PointerSession::holder` resolution to
    /// find the path of an element (which may be a non-hit-testing
    /// ancestor of the actual press target) at dispatch time.
    ///
    /// Returns `None` if the element ID is not found in the tree.
    #[inline]
    pub(super) fn path_for_id(&self, id: ElementId) -> Option<&[usize]> {
        self.id_to_path.get(&id).map(AsRef::as_ref)
    }

    /// Number of entries in the id-to-path index, exposed for tests so they
    /// can assert that elements which skip hit testing are still routable
    /// (capture / session holder dispatch reads the id index, not the
    /// spatial R-tree).
    #[cfg(test)]
    pub(crate) fn id_to_path_len(&self) -> usize {
        self.id_to_path.len()
    }

    /// Entry counts for the private raw translation indices.
    #[cfg(any(test, feature = "test-introspection"))]
    pub fn translated_spatial_entry_counts(&self) -> (usize, usize) {
        (
            self.translated_spatial_index.len(),
            self.translated_passive_hover_index.len(),
        )
    }

    #[cfg(test)]
    pub(crate) fn sole_translated_subtree_root_id(&self) -> Option<ElementId> {
        (self.translated_subtrees.len() == 1).then(|| self.translated_subtrees[0].root_id)
    }

    #[cfg(test)]
    pub(crate) fn pending_translation_for_id(&self, id: ElementId) -> Option<Point> {
        let path = self.id_to_path.get(&id)?;
        let group = self.translation_group_for_path(path)?;
        Some(effective_translation_for_group_root(
            &self.translated_subtrees,
            &self.translated_subtrees[group].root_path,
        ))
    }

    /// Return the innermost scene scope containing an element path.
    pub(super) fn scene_id_for_path(&self, path: &[usize]) -> Option<SceneId> {
        let mut current = self.reconciler.root()?;
        let mut scene_id = current.scene_scope_id();

        for &idx in path {
            current = current.children().get(idx)?.as_ref();
            if let Some(id) = current.scene_scope_id() {
                scene_id = Some(id);
            }
        }

        scene_id
    }

    /// Return the innermost scene scope whose laid-out bounds contain `pos`.
    ///
    /// This intentionally does not require the scene or its descendants to
    /// participate in pointer hit-testing. Clicking a passive scene surface
    /// still makes that scene the contextual scene for keyboard commands.
    pub(super) fn scene_id_at_position(&self, pos: Point) -> Option<SceneId> {
        // A scene walk combines topology with cached child bounds. While the
        // reconciled tree awaits layout, callers that already have a retained
        // hit fall back to `scene_id_for_path`; callers with no hit leave the
        // contextual scene unset rather than selecting one from mixed epochs.
        if !self.live_tree_spatial_geometry_is_sound() {
            return None;
        }
        let root = self.reconciler.root()?;
        Self::scene_id_at_position_recursive(root, self.root_bounds, pos, None)
    }

    pub(super) fn scene_scope_exists(&self, scene_id: &SceneId) -> bool {
        self.reconciler
            .root()
            .is_some_and(|root| Self::scene_scope_exists_recursive(root, scene_id))
    }

    pub(super) fn unique_scene_scope_id(&self) -> Option<SceneId> {
        let mut unique = None;
        let root = self.reconciler.root()?;
        if !Self::collect_unique_scene_scope_id(root, &mut unique) {
            return None;
        }
        unique
    }

    pub(super) fn unique_scene_activation_id(&self) -> Option<SceneId> {
        let mut unique = None;
        let root = self.reconciler.root()?;
        if !Self::collect_unique_scene_activation_id(root, &mut unique) {
            return None;
        }
        unique
    }

    /// Refresh only the `id_to_path` map without touching either spatial
    /// index.
    ///
    /// Used both after a tree rebuild awaiting layout and after completed
    /// layout. In the former window, geometry still belongs to the previous
    /// spatial frame; in the latter, geometry is current but R-tree rebuilding
    /// remains deferred. Capture/focus/session routing receives fresh paths in
    /// both cases.
    ///
    /// `id_to_bounds` is intentionally not touched here: it describes the
    /// last indexed frame. [`ViewContainer::element_bounds`] walks live cached
    /// bounds while that index is stale and returns `None` while topology
    /// awaits layout. Positional event routing materializes the index before
    /// outside-press blur consumes it.
    pub(super) fn refresh_id_to_path(&mut self) {
        let _ = self.refresh_id_to_path_detecting_changes();
    }

    /// Refresh routing identities and report whether the live topology differs
    /// from the previously indexed or censused frame.
    ///
    /// This catches lossy custom containers that mutate child lists while
    /// reporting only `ContentChanged`, so `structural_version` alone would
    /// leave cached child slots looking topology-compatible. The check is
    /// folded into the id-path walk already required after reconciliation.
    pub(super) fn refresh_id_to_path_detecting_changes(&mut self) -> bool {
        let mut scratch = std::mem::take(&mut self.spatial_scratch);
        let previous_len = self.id_to_path.len();
        scratch.live_ids.clear();
        self.spatial_path.clear();
        let mut changed = if let Some(root) = self.reconciler.root() {
            Self::collect_live_id_to_path(
                root,
                &mut self.spatial_path,
                &mut self.id_to_path,
                &mut scratch.live_ids,
            )
        } else {
            previous_len != 0
        };
        self.id_to_path
            .retain(|id, _| scratch.live_ids.contains(id));
        changed |= self.id_to_path.len() != previous_len;
        self.spatial_path.clear();
        self.spatial_scratch = scratch;
        changed
    }

    /// Look up an element's absolute bounds by ID, if known from the
    /// last spatial-index rebuild.
    #[inline]
    pub(super) fn bounds_for_id(&self, id: ElementId) -> Option<Rect> {
        self.id_to_bounds.get(&id).copied()
    }

    /// Mark the cached spatial geometry stale without a rigid-translation
    /// attribution. A laid-out tree uses the sound exact-tree fallback; a tree
    /// already awaiting layout continues to reject positional queries.
    pub(super) fn mark_spatial_geometry_unknown(&mut self) {
        self.layout_changed_since_last_index_rebuild = true;
        self.spatial_change_is_translations = false;
        self.translated_subtrees.clear();
    }

    /// Record that reconciliation installed topology whose cached child bounds
    /// have not been assigned by layout. Neither the mixed live tree nor an
    /// index with pre-reconcile participation contracts is trusted, so
    /// positional queries miss until layout.
    pub(super) fn mark_spatial_tree_awaiting_layout(&mut self) {
        self.spatial_geometry_authority = SpatialGeometryAuthority::AwaitingLayout;
        self.spatial_change_is_translations = false;
        self.translated_subtrees.clear();
    }

    #[inline]
    pub(super) fn live_tree_spatial_geometry_is_sound(&self) -> bool {
        self.spatial_geometry_authority == SpatialGeometryAuthority::LiveTree
    }

    #[inline]
    pub(super) fn authoritative_spatial_geometry_is_available(&self) -> bool {
        self.spatial_geometry_authority != SpatialGeometryAuthority::AwaitingLayout
    }

    /// Complete an already-pending layout before an identity-latched owner
    /// receives holder/capture bounds.
    ///
    /// Sessions and pointer capture must survive reconciliation by identity,
    /// but resolving a current path through pre-layout child slots would expose
    /// mixed geometry. This rare boundary pays the pending layout synchronously;
    /// ordinary live-tree stale-index frames remain lazy.
    pub(super) fn complete_pending_layout_for_identity_geometry(&mut self) -> bool {
        if !self.live_tree_spatial_geometry_is_sound() && self.needs_layout {
            self.layout();
        }
        self.live_tree_spatial_geometry_is_sound()
    }

    /// Register one framework-attributed rigid translation rooted at a child
    /// that its parent declares as a rigid-translation subtree. Returns false
    /// when identity/topology/declaration cannot be proven, in which case the
    /// caller must use [`Self::mark_spatial_geometry_unknown`].
    pub(super) fn register_translated_subtree(&mut self, translation: TranslatedSubtree) -> bool {
        if !self.live_tree_spatial_geometry_is_sound() {
            return false;
        }
        if self.layout_changed_since_last_index_rebuild && !self.spatial_change_is_translations {
            return false;
        }
        if !translation.delta.x.is_finite() || !translation.delta.y.is_finite() {
            return false;
        }
        if self.cached_structural_version != Some(self.reconciler.structural_version()) {
            return false;
        }
        let Some(root_path) = self.id_to_path.get(&translation.root_id).cloned() else {
            return false;
        };
        if self.live_id_at_path(&root_path) != Some(translation.root_id) {
            return false;
        }
        if !self.is_declared_translation_root_path(&root_path) {
            return false;
        }
        if let Some(existing) = self
            .translated_subtrees
            .iter_mut()
            .find(|entry| entry.root_id == translation.root_id)
        {
            existing.root_path = root_path;
            existing.delta = Point::new(
                existing.delta.x + translation.delta.x,
                existing.delta.y + translation.delta.y,
            );
        } else {
            self.translated_subtrees.push(SpatialTranslation {
                root_id: translation.root_id,
                root_path,
                delta: translation.delta,
            });
        }

        if self.translated_subtrees.iter().any(|entry| {
            !entry.delta.x.is_finite()
                || !entry.delta.y.is_finite()
                || self.live_id_at_path(&entry.root_path) != Some(entry.root_id)
        }) {
            return false;
        }
        self.translated_subtrees
            .retain(|entry| entry.delta != Point::ZERO);
        self.layout_changed_since_last_index_rebuild = !self.translated_subtrees.is_empty();
        self.spatial_change_is_translations = !self.translated_subtrees.is_empty();
        true
    }

    fn live_id_at_path(&self, path: &[usize]) -> Option<ElementId> {
        let mut element = self.reconciler.root()?;
        for &index in path {
            element = element.children().get(index)?.as_ref();
        }
        Some(element.element_id())
    }

    /// Verify that `path` is exactly the child selected by its parent's
    /// `rigid_translation_child_index` declaration. This prevents an
    /// attributed outcome from turning an arbitrary live element into a raw
    /// translated subtree without a matching collection-time declaration.
    fn is_declared_translation_root_path(&self, path: &[usize]) -> bool {
        let Some((&child_index, parent_path)) = path.split_last() else {
            return false;
        };
        let Some(mut parent) = self.reconciler.root() else {
            return false;
        };
        for &index in parent_path {
            let Some(child) = parent.children().get(index) else {
                return false;
            };
            parent = child.as_ref();
        }
        parent.rigid_translation_child_index() == Some(child_index)
    }

    /// Return the shared path allocation for `id`, replacing a stale path
    /// when layout-time recycling moved the live element to another slot.
    /// Unchanged paths retain their existing `Arc` and allocate nothing.
    fn intern_id_path(
        id: ElementId,
        path: &[usize],
        id_to_path: &mut FxHashMap<ElementId, Arc<[usize]>>,
    ) -> Arc<[usize]> {
        if let Some(existing) = id_to_path.get(&id)
            && existing.as_ref() == path
        {
            return Arc::clone(existing);
        }
        let path: Arc<[usize]> = Arc::from(path);
        id_to_path.insert(id, Arc::clone(&path));
        path
    }

    /// Id-only live-tree census used both by the post-layout routing refresh
    /// and when hit-testing deliberately prunes at a transparent or semantic
    /// boundary. Every element participates regardless of hit-test behavior:
    /// capture, session holders, focus restoration, and accessibility all need
    /// current identity paths. The liveness set also removes ids recycled by a
    /// layout-time virtualizer without rebuilding either spatial R-tree.
    fn collect_live_id_to_path(
        element: &dyn AnyElement,
        path: &mut Vec<usize>,
        id_to_path: &mut FxHashMap<ElementId, Arc<[usize]>>,
        live_ids: &mut FxHashSet<ElementId>,
    ) -> bool {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_routing_walk_visit();
        let id = element.element_id();
        live_ids.insert(id);
        let mut changed = id_to_path
            .get(&id)
            .is_none_or(|existing| existing.as_ref() != path.as_slice());
        let _ = Self::intern_id_path(id, path, id_to_path);
        for (i, child) in element.children().iter().enumerate() {
            path.push(i);
            changed |= Self::collect_live_id_to_path(child.as_ref(), path, id_to_path, live_ids);
            path.pop();
        }
        changed
    }

    /// Rebuild the spatial index from the element tree.
    ///
    /// Called for the initial spatial frame and lazily before indexed
    /// positional queries to enable O(log n) hit-testing. Also rebuilds
    /// the `id_to_path` map (used by capture and session-holder routing
    /// to resolve any element id back to its current path). The unified
    /// `spatial_index` is capability-tagged: each entry carries
    /// `HitCaps`, so click hit-testing filters `CLICK` and pointer-signal
    /// (scroll) hit-testing filters `SCROLL | OPAQUE` via
    /// `query_point_with_caps` over the *same* R-tree. The passive-hover
    /// index stays separate. The two ordinary indices share one pre-order DFS
    /// walk. That walk also collects compact, unclipped candidates into two
    /// private raw indices only below declared rigid-translation children.
    ///
    /// Private raw indices are rebuilt only when populated; trees without a
    /// rigid-translation child pay neither storage nor metrics work for them.
    ///
    /// Phase 1.2 cache (outer gate): returns early when neither the
    /// reconciler's `structural_version` nor
    /// `layout_changed_since_last_index_rebuild` indicates a change
    /// since the previous rebuild — all spatial trees plus `id_to_path`
    /// / `id_to_bounds` maps are still valid. Layout-bounds invalidation
    /// is conservative: every layout pass flips
    /// `layout_changed_since_last_index_rebuild = true` so the next call
    /// re-walks the tree.
    ///
    /// Inner skip: charts run layout every frame, so the outer gate
    /// falls through constantly even though the interactive element
    /// bounds are stationary. After re-walking, we compare the
    /// freshly-collected entry sets against the ones currently backing
    /// the R-trees and skip every `bulk_load` call when they are
    /// byte-identical. The walk itself is allocation-light: entry
    /// vectors and the traversal path buffer are reused, and when the
    /// topology is unchanged each element's path `Arc` is cloned from
    /// `id_to_path` (a refcount bump) rather than reconstructed.
    ///
    /// Correctness: `structural_version` is sufficient for deciding whether
    /// unchanged spatial entry sets can keep their R-trees, but not for
    /// routing identity: virtualized containers can recycle realized children
    /// during layout without touching the reconciler. Every walk therefore
    /// verifies/replaces changed paths and prunes ids not present in the live
    /// tree. Unchanged paths reuse their `Arc`, and the liveness set retains
    /// capacity, so stationary frames remain allocation-light.
    pub(super) fn rebuild_spatial_index(&mut self) {
        // Reconciliation may already have installed new child identities while
        // their cached positional slots still belong to the previous layout.
        // Never turn that mixed tree into an authoritative spatial frame.
        if !self.live_tree_spatial_geometry_is_sound() {
            return;
        }

        let current_structural_version = self.reconciler.structural_version();
        if self.cached_structural_version == Some(current_structural_version)
            && !self.layout_changed_since_last_index_rebuild
        {
            // Cache hit: tree topology unchanged and no layout-bounds
            // shift has occurred since the last rebuild. The two
            // R-trees plus id_to_path / id_to_bounds maps remain valid.
            return;
        }

        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.spatial_index_rebuild_invocations =
                self.spatial_index_rebuild_invocations.wrapping_add(1);
        }

        // `structural_version` matching the cached one means the tree
        // topology is unchanged: every element's path is identical, so
        // `id_to_path` is already correct and the walk can reuse path
        // `Arc`s by refcount. A mismatch means a structural mutation —
        // rebuild the path map from scratch.
        let topology_unchanged = self.cached_structural_version == Some(current_structural_version);

        // Take the reusable buffers out so the walk can borrow `self`
        // (reconciler, spatial_path, id maps) freely. `mem::take` swaps
        // in empty vectors (no allocation); we restore the populated
        // struct at the end of the call.
        let mut scratch = std::mem::take(&mut self.spatial_scratch);

        if !topology_unchanged {
            self.id_to_path.clear();
        }
        // id_to_bounds is rebuilt every walk (cheap: clear keeps
        // capacity, values are Copy) so it never drifts under the skip.
        self.id_to_bounds.clear();
        scratch.live_ids.clear();

        // Collect the unified (capability-tagged) entries into the
        // `_next` buffer. It is cleared first so capacity carries over.
        scratch.interactive_next.clear();
        scratch.translated_interactive_next.clear();
        self.spatial_path.clear();
        if let Some(root) = self.reconciler.root() {
            let mut z_order = 0u32;
            Self::collect_spatial_entries(
                root,
                self.root_bounds,
                None,
                false,
                &mut self.spatial_path,
                &mut z_order,
                &mut scratch.interactive_next,
                &mut scratch.translated_interactive_next,
                &mut self.id_to_path,
                &mut self.id_to_bounds,
                &mut scratch.live_ids,
            );
        }
        // Layout-time virtualization is invisible to structural_version. The
        // walk above is the authoritative live-tree census: drop recycled ids
        // so capture releases and session holder lookup cannot resolve a stale
        // path to whichever child now occupies the old slot.
        self.id_to_path
            .retain(|id, _| scratch.live_ids.contains(id));

        scratch.passive_next.clear();
        scratch.translated_passive_next.clear();
        self.spatial_path.clear();
        if let Some(root) = self.reconciler.root() {
            let mut z_order = 0u32;
            Self::collect_passive_hover_entries(
                root,
                self.root_bounds,
                None,
                false,
                &mut self.spatial_path,
                &mut z_order,
                &mut scratch.passive_next,
                &mut scratch.translated_passive_next,
                &self.id_to_path,
                topology_unchanged,
            );
        }

        #[cfg(any(test, feature = "test-introspection"))]
        if std::env::var("KUI_DEBUG_SPATIAL").is_ok() {
            for e in &scratch.interactive_next {
                eprintln!(
                    "[kui-spatial] id={:?} caps={:?} z={} bounds={:?} path={:?}",
                    e.id, e.caps, e.z_order, e.bounds, e.path
                );
            }
        }

        // Skip all `bulk_load` calls when the topology is
        // unchanged AND every freshly-collected entry set is identical
        // to the set already backing its R-tree. Any difference
        // (bounds shift, add/remove, z-order, participation, path)
        // forces a full rebuild — we never skip on a partial match.
        let entries_unchanged = topology_unchanged
            && scratch.interactive_next == scratch.interactive_current
            && scratch.translated_interactive_next == scratch.translated_interactive_current
            && scratch.passive_next == scratch.passive_current
            && scratch.translated_passive_next == scratch.translated_passive_current;

        if !entries_unchanged {
            self.spatial_index.rebuild(&scratch.interactive_next);
            if !scratch.translated_interactive_next.is_empty()
                || !self.translated_spatial_index.is_empty()
            {
                self.translated_spatial_index
                    .rebuild(&scratch.translated_interactive_next);
            }
            self.passive_hover_index.rebuild(&scratch.passive_next);
            if !scratch.translated_passive_next.is_empty()
                || !self.translated_passive_hover_index.is_empty()
            {
                self.translated_passive_hover_index
                    .rebuild(&scratch.translated_passive_next);
            }
            // Promote the freshly-collected sets to the comparison
            // mirror for the next frame. Swap (not clone) so the old
            // `_current` buffers become the reusable `_next` buffers.
            std::mem::swap(
                &mut scratch.interactive_current,
                &mut scratch.interactive_next,
            );
            std::mem::swap(
                &mut scratch.translated_interactive_current,
                &mut scratch.translated_interactive_next,
            );
            std::mem::swap(&mut scratch.passive_current, &mut scratch.passive_next);
            std::mem::swap(
                &mut scratch.translated_passive_current,
                &mut scratch.translated_passive_next,
            );

            #[cfg(any(test, feature = "test-introspection"))]
            {
                self.spatial_index_bulk_rebuilds = self.spatial_index_bulk_rebuilds.wrapping_add(1);
            }
        }

        // Restore the buffers for reuse next frame.
        self.spatial_scratch = scratch;

        // Record what we just rebuilt against — the next call hits the
        // outer cache iff `structural_version` matches and no layout
        // pass has flipped the bounds-changed flag back to true.
        self.cached_structural_version = Some(current_structural_version);
        self.layout_changed_since_last_index_rebuild = false;
        self.translated_subtrees.clear();
        self.spatial_change_is_translations = false;
    }

    /// Recursively collect spatial entries from the element tree.
    ///
    /// Uses pre-order depth-first traversal for z-order (painter's algorithm).
    /// The `absolute_bounds` parameter is the element's bounds in window coordinates.
    ///
    /// Elements with a non-zero `hit_test_margin()` get expanded bounds in the
    /// spatial index for more forgiving hit detection (e.g., resize handles).
    ///
    /// `clip` is the intersection of every `clips_content()` ancestor's
    /// absolute bounds (`None` = unclipped, audit C-013). Each entry's
    /// visible bounds are clamped to it — margin included, clip wins — so
    /// visually clipped-away content cannot out-z-order visible UI through an
    /// ordinary query. Only descendants of a declared rigid-translation child
    /// retain their unclipped raw envelope; every raw candidate is revalidated
    /// against live identity, bounds, capability, and clip before delivery.
    /// Other fully clipped elements keep no entry and still consume their z
    /// slot, preserving active/passive painter order without inflating layout-
    /// driven virtualizers' spatial trees.
    ///
    /// Each visible element contributes at most one entry to the ordinary
    /// unified index, tagged with the [`HitCaps`] it participates in
    /// (CLICK / SCROLL / OPAQUE). The click query later filters
    /// `HitCaps::CLICK`; the scroll query filters `SCROLL | OPAQUE`.
    /// Folding what used to be two separate R-trees (interactive +
    /// signal) into one capability-tagged index is sound because both
    /// shared the pre-order DFS z-order numbering (a later sibling
    /// subtree wins on overlap) and both stopped descending at semantic
    /// boundaries. Elements below a rigid-translation child additionally
    /// contribute one compact unclipped entry to the private raw index.
    ///
    /// Also populates:
    /// * `id_to_path` for *every* element (regardless of hit-test
    ///   participation) so capture / session-holder routing can resolve any id;
    /// * `id_to_bounds` for the subset that participates in hit-testing
    ///   (outside-press blur uses it as a strict containment test and only
    ///   cares about real pointer targets).
    #[allow(clippy::too_many_arguments)]
    fn collect_spatial_entries(
        element: &dyn AnyElement,
        absolute_bounds: Rect,
        clip: Option<Rect>,
        collect_translated_raw: bool,
        path: &mut Vec<usize>,
        z_order: &mut u32,
        entries: &mut Vec<SpatialEntry>,
        translated_entries: &mut Vec<SpatialEntry>,
        id_to_path: &mut FxHashMap<ElementId, Arc<[usize]>>,
        id_to_bounds: &mut FxHashMap<ElementId, Rect>,
        live_ids: &mut FxHashSet<ElementId>,
    ) {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_spatial_walk_visit();
        let id = element.element_id();
        live_ids.insert(id);

        if element.hit_test_transparent() {
            // Hit-test-transparent subtree (audit C-011: `.hidden()`,
            // `.allows_hit_testing(false)`): neither this element nor
            // any descendant becomes a pointer target, so clicks and
            // hover pass through to whatever is spatially behind.
            // Consumes exactly ONE z slot (self, no descendants) —
            // `collect_passive_hover_entries` mirrors this so the two
            // walks' z sequences stay in lock-step. Routing identity is
            // universal (audit G4): fill `id_to_path` for self and the
            // pruned subtree so capture / session-holder /
            // focus-restore lookups still resolve. `id_to_bounds` is
            // deliberately skipped — the subtree is not a pointer
            // target, so outside-press blur must treat it as absent.
            let _ = Self::intern_id_path(id, path, id_to_path);
            *z_order += 1;
            for (i, child) in element.children().iter().enumerate() {
                path.push(i);
                let _ = Self::collect_live_id_to_path(child.as_ref(), path, id_to_path, live_ids);
                path.pop();
            }
            return;
        }

        // Resolve this element's path as a shared `Arc<[usize]>`, built
        // once and reused across `id_to_path` and both entry vectors.
        //
        // Reuse the existing `Arc` when this id still occupies the same path.
        // A fresh or shifted id gets a new path allocation. This per-entry
        // verification is required even when structural_version is unchanged:
        // layout-time virtualizers can materialize or recycle children outside
        // reconciler bookkeeping.
        let path_arc = Self::intern_id_path(id, path, id_to_path);
        // Compute the hit-test-margin-expanded bounds once and reuse it
        // for whichever capabilities this element carries. Pointer-signal
        // targets share the same expanded bounds as click targets — a
        // strict UX improvement (margin only expands the test region).
        //
        // The margin is per-side (`EdgeInsets`) since ADR-017; uniform
        // expansion is recovered by `EdgeInsets::all(value)`. Each side
        // is applied independently so an element can opt into a wide
        // hit region on one edge (resize handle, asymmetric tooltip
        // anchor) without ballooning the orthogonal axes.
        let margin = element.hit_test_margin();
        let hit_bounds = if !margin.is_zero() {
            Rect::from_xywh(
                absolute_bounds.origin.x - margin.left,
                absolute_bounds.origin.y - margin.top,
                absolute_bounds.width() + margin.left + margin.right,
                absolute_bounds.height() + margin.top + margin.bottom,
            )
        } else {
            absolute_bounds
        };

        // Compute this element's hit capabilities and add ONE entry to the
        // unified spatial index if it has any. The click query filters CLICK;
        // the scroll query filters SCROLL | OPAQUE. (Replaces the previous
        // separate interactive + signal indices.)
        let mut caps = HitCaps::NONE;
        if element.participates_in_hit_testing() {
            caps.insert(HitCaps::CLICK);
            // Store unexpanded `absolute_bounds` rather than `hit_bounds`:
            // outside-press blur is a strict containment test, and we
            // intentionally exclude the forgiving hit-test margin from it.
            id_to_bounds.insert(id, absolute_bounds);
        }
        // Pointer-signal participation is a *separate* gate from
        // hit-testing (see `Element::participates_in_pointer_signals`).
        // Plain passive drawing surfaces (`participates_in_hit_testing`
        // == false) can still opt into wheel/trackpad input without
        // becoming click targets, and the inverse holds too.
        if element.participates_in_pointer_signals() {
            caps.insert(HitCaps::SCROLL);
        }
        if element.occludes_pointer_signals() {
            caps.insert(HitCaps::OPAQUE);
        }
        if !caps.is_empty() {
            // Clamp the stored hit region to the ancestor clip (audit
            // C-013): a partially clipped element is hittable on its
            // visible part only. A declared rigid-translation subtree retains
            // fully clipped raw entries; ordinary queries cannot observe them.
            if let Some(visible_bounds) = Self::clip_hit_bounds(hit_bounds, clip) {
                entries.push(SpatialEntry::with_caps(
                    id,
                    visible_bounds,
                    Arc::clone(&path_arc),
                    *z_order,
                    caps,
                ));
            }
            if collect_translated_raw {
                translated_entries.push(SpatialEntry::with_caps(
                    id,
                    hit_bounds,
                    Arc::clone(&path_arc),
                    *z_order,
                    caps,
                ));
            }
        }
        *z_order += 1;

        if element.is_semantic_boundary() {
            // Boundaries hide descendants from hit testing — no spatial
            // entries, and no z-order consumption (keeps the z sequence
            // identical to the passive-hover walk, which also stops
            // here). Routing identity is universal though (audit G4):
            // fill `id_to_path` for the hidden subtree with the
            // ids-only walk so capture / session-holder / focus-restore
            // lookups resolve elements INSIDE the control.
            for (i, child) in element.children().iter().enumerate() {
                path.push(i);
                let _ = Self::collect_live_id_to_path(child.as_ref(), path, id_to_path, live_ids);
                path.pop();
            }
            return;
        }

        // Recurse into children. A `clips_content()` element narrows the
        // clip to its own bounds for the whole subtree (audit C-013);
        // the walk still descends even when the narrowed clip is empty
        // so `id_to_path` stays universal and z numbering stays in
        // lock-step with the passive walk.
        let child_clip = Self::child_clip_for(element, absolute_bounds, clip);
        let child_bounds_cache = element.cached_child_bounds();
        for (i, child) in element.children().iter().enumerate() {
            // Child bounds from cache are in LOCAL coordinates (relative to this element)
            let local_child_bounds = child_bounds_cache.get(i).copied().unwrap_or(Rect::ZERO);

            // Convert to absolute coordinates
            let child_absolute_bounds = Rect::new(
                Point::new(
                    absolute_bounds.origin.x + local_child_bounds.origin.x,
                    absolute_bounds.origin.y + local_child_bounds.origin.y,
                ),
                local_child_bounds.size,
            );

            path.push(i);
            Self::collect_spatial_entries(
                child.as_ref(),
                child_absolute_bounds,
                child_clip,
                collect_translated_raw || element.rigid_translation_child_index() == Some(i),
                path,
                z_order,
                entries,
                translated_entries,
                id_to_path,
                id_to_bounds,
                live_ids,
            );
            path.pop();
        }
    }

    /// Clamp a (possibly margin-expanded) hit region to the ancestor
    /// clip. `None` clip = unclipped; `None` result = fully clipped
    /// out, no spatial entry (audit C-013).
    #[inline]
    fn clip_hit_bounds(hit_bounds: Rect, clip: Option<Rect>) -> Option<Rect> {
        match clip {
            Some(c) => c.intersection(&hit_bounds),
            None => Some(hit_bounds),
        }
    }

    /// Clip rect to hand this element's children (audit C-013): the
    /// inherited clip, narrowed to `absolute_bounds` when the element
    /// visually clips its content. A disjoint narrowing collapses to
    /// `Rect::ZERO` — a degenerate rect whose `intersection` with
    /// anything is `None`, so every descendant entry is skipped while
    /// the walk itself continues (routing identity + z lock-step).
    #[inline]
    fn child_clip_for(
        element: &dyn AnyElement,
        absolute_bounds: Rect,
        clip: Option<Rect>,
    ) -> Option<Rect> {
        if element.clips_content() {
            Some(match clip {
                Some(c) => c.intersection(&absolute_bounds).unwrap_or(Rect::ZERO),
                None => absolute_bounds,
            })
        } else {
            clip
        }
    }

    /// Recursively collect passive hover entries from the element tree.
    ///
    /// Passive hover entries observe pointer enter/leave for overlay anchors
    /// like tooltips without becoming the interactive hit-test target used for
    /// clicks, gestures, focus, or cursor resolution.
    ///
    /// `clip` mirrors `collect_spatial_entries` (audit C-013): a
    /// tooltip anchor scrolled out of its `ScrollView` must not keep
    /// arming hover at its virtual position.
    #[allow(clippy::too_many_arguments)]
    fn collect_passive_hover_entries(
        element: &dyn AnyElement,
        absolute_bounds: Rect,
        clip: Option<Rect>,
        collect_translated_raw: bool,
        path: &mut Vec<usize>,
        z_order: &mut u32,
        entries: &mut Vec<SpatialEntry>,
        translated_entries: &mut Vec<SpatialEntry>,
        id_to_path: &FxHashMap<ElementId, Arc<[usize]>>,
        topology_unchanged: bool,
    ) {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_spatial_walk_visit();
        if element.hit_test_transparent() {
            // Mirror of the `collect_spatial_entries` prune (audit
            // C-011): a hit-test-transparent subtree observes no
            // passive hover either (a hidden tooltip anchor must not
            // arm). Consumes exactly ONE z slot to keep the two walks'
            // z sequences in lock-step.
            *z_order += 1;
            return;
        }
        if element.participates_in_passive_hover_hit_testing() {
            // See `collect_spatial_entries` for the per-side margin
            // rationale (ADR-017).
            let margin = element.hit_test_margin();
            let hit_bounds = if !margin.is_zero() {
                Rect::from_xywh(
                    absolute_bounds.origin.x - margin.left,
                    absolute_bounds.origin.y - margin.top,
                    absolute_bounds.width() + margin.left + margin.right,
                    absolute_bounds.height() + margin.top + margin.bottom,
                )
            } else {
                absolute_bounds
            };
            let id = element.element_id();
            // Reuse the shared path `Arc` populated by
            // `collect_spatial_entries` (every element is in
            // `id_to_path`) when the topology is unchanged, so a passive
            // hover entry costs a refcount bump rather than a fresh path
            // allocation. Falls back to constructing one if absent.
            // Same clip clamp as the interactive walk (audit C-013). A
            // declared rigid-translation subtree retains fully clipped raw
            // anchors so one entering the viewport is discoverable before the
            // next frame.
            let path_arc: Arc<[usize]> = if topology_unchanged {
                id_to_path
                    .get(&id)
                    .cloned()
                    .unwrap_or_else(|| Arc::from(path.as_slice()))
            } else {
                Arc::from(path.as_slice())
            };
            if let Some(visible_bounds) = Self::clip_hit_bounds(hit_bounds, clip) {
                entries.push(SpatialEntry::new(
                    id,
                    visible_bounds,
                    Arc::clone(&path_arc),
                    *z_order,
                ));
            }
            if collect_translated_raw {
                translated_entries.push(SpatialEntry::new(id, hit_bounds, path_arc, *z_order));
            }
        }
        *z_order += 1;

        if !element.allows_passive_hover_descendant_hit_testing() {
            return;
        }

        let child_clip = Self::child_clip_for(element, absolute_bounds, clip);
        let child_bounds_cache = element.cached_child_bounds();
        for (i, child) in element.children().iter().enumerate() {
            let local_child_bounds = child_bounds_cache.get(i).copied().unwrap_or(Rect::ZERO);
            let child_absolute_bounds = Rect::new(
                Point::new(
                    absolute_bounds.origin.x + local_child_bounds.origin.x,
                    absolute_bounds.origin.y + local_child_bounds.origin.y,
                ),
                local_child_bounds.size,
            );

            path.push(i);
            Self::collect_passive_hover_entries(
                child.as_ref(),
                child_absolute_bounds,
                child_clip,
                collect_translated_raw || element.rigid_translation_child_index() == Some(i),
                path,
                z_order,
                entries,
                translated_entries,
                id_to_path,
                topology_unchanged,
            );
            path.pop();
        }
    }

    fn scene_id_at_position_recursive(
        element: &dyn AnyElement,
        absolute_bounds: Rect,
        pos: Point,
        inherited_scene_id: Option<SceneId>,
    ) -> Option<SceneId> {
        if !absolute_bounds.contains(pos) {
            return None;
        }

        let scene_id = element.scene_scope_id().or(inherited_scene_id);
        if element.is_semantic_boundary() {
            return scene_id;
        }

        let child_bounds_cache = element.cached_child_bounds();
        for (index, child) in element.children().iter().enumerate().rev() {
            let local_child_bounds = child_bounds_cache.get(index).copied().unwrap_or(Rect::ZERO);
            let child_absolute_bounds = Rect::new(
                Point::new(
                    absolute_bounds.origin.x + local_child_bounds.origin.x,
                    absolute_bounds.origin.y + local_child_bounds.origin.y,
                ),
                local_child_bounds.size,
            );
            if let Some(found) = Self::scene_id_at_position_recursive(
                child.as_ref(),
                child_absolute_bounds,
                pos,
                scene_id.clone(),
            ) {
                return Some(found);
            }
        }

        scene_id
    }

    fn scene_scope_exists_recursive(element: &dyn AnyElement, scene_id: &SceneId) -> bool {
        if element
            .scene_scope_id()
            .as_ref()
            .is_some_and(|candidate| candidate == scene_id)
        {
            return true;
        }

        if element.is_semantic_boundary() {
            return false;
        }

        element
            .children()
            .iter()
            .any(|child| Self::scene_scope_exists_recursive(child.as_ref(), scene_id))
    }

    fn collect_unique_scene_scope_id(
        element: &dyn AnyElement,
        unique: &mut Option<SceneId>,
    ) -> bool {
        if let Some(scene_id) = element.scene_scope_id() {
            if unique
                .as_ref()
                .is_some_and(|existing| existing != &scene_id)
            {
                return false;
            }
            *unique = Some(scene_id);
        }

        if element.is_semantic_boundary() {
            return true;
        }

        element
            .children()
            .iter()
            .all(|child| Self::collect_unique_scene_scope_id(child.as_ref(), unique))
    }

    fn collect_unique_scene_activation_id(
        element: &dyn AnyElement,
        unique: &mut Option<SceneId>,
    ) -> bool {
        if let Some(scene_id) = element.scene_activation_id() {
            if unique
                .as_ref()
                .is_some_and(|existing| existing != &scene_id)
            {
                return false;
            }
            *unique = Some(scene_id);
        }

        if element.is_semantic_boundary() {
            return true;
        }

        element
            .children()
            .iter()
            .all(|child| Self::collect_unique_scene_activation_id(child.as_ref(), unique))
    }

    /// Hit-test to find the topmost interactive element at a position.
    ///
    /// Uses the R-tree spatial index for O(log n) queries when available,
    /// falling back to recursive traversal if the index is empty.
    pub(super) fn hit_test_interactive(&self, pos: Point) -> Option<HitTestResult<'_>> {
        profiling::scope!("hit_test_interactive");
        if self.spatial_geometry_authority == SpatialGeometryAuthority::AwaitingLayout {
            return None;
        }
        if self.layout_changed_since_last_index_rebuild {
            return self.hit_test_interactive_current_geometry(pos);
        }
        // Try the spatial index first (O(log n))
        // Note: spatial index stores absolute bounds, so hit-testing works correctly
        if !self.spatial_index.is_empty() {
            if let Some(entry) = self
                .spatial_index
                .query_point_with_caps(pos, HitCaps::CLICK)
            {
                return Some(HitTestResult {
                    id: entry.id,
                    path: HitTestPath::Borrowed(&entry.path),
                });
            }
            return None;
        }

        self.hit_test_tree(pos, FreshHitKind::Interactive)
    }

    /// Fresh tree-walk hit test that deliberately bypasses the cached R-tree.
    /// Offset-only scrolling updates element child bounds synchronously but
    /// defers the expensive spatial-index rebuild until the next positional
    /// event. This walk keeps stationary-pointer hover/cursor state correct in
    /// the meantime without rebuilding the spatial indices and every id map.
    pub(super) fn hit_test_interactive_tree(&self, pos: Point) -> Option<HitTestResult<'static>> {
        self.hit_test_tree(pos, FreshHitKind::Interactive)
    }

    /// Query current geometry while the cached index is stale. Rigid
    /// attributed translations use bounded raw-index lookups; unknown
    /// mutations retain the conservative tree walk.
    pub(super) fn hit_test_interactive_current_geometry(
        &self,
        pos: Point,
    ) -> Option<HitTestResult<'static>> {
        if self.spatial_change_is_translations {
            self.hit_test_translated_spatial(pos, FreshHitKind::Interactive)
        } else {
            self.hit_test_interactive_tree(pos)
        }
    }

    /// Hit-test to find the topmost passive hover anchor at a position.
    pub(super) fn hit_test_passive_hover(&self, pos: Point) -> Option<HitTestResult<'_>> {
        if self.spatial_geometry_authority == SpatialGeometryAuthority::AwaitingLayout {
            return None;
        }
        if self.layout_changed_since_last_index_rebuild {
            return self.hit_test_passive_hover_current_geometry(pos);
        }
        if !self.passive_hover_index.is_empty() {
            if let Some(entry) = self.passive_hover_index.query_point(pos) {
                return Some(HitTestResult {
                    id: entry.id,
                    path: HitTestPath::Borrowed(&entry.path),
                });
            }
            return None;
        }

        self.hit_test_tree(pos, FreshHitKind::PassiveHover)
    }

    /// Fresh passive-hover query matching the passive R-tree's margin, clip,
    /// overflow, and descendant-participation semantics exactly.
    pub(super) fn hit_test_passive_hover_tree(&self, pos: Point) -> Option<HitTestResult<'static>> {
        self.hit_test_tree(pos, FreshHitKind::PassiveHover)
    }

    pub(super) fn hit_test_passive_hover_current_geometry(
        &self,
        pos: Point,
    ) -> Option<HitTestResult<'static>> {
        if self.spatial_change_is_translations {
            self.hit_test_translated_spatial(pos, FreshHitKind::PassiveHover)
        } else {
            self.hit_test_passive_hover_tree(pos)
        }
    }

    /// Hit-test to find the deepest pointer-signal target at a position.
    ///
    /// Pointer signals are not limited to interactive elements with IDs:
    /// passive drawing surfaces and scroll containers may receive wheel input.
    /// The unified `spatial_index` tags every element whose
    /// `participates_in_pointer_signals()` returns true with
    /// `HitCaps::SCROLL` (and `HitCaps::OPAQUE` when it occludes signals),
    /// keyed by absolute window-space bounds and pre-order DFS z-order.
    /// Filtering the query on `SCROLL | OPAQUE` returns the entry with the
    /// highest z-order containing `pos`, which is the same target the
    /// previous recursive walker returned: deepest participating element
    /// on the topmost branch.
    ///
    /// `route_pointer_signal_along_path` bubbles the returned path up
    /// to ancestors, so a deep hit at a passive surface still gives a
    /// scrolling ancestor a chance to consume the wheel delta.
    ///
    /// One semantic difference vs the previous recursive walker: the
    /// R-tree does not prune descendants based on parent bounds, so an
    /// overflow child outside its parent's layout rect is still
    /// discoverable. `hit_test_interactive` made the same trade
    /// when it migrated to the spatial index. That trade covers LAYOUT
    /// overflow only — containers that visually clip (`clips_content()`)
    /// expose only the clipped visible portion to this ordinary query (audit
    /// C-013). Raw envelopes are private to the separately live-verified
    /// translated-subtree query.
    pub(super) fn hit_test_pointer_signal_target(
        &self,
        pos: Point,
    ) -> Option<(ElementId, Arc<[usize]>)> {
        profiling::scope!("hit_test_pointer_signal_target");
        if self.spatial_geometry_authority == SpatialGeometryAuthority::AwaitingLayout {
            return None;
        }
        if self.layout_changed_since_last_index_rebuild {
            return self.hit_test_pointer_signal_target_current_geometry(pos);
        }
        if self.spatial_index.is_empty() {
            return None;
        }
        self.spatial_index
            .query_point_with_caps(pos, HitCaps::SCROLL | HitCaps::OPAQUE)
            .map(|entry| (entry.id, Arc::clone(&entry.path)))
    }

    /// Fresh pointer-signal query used while offset-only scroll has made the
    /// R-tree stale. It walks only the topmost branches needed to find a hit,
    /// avoiding the dual-index/id-map rebuild while preserving fresh-per-tick
    /// wheel targeting.
    pub(super) fn hit_test_pointer_signal_target_tree(
        &self,
        pos: Point,
    ) -> Option<(ElementId, Arc<[usize]>)> {
        self.hit_test_tree(pos, FreshHitKind::PointerSignal)
            .map(|hit| match hit.path {
                HitTestPath::Shared(path) => (hit.id, path),
                HitTestPath::Owned(path) => (hit.id, Arc::from(path.as_slice())),
                HitTestPath::Borrowed(path) => (hit.id, Arc::from(path)),
            })
    }

    pub(super) fn hit_test_pointer_signal_target_current_geometry(
        &self,
        pos: Point,
    ) -> Option<(ElementId, Arc<[usize]>)> {
        if !self.spatial_change_is_translations {
            return self.hit_test_pointer_signal_target_tree(pos);
        }
        self.hit_test_translated_spatial(pos, FreshHitKind::PointerSignal)
            .map(|hit| match hit.path {
                HitTestPath::Shared(path) => (hit.id, path),
                HitTestPath::Owned(path) => (hit.id, Arc::from(path.as_slice())),
                HitTestPath::Borrowed(path) => (hit.id, Arc::from(path)),
            })
    }

    /// Resolve one current hit from the last index plus all rigid subtree
    /// translations accumulated since it was built. Each translation adds one
    /// O(log n) raw-envelope query. Candidates are grouped by their deepest
    /// translated root, then identity/bounds/clip/capability-verified against
    /// the live tree before z-order selection.
    fn hit_test_translated_spatial(
        &self,
        pos: Point,
        kind: FreshHitKind,
    ) -> Option<HitTestResult<'static>> {
        let (ordinary_index, translated_index) = if kind == FreshHitKind::PassiveHover {
            (
                &self.passive_hover_index,
                &self.translated_passive_hover_index,
            )
        } else {
            (&self.spatial_index, &self.translated_spatial_index)
        };
        let mut best: Option<(u32, ElementId, Arc<[usize]>)> = None;

        // `None` is the unchanged geometry group. Every translated root is a
        // separate group whose inverse point maps current coordinates back to
        // the last indexed frame.
        for group in std::iter::once(None).chain((0..self.translated_subtrees.len()).map(Some)) {
            let delta = group.map_or(Point::ZERO, |index| {
                effective_translation_for_group_root(
                    &self.translated_subtrees,
                    &self.translated_subtrees[index].root_path,
                )
            });
            let indexed_point = Point::new(pos.x - delta.x, pos.y - delta.y);
            let index = if group.is_some() {
                translated_index
            } else {
                ordinary_index
            };
            index.visit_all_at_point(indexed_point, |entry| {
                let caps_match = match kind {
                    FreshHitKind::Interactive => entry.caps.intersects(HitCaps::CLICK),
                    FreshHitKind::PointerSignal => {
                        entry.caps.intersects(HitCaps::SCROLL | HitCaps::OPAQUE)
                    }
                    FreshHitKind::PassiveHover => true,
                };
                if !caps_match || self.translation_group_for_path(&entry.path) != group {
                    return;
                }
                if best
                    .as_ref()
                    .is_some_and(|(z_order, _, _)| *z_order >= entry.z_order)
                {
                    return;
                }
                if self.live_path_matches_hit(entry.id, &entry.path, pos, kind) {
                    best = Some((entry.z_order, entry.id, Arc::clone(&entry.path)));
                }
            });
        }

        best.map(|(_, id, path)| HitTestResult {
            id,
            path: HitTestPath::Shared(path),
        })
    }

    fn translation_group_for_path(&self, path: &[usize]) -> Option<usize> {
        translation_group_for_path(&self.translated_subtrees, path)
    }

    fn live_path_matches_hit(
        &self,
        expected_id: ElementId,
        path: &[usize],
        pos: Point,
        kind: FreshHitKind,
    ) -> bool {
        let Some(mut element) = self.reconciler.root() else {
            return false;
        };
        let mut bounds = self.root_bounds;
        let mut clip = None;

        if element.hit_test_transparent() {
            return false;
        }
        for &index in path {
            let descends = match kind {
                FreshHitKind::Interactive | FreshHitKind::PointerSignal => {
                    !element.is_semantic_boundary()
                }
                FreshHitKind::PassiveHover => element.allows_passive_hover_descendant_hit_testing(),
            };
            if !descends {
                return false;
            }
            let child_clip = Self::child_clip_for(element, bounds, clip);
            let Some(local) = element.cached_child_bounds().get(index).copied() else {
                return false;
            };
            let Some(child) = element.children().get(index) else {
                return false;
            };
            bounds = Rect::new(
                Point::new(
                    bounds.origin.x + local.origin.x,
                    bounds.origin.y + local.origin.y,
                ),
                local.size,
            );
            clip = child_clip;
            element = child.as_ref();
            if element.hit_test_transparent() {
                return false;
            }
        }

        if element.element_id() != expected_id {
            return false;
        }
        let participates = match kind {
            FreshHitKind::Interactive => element.participates_in_hit_testing(),
            FreshHitKind::PointerSignal => {
                element.participates_in_pointer_signals() || element.occludes_pointer_signals()
            }
            FreshHitKind::PassiveHover => element.participates_in_passive_hover_hit_testing(),
        };
        if !participates {
            return false;
        }
        let margin = element.hit_test_margin();
        let hit_bounds = if margin.is_zero() {
            bounds
        } else {
            Rect::from_xywh(
                bounds.origin.x - margin.left,
                bounds.origin.y - margin.top,
                bounds.width() + margin.left + margin.right,
                bounds.height() + margin.top + margin.bottom,
            )
        };
        Self::clip_hit_bounds(hit_bounds, clip).is_some_and(|bounds| bounds.contains(pos))
    }

    fn hit_test_tree(&self, pos: Point, kind: FreshHitKind) -> Option<HitTestResult<'static>> {
        let root = self.reconciler.root()?;
        let mut path = SmallVec::<[usize; 16]>::new();
        Self::hit_test_tree_recursive(root, self.root_bounds, None, pos, &mut path, kind)
    }

    /// Reverse-painter-order tree query with the same capability, margin,
    /// semantic-boundary, overflow, and ancestor-clip rules used when spatial
    /// entries are collected. Unlike the old fallback walker, parent layout
    /// bounds do not prune overflowing descendants unless that parent actually
    /// clips its content.
    fn hit_test_tree_recursive(
        element: &dyn AnyElement,
        absolute_bounds: Rect,
        clip: Option<Rect>,
        pos: Point,
        path: &mut SmallVec<[usize; 16]>,
        kind: FreshHitKind,
    ) -> Option<HitTestResult<'static>> {
        if element.hit_test_transparent() {
            return None;
        }

        let descends = match kind {
            FreshHitKind::Interactive | FreshHitKind::PointerSignal => {
                !element.is_semantic_boundary()
            }
            FreshHitKind::PassiveHover => element.allows_passive_hover_descendant_hit_testing(),
        };
        if descends {
            let child_clip = Self::child_clip_for(element, absolute_bounds, clip);
            // Every descendant entry is clamped to this clip. If the query
            // point lies outside it, no descendant can match, including a
            // margin-expanded one.
            if child_clip.is_none_or(|bounds| bounds.contains(pos)) {
                let child_bounds_cache = element.cached_child_bounds();
                for (i, child) in element.children().iter().enumerate().rev() {
                    let local = child_bounds_cache.get(i).copied().unwrap_or(Rect::ZERO);
                    let child_absolute = Rect::new(
                        Point::new(
                            absolute_bounds.origin.x + local.origin.x,
                            absolute_bounds.origin.y + local.origin.y,
                        ),
                        local.size,
                    );
                    path.push(i);
                    if let Some(hit) = Self::hit_test_tree_recursive(
                        child.as_ref(),
                        child_absolute,
                        child_clip,
                        pos,
                        path,
                        kind,
                    ) {
                        return Some(hit);
                    }
                    path.pop();
                }
            }
        }

        let participates = match kind {
            FreshHitKind::Interactive => element.participates_in_hit_testing(),
            FreshHitKind::PointerSignal => {
                element.participates_in_pointer_signals() || element.occludes_pointer_signals()
            }
            FreshHitKind::PassiveHover => element.participates_in_passive_hover_hit_testing(),
        };
        if !participates {
            return None;
        }
        let margin = element.hit_test_margin();
        let hit_bounds = if margin.is_zero() {
            absolute_bounds
        } else {
            Rect::from_xywh(
                absolute_bounds.origin.x - margin.left,
                absolute_bounds.origin.y - margin.top,
                absolute_bounds.width() + margin.left + margin.right,
                absolute_bounds.height() + margin.top + margin.bottom,
            )
        };
        Self::clip_hit_bounds(hit_bounds, clip)
            .filter(|bounds| bounds.contains(pos))
            .map(|_| HitTestResult {
                id: element.element_id(),
                path: HitTestPath::Owned(std::mem::take(path)),
            })
    }

    /// Find an element by path from a mutable root reference.
    ///
    /// Kept as a static helper so callers can borrow a cached path from one
    /// container field while mutably routing into the reconciler without
    /// cloning the path on every pointer move.
    pub(super) fn element_at_path_mut_from_root<'a>(
        root: &'a mut dyn AnyElement,
        root_bounds: Rect,
        path: &[usize],
    ) -> Option<(&'a mut dyn AnyElement, Rect)> {
        let mut current = root;
        let mut absolute_origin = root_bounds.origin;
        let mut current_size = root_bounds.size;

        for &idx in path {
            // Get cached child bounds (local coordinates relative to parent)
            let child_bounds_cache = current.cached_child_bounds();
            let local_bounds = child_bounds_cache.get(idx).copied().unwrap_or(Rect::ZERO);

            // Accumulate to get absolute position
            absolute_origin = Point::new(
                absolute_origin.x + local_bounds.origin.x,
                absolute_origin.y + local_bounds.origin.y,
            );
            current_size = local_bounds.size;

            let children = current.children_mut();
            if idx >= children.len() {
                return None; // Path invalid (element removed)
            }
            current = children[idx].as_mut();
        }

        let bounds = Rect::new(absolute_origin, current_size);
        Some((current, bounds))
    }

    /// Find element by path, returns mutable reference and absolute bounds.
    ///
    /// Used to route events to cached element locations.
    /// Computes absolute bounds by accumulating local bounds as we traverse the path.
    pub(super) fn element_at_path_mut(
        &mut self,
        path: &[usize],
    ) -> Option<(&mut dyn AnyElement, Rect)> {
        let root = self.reconciler.root_mut()?;
        Self::element_at_path_mut_from_root(root, self.root_bounds, path)
    }
}

#[cfg(test)]
mod id_map_tests {
    use std::hash::BuildHasher;

    use super::*;
    use crate::alloc_counter::AllocSnapshot;
    use crate::app::wake::WakeSlot;
    use crate::component::{AnyView, RectView};

    const CONTAINERS: usize = 16;

    fn containers() -> (tokio::runtime::Runtime, Vec<ViewContainer>) {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let containers = (0..CONTAINERS)
            .map(|_| {
                let view_factory: crate::ViewFactory =
                    Box::new(|| Box::new(RectView::new()) as Box<dyn AnyView>);
                ViewContainer::new(view_factory, runtime.handle().clone(), WakeSlot::new())
            })
            .collect();
        (runtime, containers)
    }

    /// Whole-window churn through each container's own `id_to_path` map, as
    /// the routing refresh produces it after a big view swap: the walk
    /// inserts the new window, then the live census prunes the old one. The
    /// removal tombstones decide the pass at which the map doubles again, so
    /// containers fed the same ids must grow at the same pass and take the
    /// same capacity path. A hasher seeded per container moves that doubling
    /// to whichever frame the seed picks.
    #[test]
    fn routing_map_churn_grows_at_the_same_pass_for_the_same_ids() {
        const WINDOW: u64 = 800;
        const PASSES: u64 = 24;
        // Raw ids far above anything the process mints, so every map sees
        // exactly the same keys.
        const FIRST_ID: u64 = 1 << 40;

        let window = |pass: u64| {
            (0..WINDOW).map(move |slot| ElementId::from_raw(FIRST_ID + pass * WINDOW + slot))
        };
        let path: Arc<[usize]> = Arc::from([0, 1].as_slice());
        let (_runtime, mut containers) = containers();
        // A fixed-key SipHash would pass the checks below too; the map must
        // also keep the fast hasher.
        let _: &rustc_hash::FxBuildHasher = containers[0].id_to_path.hasher();
        let mut live = FxHashSet::default();
        // Capacity after each pass and the bytes the map allocated while the
        // window was inserted (the shared path is cloned, never allocated).
        let paths: Vec<Vec<(usize, usize)>> = containers
            .iter_mut()
            .map(|container| {
                let mut id_to_path = std::mem::take(&mut container.id_to_path);
                id_to_path.extend(window(0).map(|id| (id, Arc::clone(&path))));
                (1..=PASSES)
                    .map(|pass| {
                        live.clear();
                        live.extend(window(pass));
                        let before = AllocSnapshot::current_thread();
                        for id in window(pass) {
                            id_to_path.insert(id, Arc::clone(&path));
                        }
                        let delta = AllocSnapshot::current_thread().delta_since(before);
                        id_to_path.retain(|id, _| live.contains(id));
                        (id_to_path.capacity(), delta.alloc_bytes)
                    })
                    .collect()
            })
            .collect();
        let growth_passes: Vec<Vec<usize>> = paths
            .iter()
            .map(|path| {
                (1..)
                    .zip(path)
                    .filter(|(_, (_, bytes))| *bytes > 0)
                    .map(|(pass, _)| pass)
                    .collect()
            })
            .collect();

        assert!(
            growth_passes[0].iter().any(|&pass| pass > 1),
            "the churn must reach a tombstone-driven doubling after the first \
             pass, or this test checks nothing: {:?}",
            growth_passes[0],
        );
        assert!(
            growth_passes
                .iter()
                .all(|passes| *passes == growth_passes[0]),
            "containers fed the same ids grew at different passes: {growth_passes:?}",
        );
        assert!(
            paths.iter().all(|path| *path == paths[0]),
            "containers fed the same ids took different capacity paths",
        );
    }

    /// `id_to_bounds` is cleared and refilled on every spatial walk, so it
    /// never carries tombstones; it still sits on the per-frame path and must
    /// hash an id the same way in every container.
    #[test]
    fn bounds_map_hashes_an_id_the_same_in_every_container() {
        let (_runtime, containers) = containers();
        // A fixed-key SipHash would pass the check below too; the map must
        // also keep the fast hasher.
        let _: &rustc_hash::FxBuildHasher = containers[0].id_to_bounds.hasher();
        let id = ElementId::from_raw(1 << 40);
        let hashes: Vec<u64> = containers
            .iter()
            .map(|container| container.id_to_bounds.hasher().hash_one(id))
            .collect();
        assert!(
            hashes.iter().all(|hash| *hash == hashes[0]),
            "containers hashed the same id differently: {hashes:?}",
        );
    }
}

#[cfg(test)]
mod translation_tests {
    use super::*;

    fn translation(root_path: &[usize], delta: Point) -> SpatialTranslation {
        SpatialTranslation {
            root_id: ElementId::new(),
            root_path: Arc::from(root_path),
            delta,
        }
    }

    #[test]
    fn nested_content_translation_is_prefix_sum_in_either_registration_order() {
        // Paths model two ScrollViews:
        // outer viewport=[]; content=[0]; scrollbar=[1]
        // nested viewport=[0,2]; content=[0,2,0]; scrollbar=[0,2,1].
        let outer = translation(&[0], Point::new(-30.0, 0.0));
        let inner = translation(&[0, 2, 0], Point::new(0.0, -60.0));

        for translations in [
            [outer.clone(), inner.clone()],
            [inner.clone(), outer.clone()],
        ] {
            let effective = |path: &[usize]| {
                translation_group_for_path(&translations, path).map_or(Point::ZERO, |group| {
                    effective_translation_for_group_root(
                        &translations,
                        &translations[group].root_path,
                    )
                })
            };

            assert_eq!(effective(&[]), Point::ZERO, "outer viewport is stationary");
            assert_eq!(
                effective(&[1]),
                Point::ZERO,
                "outer scrollbar is stationary",
            );
            assert_eq!(
                effective(&[0]),
                Point::new(-30.0, 0.0),
                "the moving outer content root inherits its own delta",
            );
            assert_eq!(
                effective(&[0, 2]),
                Point::new(-30.0, 0.0),
                "nested viewport moves only with outer content",
            );
            assert_eq!(
                effective(&[0, 2, 1]),
                Point::new(-30.0, 0.0),
                "nested scrollbar moves only with outer content",
            );
            assert_eq!(
                effective(&[0, 2, 0]),
                Point::new(-30.0, -60.0),
                "nested content root inherits outer plus inner deltas",
            );
        }
    }

    #[test]
    fn translation_inclusively_applies_to_the_moving_content_root() {
        let translations = [
            translation(&[1], Point::new(-30.0, 0.0)),
            translation(&[1, 2], Point::new(0.0, -60.0)),
        ];

        assert_eq!(translation_group_for_path(&translations, &[1]), Some(0));
        assert_eq!(
            translation_group_for_path(&translations, &[1, 2]),
            Some(1),
            "the nested moving root must inherit its own registered delta",
        );
        assert_eq!(
            translation_group_for_path(&translations, &[1, 2, 4]),
            Some(1),
        );
    }
}
