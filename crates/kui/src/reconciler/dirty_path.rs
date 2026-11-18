use std::sync::Arc;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::component::AnyElement;
use crate::interaction::ElementId;

/// Generation-backed `ElementId -> child path` index for dirty marking.
///
/// Caches against `Reconciler::tree_version` (Phase 1.3 of the
/// allocation-reduction plan): if a rebuild is requested for the same
/// `tree_version` that the index was last rebuilt against, the existing
/// entries map is reused without re-walking the tree. The cache invariant
/// is the same as the spatial-index cache (Phase 1.2, see
/// `view_host::container::hit_test::rebuild_spatial_index`): tree topology
/// is the only signal that invalidates these entries — the map's keys are
/// `ElementId`s and values are paths, both of which depend only on the
/// tree shape, not on layout, paint, or any per-frame state.
///
/// On the chart_replay_spy_baseline scene, this cache saves ~313
/// allocations per quiet frame per dhat-heap profiling.
#[derive(Debug, Default)]
pub(super) struct DirtyPathIndex {
    generation: u64,
    entries: FxHashMap<ElementId, DirtyPathEntry>,
    /// `Reconciler::tree_version` at the time `rebuild` last
    /// re-collected the entries map. If `rebuild` is invoked again
    /// with the same `tree_version`, the existing entries remain
    /// valid — the rebuild body is skipped.
    cached_structural_version: Option<u64>,
    /// Number of times `rebuild` actually executed its collect path
    /// (cache misses). Cache hits do NOT bump this counter. The
    /// `dirty_path_cache_skips_quiet_marks` integration test pins the
    /// contract that this stays flat across quiet pump frames.
    ///
    /// Test-only: matches the pattern Phase 1.2 used for
    /// `ViewContainer::spatial_index_rebuild_invocations`.
    #[cfg(any(test, feature = "test-introspection"))]
    pub(super) rebuild_invocations: u64,
}

impl DirtyPathIndex {
    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Rebuild the entries map against the current tree, gated by
    /// `tree_version`. When the cached version matches the supplied
    /// `tree_version` AND the entries map is non-empty, this is a
    /// no-op — the entries are still valid because topology has not
    /// changed since the last rebuild. The empty-map check guards
    /// against the case where `invalidate()` ran between rebuilds and
    /// reset the entries even though `tree_version` happens to match
    /// (e.g. wraparound at u64::MAX).
    pub(super) fn rebuild(&mut self, root: &dyn AnyElement, structural_version: u64) {
        if self.cached_structural_version == Some(structural_version) && !self.entries.is_empty() {
            // Cache hit: the entries map was last collected against
            // this `tree_version`, and nothing has cleared it since.
            // Tree topology is the only signal that invalidates these
            // entries, so they remain correct.
            return;
        }
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.rebuild_invocations = self.rebuild_invocations.wrapping_add(1);
        }
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
        // Approach A (sub-ms-followup Phase A.2.3): `DirtyPathEntry`
        // now holds `Arc<[usize]>` instead of `Vec<usize>`. dhat-heap
        // attributed 336 allocs/frame to this site's `path.clone()`
        // (chart_replay_spy_baseline, #3 in-scope hot site).
        // `collect_entries` mutates a single scratch `Vec` as it
        // descends and constructs one `Arc<[usize]>` per entry via
        // `Arc::from(&slice[..])` — same allocation count as the prior
        // `Vec` clone, but each Arc is exact-sized (16-byte header,
        // no spare capacity) and downstream consumers can `Arc::clone`
        // without copying the slice.
        let mut scratch_path: Vec<usize> = Vec::new();
        collect_entries(root, &mut scratch_path, self.generation, &mut self.entries);
        self.cached_structural_version = Some(structural_version);
        crate::metrics::metrics().record_dirty_path_rebuild(self.entries.len() as u64);
    }

    pub(super) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
        // Force the next rebuild to refill the entries map even if
        // `tree_version` has not advanced (e.g. take_root / clear paths
        // that bump version in lock-step but invalidate explicitly).
        self.cached_structural_version = None;
    }

    pub(super) fn mark_dirty_paths(
        &self,
        root: &mut dyn AnyElement,
        dirty_ids: &FxHashSet<ElementId>,
    ) -> DirtyPathMarkReport {
        self.mark_paths_axis(root, dirty_ids, MarkAxis::Rebuild)
    }

    /// Paint-flavored twin of [`Self::mark_dirty_paths`] (audit I2):
    /// navigates the same cached paths but applies `mark_paint()` to the
    /// target and `descendant_needs_paint` to its ancestors, leaving the
    /// rebuild axis untouched.
    pub(super) fn mark_paint_paths(
        &self,
        root: &mut dyn AnyElement,
        paint_ids: &FxHashSet<ElementId>,
    ) -> DirtyPathMarkReport {
        self.mark_paths_axis(root, paint_ids, MarkAxis::Paint)
    }

    fn mark_paths_axis(
        &self,
        root: &mut dyn AnyElement,
        ids: &FxHashSet<ElementId>,
        axis: MarkAxis,
    ) -> DirtyPathMarkReport {
        let mut report = DirtyPathMarkReport::default();
        for id in ids {
            let Some(entry) = self.entries.get(id) else {
                report.miss(*id);
                continue;
            };
            if entry.generation != self.generation {
                report.miss(*id);
                continue;
            }
            // Path navigation touches `path.len() + 1` nodes whether or
            // not the leaf verifies; account them for the O(depth)
            // visit-budget tests (audit I2).
            report.nodes_visited += entry.path.len() as u64 + 1;
            if mark_path_axis(root, &entry.path[..], *id, axis) {
                report.hit_count += 1;
            } else {
                report.miss(*id);
            }
        }
        report
    }
}

/// Which dirty axis a path mark applies (audit I2).
///
/// `Rebuild` is the original behavior: `mark_rebuild()` on the target
/// (which conservatively implies layout + paint) and `descendant_dirty`
/// on ancestors. `Paint` skips the rebuild/layout machinery entirely:
/// `mark_paint()` on the target and `descendant_needs_paint` on
/// ancestors, so the retained primitive cache invalidates exactly the
/// affected elements with no recompose.
#[derive(Debug, Clone, Copy)]
enum MarkAxis {
    Rebuild,
    Paint,
}

#[derive(Debug)]
struct DirtyPathEntry {
    generation: u64,
    /// Child-index path from the tree root to this entry's element.
    ///
    /// `Arc<[usize]>` (Approach A of the sub-ms-followup A.2.3 fix)
    /// so the entry stores an exact-sized, reference-counted slice
    /// instead of a `Vec<usize>` with header + capacity overhead.
    /// Downstream consumers (today: `mark_dirty_paths` via slice
    /// deref; future: any caller that wants to retain a path) can
    /// share the Arc with a refcount bump rather than a deep clone.
    /// The prior `Vec<usize>` representation cloned the scratch path
    /// on every insert, which dhat attributed to 336 allocs/frame on
    /// the `chart_replay_spy_baseline` workload (#3 in-scope hot site).
    path: Arc<[usize]>,
}

#[derive(Debug, Default)]
pub(super) struct DirtyPathMarkReport {
    pub(super) hit_count: u64,
    pub(super) miss_count: u64,
    pub(super) missed_ids: FxHashSet<ElementId>,
    /// Tree nodes touched while navigating cached paths (audit I2's
    /// O(depth) instrumentation; misses with no cached entry touch
    /// nothing).
    pub(super) nodes_visited: u64,
}

impl DirtyPathMarkReport {
    fn miss(&mut self, id: ElementId) {
        self.miss_count += 1;
        self.missed_ids.insert(id);
    }
}

fn collect_entries(
    element: &dyn AnyElement,
    scratch_path: &mut Vec<usize>,
    generation: u64,
    entries: &mut FxHashMap<ElementId, DirtyPathEntry>,
) {
    #[cfg(feature = "incremental-oracle")]
    crate::incremental_oracle::count_dirty_path_walk_visit();
    // Each entry's path is constructed via `Arc::from(&scratch_path[..])`
    // — a single allocation that copies the slice contents into the
    // Arc's inline storage. The Vec scratch buffer is mutated in-place
    // across the recursion (push before descending, pop on return) so
    // sibling subtrees share the same backing allocation. Net cost
    // per node: one Arc allocation, same count as the prior `Vec`
    // clone but with no Vec header / spare capacity overhead and a
    // refcountable handle for downstream consumers.
    entries.insert(
        element.element_id(),
        DirtyPathEntry {
            generation,
            path: Arc::from(&scratch_path[..]),
        },
    );

    for (index, child) in element.children().iter().enumerate() {
        scratch_path.push(index);
        collect_entries(child.as_ref(), scratch_path, generation, entries);
        scratch_path.pop();
    }
}

fn mark_path_axis(
    element: &mut dyn AnyElement,
    path: &[usize],
    target: ElementId,
    axis: MarkAxis,
) -> bool {
    if path.is_empty() {
        if element.element_id() != target {
            return false;
        }
        // A target that keeps no dirty flags is still found: it is rebuilt
        // whenever a pass reaches it and painted whenever its parent paints,
        // so the mark it owes is the aggregate this function sets on the way
        // back up. Reporting it missing would leave its clean ancestors to
        // skip the rebuild and a repaint boundary above it to replay a
        // capture taken before the mark.
        let tracked = element.dirty_flags_mut().is_some();
        match axis {
            // The registry-marked element is an explicit subscriber
            // whose view re-runs with changed data — every child view
            // that rebuild constructs is fresh, so its whole subtree
            // must re-diff (the per-child dirty-skip in
            // `Reconciler::reconcile_any_with_outcome` would otherwise
            // discard the fresh views one level down and freeze the UI).
            // Subscriber-subtree-scoped form of
            // `force_full_tree_reconcile`; see
            // `Reconciler::mark_dirty_in_tree`, which also says why the
            // subtree of a target without flags is left unmarked.
            MarkAxis::Rebuild if tracked => super::Reconciler::mark_tree_dirty(element),
            MarkAxis::Rebuild => {}
            // Paint marks never re-run views — per-element stays exact.
            MarkAxis::Paint => {
                if let Some(flags) = element.dirty_flags_mut() {
                    flags.mark_paint_covered();
                }
            }
        }
        return true;
    }

    let child_index = path[0];
    let child_marked = {
        let children = element.children_mut();
        let Some(child) = children.get_mut(child_index) else {
            return false;
        };
        mark_path_axis(child.as_mut(), &path[1..], target, axis)
    };

    if child_marked && let Some(flags) = element.dirty_flags_mut() {
        match axis {
            MarkAxis::Rebuild => flags.mark_descendant_dirty(),
            MarkAxis::Paint => flags.mark_descendant_needs_paint(),
        }
    }
    child_marked
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{DirtyFlags, Element, ElementNode, LayoutCtx};
    use crate::layout::{BoxConstraints, Size};
    use crate::render::RenderContext;

    struct DirtyPathTestElement {
        id: ElementId,
        dirty: DirtyFlags,
        children: Vec<ElementNode>,
    }

    impl DirtyPathTestElement {
        fn leaf(id: ElementId) -> ElementNode {
            ElementNode::new(Self {
                id,
                dirty: DirtyFlags::new(),
                children: Vec::new(),
            })
        }

        fn node(id: ElementId, children: Vec<ElementNode>) -> ElementNode {
            ElementNode::new(Self {
                id,
                dirty: DirtyFlags::new(),
                children,
            })
        }
    }

    impl Element for DirtyPathTestElement {
        fn layout(&mut self, _constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            Size::ZERO
        }

        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

        fn children(&self) -> &[ElementNode] {
            &self.children
        }

        fn children_mut(&mut self) -> &mut [ElementNode] {
            &mut self.children
        }

        fn element_id(&self) -> ElementId {
            self.id
        }

        fn dirty_flags(&self) -> DirtyFlags {
            self.dirty
        }

        fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
            Some(&mut self.dirty)
        }
    }

    #[test]
    fn index_marks_nested_element_and_ancestors() {
        let root_id = ElementId::new();
        let parent_id = ElementId::new();
        let target_id = ElementId::new();
        let mut root = DirtyPathTestElement::node(
            root_id,
            vec![DirtyPathTestElement::node(
                parent_id,
                vec![DirtyPathTestElement::leaf(target_id)],
            )],
        );
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 1);

        let mut dirty_ids = FxHashSet::default();
        dirty_ids.insert(target_id);
        let report = index.mark_dirty_paths(root.as_mut(), &dirty_ids);

        assert_eq!(report.hit_count, 1);
        assert_eq!(report.miss_count, 0);
        assert!(root.dirty_flags().descendant_dirty());
        assert!(root.children()[0].dirty_flags().descendant_dirty());
        assert!(
            root.children()[0].children()[0]
                .dirty_flags()
                .rebuild_needed()
        );
    }

    #[test]
    fn index_marks_paint_on_leaf_and_aggregates_on_ancestors() {
        // Audit I2: the paint-variant path mark must set `mark_paint()`
        // on the target and `descendant_needs_paint` on every ancestor
        // along the cached path — and must NOT touch the rebuild axis.
        let root_id = ElementId::new();
        let parent_id = ElementId::new();
        let target_id = ElementId::new();
        let mut root = DirtyPathTestElement::node(
            root_id,
            vec![DirtyPathTestElement::node(
                parent_id,
                vec![DirtyPathTestElement::leaf(target_id)],
            )],
        );
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 1);

        let mut paint_ids = FxHashSet::default();
        paint_ids.insert(target_id);
        let report = index.mark_paint_paths(root.as_mut(), &paint_ids);

        assert_eq!(report.hit_count, 1);
        assert_eq!(report.miss_count, 0);
        let root_flags = root.dirty_flags();
        let parent_flags = root.children()[0].dirty_flags();
        let target_flags = root.children()[0].children()[0].dirty_flags();
        assert!(root_flags.descendant_needs_paint());
        assert!(parent_flags.descendant_needs_paint());
        assert!(target_flags.needs_paint());
        // Rebuild axis untouched at every level.
        assert!(!root_flags.descendant_dirty() && !root_flags.rebuild_needed());
        assert!(!parent_flags.descendant_dirty() && !parent_flags.rebuild_needed());
        assert!(!target_flags.rebuild_needed() && !target_flags.needs_layout());
    }

    #[test]
    fn stale_paint_path_reports_miss_without_marking_wrong_element() {
        // G2 discipline on the paint axis: a stale cached path must not
        // paint-mark whatever element now occupies the old position.
        let root_id = ElementId::new();
        let target_id = ElementId::new();
        let other_id = ElementId::new();
        let mut root = DirtyPathTestElement::node(
            root_id,
            vec![
                DirtyPathTestElement::leaf(target_id),
                DirtyPathTestElement::leaf(other_id),
            ],
        );
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 1);
        root.children_mut().swap(0, 1);

        let mut paint_ids = FxHashSet::default();
        paint_ids.insert(target_id);
        let report = index.mark_paint_paths(root.as_mut(), &paint_ids);

        assert_eq!(report.hit_count, 0);
        assert_eq!(report.miss_count, 1);
        assert!(report.missed_ids.contains(&target_id));
        assert!(!root.children()[0].dirty_flags().needs_paint());
        assert!(!root.children()[1].dirty_flags().needs_paint());
        assert!(!root.dirty_flags().descendant_needs_paint());
    }

    #[test]
    fn stale_path_reports_miss_without_marking_wrong_element() {
        let root_id = ElementId::new();
        let target_id = ElementId::new();
        let other_id = ElementId::new();
        let mut root = DirtyPathTestElement::node(
            root_id,
            vec![
                DirtyPathTestElement::leaf(target_id),
                DirtyPathTestElement::leaf(other_id),
            ],
        );
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 1);
        root.children_mut().swap(0, 1);

        let mut dirty_ids = FxHashSet::default();
        dirty_ids.insert(target_id);
        let report = index.mark_dirty_paths(root.as_mut(), &dirty_ids);

        assert_eq!(report.hit_count, 0);
        assert_eq!(report.miss_count, 1);
        assert!(report.missed_ids.contains(&target_id));
        assert!(!root.children()[0].dirty_flags().rebuild_needed());
        assert!(!root.children()[1].dirty_flags().rebuild_needed());
    }

    #[test]
    fn rebuild_with_matching_tree_version_is_noop() {
        // Re-invoking `rebuild` with the same `tree_version` must
        // skip the collect path so quiet frames do not re-allocate
        // the entries map. Phase 1.3 cache contract.
        let root_id = ElementId::new();
        let child_id = ElementId::new();
        let root = DirtyPathTestElement::node(root_id, vec![DirtyPathTestElement::leaf(child_id)]);
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 7);
        assert_eq!(index.rebuild_invocations, 1);

        // Same tree_version — should be a no-op.
        index.rebuild(root.as_ref(), 7);
        assert_eq!(index.rebuild_invocations, 1);

        // Bumped tree_version — must execute the rebuild body.
        index.rebuild(root.as_ref(), 8);
        assert_eq!(index.rebuild_invocations, 2);
    }

    #[test]
    fn invalidate_then_rebuild_at_same_version_executes() {
        // `invalidate()` clears `cached_tree_version` so the next
        // `rebuild` at the same `tree_version` still re-collects.
        // Guards the `take_root` / `clear` paths that bump generation
        // explicitly without a topology-version change.
        let root_id = ElementId::new();
        let root = DirtyPathTestElement::leaf(root_id);
        let mut index = DirtyPathIndex::default();
        index.rebuild(root.as_ref(), 3);
        assert_eq!(index.rebuild_invocations, 1);

        index.invalidate();
        // Same version, but invalidate() forced cached_tree_version to None.
        index.rebuild(root.as_ref(), 3);
        assert_eq!(index.rebuild_invocations, 2);
    }

    /// 100-element chain rebuild must allocate exactly one Arc<[usize]>
    /// per entry — never go through a Vec snapshot per node. dhat-heap
    /// attributed 336 allocs/frame to `collect_entries`' `path.clone()`
    /// at line 138 on the `chart_replay_spy_baseline` workload (#3
    /// in-scope hot site of the sub-ms-followup baseline). The fix
    /// swaps `DirtyPathEntry::path` from `Vec<usize>` to `Arc<[usize]>`:
    /// the entry holds the Arc directly so downstream consumers like
    /// `mark_dirty_paths` can deref-borrow without paying a Vec clone,
    /// and entries occupy 16 bytes of header instead of 24.
    ///
    /// Pre-fix per rebuild: N `path.clone()` Vec allocations (one per
    /// element) plus the scratch buffer's amortized `push` reallocs.
    /// Post-fix per rebuild: N `Arc::from(&slice)` allocations plus
    /// the same scratch reallocs. Count is unchanged; the win is in
    /// per-alloc bytes (no Vec header overhead, no spare capacity) and
    /// in downstream Arc-clone semantics for any future consumer.
    ///
    /// Live guard (audit E7): kui's lib-test binary installs the
    /// counting allocator and the delta is thread-local, so any
    /// regression that doubles the per-node alloc count (e.g. cloning
    /// the path before insert, or routing through a temporary Vec)
    /// flunks the budget on every `cargo test` run.
    #[test]
    fn rebuild_avoids_per_entry_vec_clone_on_deep_tree() {
        use crate::alloc_counter::AllocSnapshot;

        const DEPTH: usize = 100;

        // Build a chain of `DEPTH` nested single-child elements so
        // collect_entries walks 100 levels deep with a unique path at
        // every node.
        let mut current = DirtyPathTestElement::leaf(ElementId::new());
        for _ in 1..DEPTH {
            current = DirtyPathTestElement::node(ElementId::new(), vec![current]);
        }
        let root = current;

        let mut index = DirtyPathIndex::default();
        // Warm any first-time HashMap capacity grows so the steady-state
        // measurement only covers the path-construction work.
        index.rebuild(root.as_ref(), 1);
        index.invalidate();

        let before = AllocSnapshot::current_thread();
        index.rebuild(root.as_ref(), 2);
        let delta = AllocSnapshot::current_thread().delta_since(before);

        // Budget: one Arc<[usize]> allocation per node, plus the
        // scratch Vec's logarithmic doubling. The assertion is
        // intentionally a tight upper bound on the per-node count — a
        // regression that reintroduces `path.clone()` *in addition to*
        // building the Arc would double allocs and trip this.
        let budget = DEPTH + 16;
        assert!(
            delta.allocs <= budget,
            "rebuild of {DEPTH}-element chain must allocate at most {budget} \
             times (one Arc<[usize]> per node + small scratch overhead); \
             got {}. A regression that adds a Vec clone alongside the Arc \
             construction will trip this under the counting allocator.",
            delta.allocs,
        );
    }
}
