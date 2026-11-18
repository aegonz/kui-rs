//! View reconciliation for efficient UI updates.
//!
//! The reconciler manages the element tree lifecycle by diffing view trees:
//!
//! - When views match existing elements (same type at same position), it updates them
//! - When views don't match, it destroys old elements and creates new ones
//! - Proper lifecycle callbacks (`on_mount`, `on_unmount`) are invoked
//!
//! # Example
//!
//! ```ignore
//! use kui::reconciler::Reconciler;
//! use kui::component::{VStack, TextView, BuildContext};
//!
//! let mut reconciler = Reconciler::with_runtime(runtime_context);
//! let mut ctx = BuildContext::new(&env);
//!
//! // First render - builds all elements
//! let view = VStack::new((
//!     TextView::new("Hello"),
//!     TextView::new("World"),
//! ));
//! reconciler.reconcile(&view, &mut ctx);
//!
//! // Second render - updates existing elements
//! let view = VStack::new((
//!     TextView::new("Hello"),
//!     TextView::new("Rust!"),  // Only this element updates
//! ));
//! reconciler.reconcile(&view, &mut ctx);
//! ```

mod dirty_path;

use std::sync::Arc;
use std::time::Instant;

use parking_lot::RwLock;

use crate::component::{
    AnyElement, AnyView, BuildContext, ElementNode, ElementTree, RebuildOutcome,
};
use crate::interaction::ElementId;
use crate::lifecycle::{LifecycleContext, MountContext, RuntimeContext};
use crate::metrics;
use crate::reactive::RetainedSetPeak;
use crate::state::StateStorage;
use dirty_path::DirtyPathIndex;
use rustc_hash::FxHashSet;

/// An owner of element trees outside the reconciler's main root.
///
/// Overlay managers, portals, and future floating-panel hosts can implement
/// this trait so dirty IDs from the shared registry are applied to every
/// reactive tree before reconciliation.
pub trait ReactiveRoot {
    /// Visit each mutable element tree root owned by this host.
    fn visit_reactive_roots_mut(&mut self, visitor: &mut dyn FnMut(&mut dyn AnyElement));
}

/// Manages the element tree lifecycle through view reconciliation.
///
/// The reconciler maintains the root element and handles updates when views change.
/// It ensures proper lifecycle callbacks are invoked.
pub struct Reconciler {
    /// The root element of the tree.
    root: Option<ElementTree>,
    /// Whether a rebuild changed the tree structure.
    needs_layout: bool,
    /// State storage for cleanup on unmount (optional).
    state_storage: Option<Arc<RwLock<StateStorage>>>,
    /// Runtime context propagated into `LifecycleContext` for unmount
    /// and removal-transition dispatch, and used to enter the ambient
    /// tokio runtime around every reconciler-driven lifecycle
    /// callback.
    runtime: RuntimeContext,
    /// Fast path for dirty registry ID marking in the main tree.
    dirty_path_index: DirtyPathIndex,
    /// Monotonically increasing version of the element tree's *topology*.
    /// Bumped only on [`RebuildOutcome::StructureChanged`] (element
    /// add/remove/type-mismatch replace). Content-only changes do NOT
    /// bump this. Topology-keyed consumers (hit-test + dirty-path
    /// caches) gate on this version. See ADR-021.
    structural_version: u64,
    /// Monotonically increasing version of any rebuild-touched content.
    /// Bumps on any non-`NoChange` outcome — strictly looser than
    /// [`Self::structural_version`]. Content-keyed consumers gate on
    /// this version. See ADR-021.
    content_version: u64,
    /// Rebuild-dirty element ids drained from the dirty registry this frame,
    /// accumulated for the `LayoutOwner` to mark incrementally. Drained by
    /// [`Self::drain_layout_dirty_ids_into`] in the container's layout pass
    /// (layout-engine-v2 Phase 6 incremental relayout). Paint-only ids are
    /// deliberately excluded — they do not affect layout.
    layout_dirty_ids: FxHashSet<ElementId>,
    layout_dirty_ids_peak: RetainedSetPeak,
    /// Consumer halves of the registry's rebuild/paint ping-pong buffers.
    /// They return emptied hash-table capacity to the producer on the next
    /// reconcile instead of reallocating dirty buckets every frame.
    rebuild_dirty_scratch: FxHashSet<ElementId>,
    rebuild_dirty_scratch_peak: RetainedSetPeak,
    paint_dirty_scratch: FxHashSet<ElementId>,
    paint_dirty_scratch_peak: RetainedSetPeak,
    /// Latched by [`Self::force_full_tree_reconcile`] until the next reconcile
    /// pass so descendants can distinguish explicit whole-tree description
    /// invalidation from conservative dirty propagation.
    full_tree_description_forced: bool,
    /// Total nodes visited by the post-reconcile backstop mount walk
    /// (audit G6). Component self-mounts (VirtualGrid cells, overlay
    /// subtrees, fresh children mounted in a container's own rebuild) do
    /// NOT count here — only the reconciler-level `mount_tree` backstop
    /// that the structural gate controls. Tests pin that content-only
    /// frames leave this flat.
    ///
    /// Test-only: cfg-gated like
    /// [`DirtyPathIndex::rebuild_invocations`].
    #[cfg(any(test, feature = "test-introspection"))]
    mount_walk_visits: u64,
    /// Tree nodes visited by paint-only marking (index navigation +
    /// missed-id fallback walks). Audit I2 pins that one paint mark in
    /// a wide tree stays O(depth), not O(tree).
    ///
    /// Test-only: cfg-gated like [`Self::mount_walk_visits`].
    #[cfg(any(test, feature = "test-introspection"))]
    paint_mark_visits: u64,
    /// Tree nodes visited by the post-frame paint-flag clear (scoped or
    /// full). Audit I2 pins that the scoped clear visits only marked
    /// subtrees.
    ///
    /// Test-only: cfg-gated like [`Self::mount_walk_visits`].
    #[cfg(any(test, feature = "test-introspection"))]
    paint_clear_visits: u64,
}

impl Reconciler {
    /// Create a new reconciler with no root element, bound to the
    /// given runtime context.
    ///
    /// Production callers construct a reconciler this way so every
    /// reconciler-driven `on_unmount` and removal-transition callback
    /// runs inside an entered tokio runtime and receives a typed
    /// runtime handle.
    #[inline]
    pub fn with_runtime(runtime: RuntimeContext) -> Self {
        Self {
            root: None,
            needs_layout: false,
            state_storage: None,
            runtime,
            dirty_path_index: DirtyPathIndex::default(),
            structural_version: 0,
            content_version: 0,
            layout_dirty_ids: FxHashSet::default(),
            layout_dirty_ids_peak: RetainedSetPeak::default(),
            rebuild_dirty_scratch: FxHashSet::default(),
            rebuild_dirty_scratch_peak: RetainedSetPeak::default(),
            paint_dirty_scratch: FxHashSet::default(),
            paint_dirty_scratch_peak: RetainedSetPeak::default(),
            full_tree_description_forced: false,
            #[cfg(any(test, feature = "test-introspection"))]
            mount_walk_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            paint_mark_visits: 0,
            #[cfg(any(test, feature = "test-introspection"))]
            paint_clear_visits: 0,
        }
    }

    /// Create a reconciler for tests that do not need a real runtime.
    ///
    /// Inside `#[tokio::test]` (or another tokio context) the ambient
    /// handle is reused; otherwise a single per-process current-thread
    /// runtime is lazily built and shared across tests. Production code
    /// must go through [`Self::with_runtime`].
    #[inline]
    #[doc(hidden)]
    pub fn for_test_only() -> Self {
        Self::with_runtime(RuntimeContext::new(test_runtime_handle()))
    }

    /// Set the state storage for cleanup on unmount.
    ///
    /// When state storage is set, element state is automatically cleaned up
    /// when elements are unmounted.
    #[inline]
    pub fn set_state_storage(&mut self, storage: Arc<RwLock<StateStorage>>) {
        self.state_storage = Some(storage);
    }

    /// Mark every retained description as needing reconciliation.
    ///
    /// This bypasses the dirty-skip optimization, ensuring the entire tree
    /// will be rebuilt on the next `reconcile()` call. This is reserved for
    /// genuinely global description inputs such as environment or window-wide
    /// configuration changes; reactive state should invalidate its exact
    /// subscriber through the dirty registry.
    #[inline]
    pub fn force_full_tree_reconcile(&mut self) {
        if let Some(root) = &mut self.root {
            Self::mark_tree_dirty_revoking_captures(root.root_mut());
            self.full_tree_description_forced = true;
        }
    }

    /// Recursively mark an element and all its children as dirty.
    pub fn mark_tree_dirty(element: &mut dyn AnyElement) {
        if let Some(flags) = element.dirty_flags_mut() {
            flags.mark_rebuild();
        }
        for child in element.children_mut() {
            Self::mark_tree_dirty(child.as_mut());
        }
    }

    /// [`Self::mark_tree_dirty`] for a forced pass: every repaint boundary on
    /// the way also loses its capture.
    ///
    /// A global description input can change what a subtree paints while every
    /// authored view still compares equal, so a boundary cannot learn of it
    /// from its child's rebuild. Nor can it rely on the forced pass reaching
    /// it: a container that describes its children outside that pass (a
    /// virtual grid reconciling retained cells while it lays out) rebuilds the
    /// boundary under a context that does not say the pass was forced, and
    /// that rebuild clears the mark set here. Revoking at the mark means no
    /// capture taken before the change is replayed after it, whoever rebuilds
    /// the boundary and whenever.
    fn mark_tree_dirty_revoking_captures(element: &mut dyn AnyElement) {
        crate::composites::RepaintBoundaryElement::revoke_capture_of(element);
        if let Some(flags) = element.dirty_flags_mut() {
            flags.mark_rebuild();
        }
        for child in element.children_mut() {
            Self::mark_tree_dirty_revoking_captures(child.as_mut());
        }
    }

    /// Clear the rebuild marks a subtree is born with.
    ///
    /// Every element is born marked for rebuild, which makes the pass that
    /// mounts a root visit the whole tree once. A child a container builds
    /// later owes no such visit, whether the container builds it from the
    /// view it is being reconciled with (a list row, a slot whose view
    /// switched its element type) or while it lays out (a virtual grid
    /// realizing a cell): `build` wires the child's subscriptions and
    /// describes it from the very view a rebuild would compare it with. The
    /// container settles the fresh subtree instead. Marks left on it would
    /// keep every ancestor marked until a later pass happened to walk that
    /// path, and a repaint boundary above or inside would see pending
    /// rebuild work each time it renders and never replay its capture.
    pub(crate) fn settle_built_tree(element: &mut dyn AnyElement) {
        if let Some(flags) = element.dirty_flags_mut() {
            flags.clear_rebuild();
            flags.set_descendant_dirty(false);
        }
        for child in element.children_mut() {
            Self::settle_built_tree(child.as_mut());
        }
    }

    /// Recursively mark all roots owned by auxiliary reactive-root hosts dirty.
    pub fn mark_reactive_roots_dirty(reactive_roots: &mut [&mut dyn ReactiveRoot]) {
        for root in reactive_roots {
            root.visit_reactive_roots_mut(&mut |element| Self::mark_tree_dirty(element));
        }
    }

    /// Reconcile a view against the current element tree.
    ///
    /// This is the main entry point for updates. It handles:
    /// - Initial build (no existing element)
    /// - Rebuild (same view type)
    /// - Replace (different view type)
    /// - Dirty-skip (clean tree with matching type)
    /// - Reactive dirty marking from DirtyRegistry
    ///
    /// # Arguments
    ///
    /// * `view` - The view to reconcile
    /// * `build_ctx` - Build context for creating elements
    /// * `mount_ctx` - Mount context for lifecycle callbacks
    ///
    /// # Returns
    ///
    /// `true` if the tree structure changed and needs re-layout.
    pub fn reconcile(
        &mut self,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
    ) -> bool {
        self.reconcile_with_reactive_roots(view, build_ctx, mount_ctx, &mut [])
    }

    /// Reconcile a view and apply dirty IDs to auxiliary reactive roots first.
    ///
    /// This keeps non-main element trees, such as overlays, in the same dirty
    /// propagation flow as the root tree without forcing every auxiliary tree
    /// to rebuild on every frame.
    pub fn reconcile_with_reactive_roots(
        &mut self,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
        reactive_roots: &mut [&mut dyn ReactiveRoot],
    ) -> bool {
        profiling::scope!("reconciler::reconcile");
        // Enter the runtime so any tokio API used during rebuild (including
        // bare `tokio::spawn` from element lifecycle callbacks) finds an
        // ambient runtime context. Held across the whole reconcile pass.
        let _guard = self.runtime.enter();
        self.needs_layout = false;
        build_ctx.set_full_tree_description_forced(std::mem::take(
            &mut self.full_tree_description_forced,
        ));

        // Process dirty registry - drain and mark in single traversal.
        // Both sets are taken in ONE combined lock scope (audit B7): a
        // mark racing this prologue lands wholly in the next frame
        // instead of having its rebuild/paint halves split across the
        // two formerly-separate drains.
        if let Some(registry) = build_ctx.dirty_registry() {
            let mut dirty_ids = std::mem::take(&mut self.rebuild_dirty_scratch);
            let mut paint_only = std::mem::take(&mut self.paint_dirty_scratch);
            registry.drain_all_into(&mut dirty_ids, &mut paint_only);
            self.rebuild_dirty_scratch_peak.record(dirty_ids.len());
            self.paint_dirty_scratch_peak.record(paint_only.len());
            build_ctx.set_directly_dirty_ids(dirty_ids.clone());
            if !dirty_ids.is_empty() {
                // Surface the content-change ids for the LayoutOwner's
                // incremental relayout: the container drains these via
                // `drain_layout_dirty_ids_into` and marks each into the owner so a
                // content-only frame re-lays only the changed boundary subtree.
                self.layout_dirty_ids.extend(dirty_ids.iter().copied());
                self.mark_dirty_from_set_with_roots(&dirty_ids, reactive_roots);
            }
            // Paint-only ids come from subscriber-local exact routes.
            // Skip the rebuild + layout machinery; just walk the tree
            // tagging needs_paint + descendant_needs_paint so the paint
            // cache invalidates these elements without re-running build().
            if !paint_only.is_empty() {
                self.mark_paint_only_from_set_with_roots(&paint_only, reactive_roots);
            }
            dirty_ids.clear();
            paint_only.clear();
            self.rebuild_dirty_scratch = dirty_ids;
            self.paint_dirty_scratch = paint_only;
        }

        match self.root.as_mut() {
            Some(tree) => {
                let element = tree.root_mut();
                // Check type match first - must replace if types differ
                // Compare the view's expected element type with the actual element type
                let type_matches = view.expected_element_type_id() == element.element_type_id();

                if !type_matches {
                    // Type mismatch - replace entire root
                    self.replace_root(view, build_ctx, mount_ctx);
                    return self.needs_layout;
                }

                // Types match - check dirty-skip
                // IMPORTANT: Only skip if element HAS dirty flags AND they're clean.
                // Elements without dirty flags must always be rebuilt.
                let has_dirty_tracking = element.dirty_flags_mut().is_some();
                let any_dirty = element.any_dirty();
                if has_dirty_tracking && !any_dirty {
                    metrics::metrics().inc_dirty_skip();
                    return false;
                }

                // Set current element ID before rebuild (for dependency tracking)
                build_ctx.set_current_element(Some(element.element_id()));
                build_ctx.reset_slot_counter();

                let transaction = Self::element_transaction(build_ctx, element);

                // Dirty - rebuild
                let rebuild_result = if let Some(transaction) = transaction {
                    build_ctx.with_transaction(transaction, |ctx| view.rebuild_any(element, ctx))
                } else {
                    view.rebuild_any(element, build_ctx)
                };
                if let Some(outcome) = rebuild_result {
                    if let Some(flags) = element.dirty_flags_mut() {
                        flags.clear_rebuild();
                    }
                    Self::refresh_descendant_dirty(element);

                    let structural = outcome.is_structural();
                    let changed = outcome.any_change();
                    if changed {
                        self.needs_layout = true;
                        self.content_version = self.content_version.wrapping_add(1);
                        // Surface the root's own change for incremental relayout
                        // (layout-engine-v2 Phase 6). A full-tree reconcile
                        // (global description change, or a root that is itself
                        // the changed element) does not pass through the dirty
                        // registry, so the container would otherwise not know the
                        // root needs re-measuring on a content-only frame.
                        self.layout_dirty_ids.insert(element.element_id());
                    }
                    if structural {
                        // Only topology-keyed caches care here —
                        // ContentChanged frames leave structural_version
                        // pinned so hit-test + dirty-path caches survive.
                        // See ADR-021.
                        self.dirty_path_index.invalidate();
                        self.structural_version = self.structural_version.wrapping_add(1);
                        // After a structural rebuild, traverse lifecycle to
                        // handle newly added children. The lifecycle wrapper
                        // makes already-mounted element instances no-ops.
                        //
                        // Gated on `structural` (audit G6): fresh,
                        // unmounted children can only exist after a
                        // `StructureChanged` outcome — G1 made structural
                        // outcomes trustworthy (the legacy bool path maps
                        // changed=true to StructureChanged conservatively),
                        // and components that build children outside their
                        // own reconcile (VirtualGrid cells, overlay subtrees)
                        // self-mount via a retained MountContext. Running
                        // the walk on ContentChanged / NoChange frames paid
                        // one set_current_element_id + virtual on_mount +
                        // restore per NODE per frame for zero work.
                        #[cfg_attr(
                            not(any(test, feature = "test-introspection")),
                            allow(unused_variables)
                        )]
                        let visited = Self::mount_tree(element, mount_ctx);
                        #[cfg(any(test, feature = "test-introspection"))]
                        {
                            self.mount_walk_visits =
                                self.mount_walk_visits.saturating_add(visited as u64);
                        }
                    } else {
                        // Cheap insurance while G1 beds in: a non-structural
                        // frame must leave no unmounted node behind. Debug
                        // builds verify; remove once the structural-outcome
                        // contract has earned trust in production.
                        #[cfg(debug_assertions)]
                        Self::debug_assert_subtree_mounted(element);
                    }
                } else {
                    // rebuild_any returned None - shouldn't happen after type check
                    self.replace_root(view, build_ctx, mount_ctx);
                }

                // Clear current element ID after rebuild
                build_ctx.finish_slot_recording();
                build_ctx.set_current_element(None);
            }
            None => {
                // No existing element - build new
                self.build_root(view, build_ctx, mount_ctx);
            }
        }

        self.needs_layout
    }

    /// Mark elements dirty from a set of IDs (single tree traversal).
    #[cfg(test)]
    fn mark_dirty_from_set(&mut self, dirty_ids: &FxHashSet<ElementId>) {
        self.mark_dirty_from_set_with_roots(dirty_ids, &mut []);
    }

    /// Mark elements dirty from a set of IDs in the main and auxiliary trees.
    fn mark_dirty_from_set_with_roots(
        &mut self,
        dirty_ids: &FxHashSet<ElementId>,
        reactive_roots: &mut [&mut dyn ReactiveRoot],
    ) {
        if let Some(root) = &mut self.root {
            if self.dirty_path_index.is_empty() {
                self.dirty_path_index
                    .rebuild(root.root(), self.structural_version);
            }
            let report = self
                .dirty_path_index
                .mark_dirty_paths(root.root_mut(), dirty_ids);
            for _ in 0..report.hit_count {
                metrics::metrics().inc_dirty_path_hit();
            }
            for _ in 0..report.miss_count {
                metrics::metrics().inc_dirty_path_miss();
            }
            if !report.missed_ids.is_empty() {
                // Path-index misses come in two distinct flavors that the
                // pre-G5 fallback conflated:
                //
                // - STALE PATH: the id IS in the tree, but at a position
                //   the index no longer describes. The full walk below
                //   finds and marks it, and re-collecting the index is
                //   exactly what makes the next mark hit.
                // - ABSENT ID: the id names no live element — a dead
                //   subscriber (async write to an unmounted id) or any
                //   other non-element id. The walk finds nothing, and a
                //   re-collect can never help: the collect pass would not
                //   index the id either. Re-collecting here paid one
                //   `Arc<[usize]>` per element on EVERY frame such an id
                //   was marked (audit G5).
                //
                // `mark_dirty_in_tree` reports whether any missed id was
                // actually found-and-marked, so the invalidate + rebuild
                // runs only in the stale-path case.
                let any_found = Self::mark_dirty_in_tree(root.root_mut(), &report.missed_ids);
                if any_found {
                    self.dirty_path_index.invalidate();
                    self.dirty_path_index
                        .rebuild(root.root(), self.structural_version);
                }
            }
        }
        for root in reactive_roots {
            root.visit_reactive_roots_mut(&mut |element| {
                Self::mark_dirty_in_tree(element, dirty_ids);
            });
        }
    }

    /// Traverse tree and mark any element whose ID is in the dirty set.
    ///
    /// A found id marks its WHOLE SUBTREE rebuild-dirty, not just the
    /// element itself: a registry-marked element is an explicit
    /// subscriber (`ReactiveContext::read` / `Binding` route) whose view is
    /// about to re-run with changed data, so every child view that
    /// rebuild constructs is fresh — the per-child dirty-skip in
    /// [`Self::reconcile_any_with_outcome`] would otherwise discard the
    /// fresh views one level below the subscriber and freeze the UI at
    /// its old content. This is the subscriber-subtree-scoped form of
    /// [`Self::force_full_tree_reconcile`] blanket, scoped to a subscriber
    /// subtree.
    ///
    /// An element that keeps no dirty flags is found all the same: it is
    /// rebuilt whenever a pass reaches it, and the aggregate set on its
    /// ancestors here is what brings the pass to it. Its subtree is left
    /// unmarked. The elements that keep no flags and mark themselves (a
    /// scroll view or a virtual grid when a scroll run comes to rest, a
    /// popup or a modal when its visibility is written) describe their
    /// children from the view their parent hands them, not from the source
    /// that marked them, so the dirty-skip below them discards nothing; and
    /// a virtual grid's children are the cells it retains, which nothing
    /// describes again until the grid windows them, so a mark set on them
    /// here would stay and stop every boundary in a cell from replaying.
    ///
    /// Returns whether an id from `dirty_ids` was found in this subtree.
    /// The missed-id fallback in
    /// [`Self::mark_dirty_from_set_with_roots`] keys its index
    /// re-collect on this: `false` means every missed id is absent from
    /// the tree, so rebuilding the index could not serve it any better
    /// (audit G5).
    fn mark_dirty_in_tree(element: &mut dyn AnyElement, dirty_ids: &FxHashSet<ElementId>) -> bool {
        // Check if this element is in the dirty set
        let id = element.element_id();
        let found = dirty_ids.contains(&id);
        if found && element.dirty_flags_mut().is_some() {
            Self::mark_tree_dirty(element);
            return true;
        }

        // Always recurse - children might be dirty even if parent isn't
        let mut child_dirty = false;
        for child in element.children_mut() {
            child_dirty |= Self::mark_dirty_in_tree(child.as_mut(), dirty_ids);
        }

        if child_dirty && let Some(flags) = element.dirty_flags_mut() {
            flags.mark_descendant_dirty();
        }

        found || child_dirty
    }

    /// Apply pending paint-only dirty marks to the element tree without
    /// running a reconcile pass.
    ///
    /// The container calls this on frames whose only dirt is paint-only (a
    /// render-only animation like `PulseOpacity`, or a `DirtyKind::Paint`
    /// observable) so the affected elements repaint from the retained
    /// primitive cache without a view-factory recompose. Mirrors the
    /// paint-only prologue inside [`Self::reconcile_with_reactive_roots`];
    /// overlays live in the unified root tree, so no extra reactive roots
    /// are needed.
    pub(crate) fn apply_paint_only(&mut self, paint_ids: &FxHashSet<ElementId>) {
        self.mark_paint_only_from_set_with_roots(paint_ids, &mut []);
    }

    /// Mark elements in the paint-only set with `DirtyFlags::mark_paint()`
    /// and their ancestors with `descendant_needs_paint` — without
    /// touching `needs_rebuild` or `needs_layout`. The retained primitive
    /// cache (Phase 3/4) reads these flags during the paint walk and
    /// invalidates only the affected primitive slots.
    ///
    /// Routes through the [`DirtyPathIndex`] exactly like
    /// [`Self::mark_dirty_from_set_with_roots`] (audit I2): O(dirty ×
    /// depth) path navigation instead of the previous full-tree walk —
    /// the producer-side hot path for ADR-032's idle dashboards, where a
    /// per-tick `DirtyKind::Paint` mark otherwise paid O(tree) every
    /// animation frame. Missed ids fall back to the full walk with the
    /// G5 found/absent discrimination: only a found-but-stale path
    /// re-collects the index; absent ids (dead subscribers writing after
    /// unmount) can never be served by a re-collect and skip it.
    fn mark_paint_only_from_set_with_roots(
        &mut self,
        paint_ids: &FxHashSet<ElementId>,
        reactive_roots: &mut [&mut dyn ReactiveRoot],
    ) {
        if let Some(root) = &mut self.root {
            if self.dirty_path_index.is_empty() {
                self.dirty_path_index
                    .rebuild(root.root(), self.structural_version);
            }
            let report = self
                .dirty_path_index
                .mark_paint_paths(root.root_mut(), paint_ids);
            for _ in 0..report.hit_count {
                metrics::metrics().inc_dirty_path_hit();
            }
            for _ in 0..report.miss_count {
                metrics::metrics().inc_dirty_path_miss();
            }
            #[cfg(any(test, feature = "test-introspection"))]
            {
                self.paint_mark_visits =
                    self.paint_mark_visits.saturating_add(report.nodes_visited);
            }
            if !report.missed_ids.is_empty() {
                // Same two miss flavors as the rebuild axis (audit G5):
                // a STALE PATH names a live element the full walk below
                // finds and marks — re-collecting the index makes the
                // next mark hit; an ABSENT ID names no live element, so
                // a re-collect could never index it and is pure waste.
                let (any_found, visited) =
                    Self::mark_paint_only_in_tree(root.root_mut(), &report.missed_ids);
                #[cfg(any(test, feature = "test-introspection"))]
                {
                    self.paint_mark_visits = self.paint_mark_visits.saturating_add(visited);
                }
                #[cfg(not(any(test, feature = "test-introspection")))]
                let _ = visited;
                if any_found {
                    self.dirty_path_index.invalidate();
                    self.dirty_path_index
                        .rebuild(root.root(), self.structural_version);
                }
            }
        }
        for root in reactive_roots {
            root.visit_reactive_roots_mut(&mut |element| {
                let _ = Self::mark_paint_only_in_tree(element, paint_ids);
            });
        }
    }

    /// Recursive helper for [`Self::mark_paint_only_from_set_with_roots`].
    /// Mirrors [`Self::mark_dirty_in_tree`] but uses paint-only flags so
    /// the reconciler's dirty-skip check sees the element as rebuild-clean
    /// and the paint walk picks it up via `needs_paint`.
    ///
    /// Returns `(any_found, nodes_visited)`: the find/absent
    /// discrimination feeds the G5-style index-recollect decision, the
    /// visit count feeds the I2 instrumentation. An element that keeps no
    /// dirty flags counts as found: it is painted whenever its parent
    /// paints, and the aggregate set on its ancestors here is what a
    /// repaint boundary above it reads before replaying a capture.
    fn mark_paint_only_in_tree(
        element: &mut dyn AnyElement,
        paint_ids: &FxHashSet<ElementId>,
    ) -> (bool, u64) {
        let id = element.element_id();
        let self_dirty = paint_ids.contains(&id);
        if self_dirty && let Some(flags) = element.dirty_flags_mut() {
            flags.mark_paint_covered();
        }

        let mut child_dirty = false;
        let mut visited = 1u64;
        for child in element.children_mut() {
            let (dirty, child_visits) = Self::mark_paint_only_in_tree(child.as_mut(), paint_ids);
            child_dirty |= dirty;
            visited += child_visits;
        }

        if child_dirty && let Some(flags) = element.dirty_flags_mut() {
            flags.mark_descendant_needs_paint();
        }

        (self_dirty || child_dirty, visited)
    }

    /// Clear `needs_paint` / `descendant_needs_paint` across the tree once
    /// the paint pass has consumed them.
    ///
    /// Symmetric counterpart to [`Self::mark_paint_only_in_tree`]: that
    /// walk SETS the paint flags when state changes; this one CLEARS them
    /// after `render` has serviced them. Without it the flags only ever
    /// accumulated. Every element is built via
    /// `DirtyFlags::needs_rebuild()` (which implies `needs_paint = true`),
    /// and the *only* production site that cleared `needs_paint` was
    /// `RepaintBoundary`'s own `rebuild` (its own flag, on rebuild frames).
    /// So any element that went paint-dirty stayed paint-dirty forever, and
    /// every `RepaintBoundary` upstream saw `any_paint_dirty()` permanently
    /// true (`cache_is_valid`, repaint_boundary.rs) — its retained
    /// primitive cache could never re-validate, paying a guaranteed
    /// miss + record + replay every frame (measured ~3x worse than no
    /// boundary on the `workspace_multipanel` gate). This is the
    /// `needs_paint` twin of the never-cleared `needs_layout` bug fixed in
    /// `LifecycleElement::layout`.
    ///
    /// Runs after the render walk, so the only reader of these flags
    /// (`RepaintBoundary::cache_is_valid`) has already observed them this
    /// frame.
    pub(crate) fn clear_paint_flags(&mut self) {
        if let Some(root) = &mut self.root {
            let visited = Self::clear_paint_in_tree(root.root_mut());
            #[cfg(any(test, feature = "test-introspection"))]
            {
                self.paint_clear_visits = self.paint_clear_visits.saturating_add(visited);
            }
            #[cfg(not(any(test, feature = "test-introspection")))]
            let _ = visited;
        }
    }

    /// Aggregate-gated variant of [`Self::clear_paint_flags`] (audit
    /// I2): descends only into `descendant_needs_paint` subtrees,
    /// resetting the aggregate on the way down, so a pure paint tick's
    /// post-frame clear costs O(marked paths × fanout) instead of
    /// O(tree).
    ///
    /// # Safety precondition (enforced by the caller's classification)
    ///
    /// Sound ONLY when every `needs_paint` set since the previous clear
    /// is covered by a `descendant_needs_paint` aggregate on its
    /// ancestors — true for registry paint-kind marks, whose two mark
    /// paths both aggregate ([`DirtyPathIndex::mark_paint_paths`] along
    /// cached paths; [`Self::mark_paint_only_in_tree`] bottom-up), and for
    /// event paint outcomes (ADR-016), whose automatic mark is followed by
    /// a walk of the delivery path that sets the aggregate. The other
    /// `needs_paint` producers — a handler's own `DirtyFlags::mark_*`
    /// call, rebuild-implied paint, layout-implied paint, and fresh
    /// builds — set NO ancestor aggregate, so frames that ran such a
    /// dispatch, a reconcile, or a real layout pass must take
    /// [`Self::clear_paint_flags`] instead. `ViewContainer` classifies
    /// frames accordingly and poisons the classification on any
    /// non-neutral frame; debug builds check after each scoped clear that
    /// no flag survived it ([`Self::assert_no_paint_flag_left`]).
    ///
    /// Flagless elements (`dirty_flags_mut() == None`) cannot hold an
    /// aggregate, so the descent passes through them unconditionally —
    /// flagged descendants beyond them stay reachable.
    pub(crate) fn clear_paint_flags_scoped(&mut self) {
        if let Some(root) = &mut self.root {
            let visited = Self::clear_marked_paint_in_tree(root.root_mut());
            #[cfg(any(test, feature = "test-introspection"))]
            {
                self.paint_clear_visits = self.paint_clear_visits.saturating_add(visited);
            }
            #[cfg(not(any(test, feature = "test-introspection")))]
            let _ = visited;
        }
    }

    /// Panic if any element still has a paint flag set (`needs_paint` or
    /// `descendant_needs_paint`): the debug check run after
    /// [`Self::clear_paint_flags_scoped`]. A flag left set came from a
    /// channel that set it without the ancestor aggregate and without
    /// disqualifying the scoped walk; the full walk would have cleared it.
    /// A leftover aggregate is as wrong as a leftover `needs_paint`: the
    /// next scoped clear would descend into a clean subtree and a repaint
    /// boundary above it would miss its cache. Walks the whole tree, so it
    /// runs only in debug builds; the child path is built only on failure.
    #[cfg(debug_assertions)]
    pub(crate) fn assert_no_paint_flag_left(&mut self) {
        // Mirrors the full clear's walk: an element whose flags it can
        // reach (`dirty_flags_mut`) and the children it descends into.
        // Returns the first flagged element's id and flags, with its child
        // path collected in reverse while the recursion unwinds.
        fn find(
            element: &mut dyn AnyElement,
        ) -> Option<(ElementId, crate::component::DirtyFlags, Vec<usize>)> {
            let id = element.element_id();
            if let Some(flags) = element
                .dirty_flags_mut()
                .filter(|flags| flags.any_paint_dirty())
            {
                return Some((id, *flags, Vec::new()));
            }
            element
                .children_mut()
                .iter_mut()
                .enumerate()
                .find_map(|(index, child)| {
                    find(child.as_mut()).map(|(id, flags, mut path)| {
                        path.push(index);
                        (id, flags, path)
                    })
                })
        }
        let Some(root) = self.root_mut() else {
            return;
        };
        if let Some((id, flags, mut path)) = find(root) {
            path.reverse();
            let flag = if flags.needs_paint() {
                "needs_paint"
            } else {
                "descendant_needs_paint"
            };
            panic!(
                "element {id:?} at child path {path:?} still has {flag} after the scoped \
                 paint-flag clear: its flag was set without the descendant_needs_paint \
                 aggregate on its ancestors, and nothing disqualified the scoped clear",
            );
        }
    }

    /// Recursive helper for [`Self::clear_paint_flags_scoped`]: clear
    /// this node's paint flags, then descend only where the (just-reset)
    /// aggregate said a marked descendant lives — or unconditionally
    /// through flagless nodes, which cannot carry the aggregate.
    fn clear_marked_paint_in_tree(element: &mut dyn AnyElement) -> u64 {
        let descend = match element.dirty_flags_mut() {
            Some(flags) => {
                let descend = flags.descendant_needs_paint();
                flags.clear_paint();
                flags.set_descendant_needs_paint(false);
                descend
            }
            None => true,
        };
        let mut visited = 1u64;
        if descend {
            for child in element.children_mut() {
                visited += Self::clear_marked_paint_in_tree(child.as_mut());
            }
        }
        visited
    }

    /// Recursive helper for [`Self::clear_paint_flags`].
    ///
    /// The walk is unconditional — it mirrors the always-recursing
    /// [`Self::mark_dirty_in_tree`] rather than short-circuiting on a
    /// "subtree is paint-clean" aggregate, because no complete aggregate
    /// exists on the frames this variant serves: `descendant_needs_paint`
    /// is set only by the registry paint-mark paths and the walk that
    /// follows an event paint outcome, while a freshly-built or rebuilt
    /// element carries `needs_paint = true` with ancestors that know
    /// nothing about it (`any_dirty()` covers rebuild, not paint), and a
    /// handler's own `DirtyFlags::mark_*` call likewise aggregates
    /// nothing. A paint-dirty leaf on such frames is reachable only by
    /// visiting it.
    /// Per-node cost is a couple of bool writes — far below the
    /// per-primitive emit + clone the paint pass it follows already paid.
    ///
    /// Audit I2 split the lifecycle: pure paint ticks — where the
    /// aggregate-covered marks ARE the only producers and the aggregate is
    /// complete — take [`Self::clear_paint_flags_scoped`] (O(changed));
    /// every other frame keeps this full walk, whose O(tree) cost is
    /// dominated by the reconcile / event / layout work that classified
    /// the frame in the first place.
    fn clear_paint_in_tree(element: &mut dyn AnyElement) -> u64 {
        if let Some(flags) = element.dirty_flags_mut() {
            flags.clear_paint();
            flags.set_descendant_needs_paint(false);
        }
        let mut visited = 1u64;
        for child in element.children_mut() {
            visited += Self::clear_paint_in_tree(child.as_mut());
        }
        visited
    }

    /// Build a new root element from a view.
    ///
    /// The blanket `<V: View as AnyView>::build_any` impl pre-allocates the
    /// element id and publishes it on both `BuildContext::current_element_id`
    /// and the framework's `PENDING_BUILD_ID` thread-local before invoking
    /// `View::build`. Element constructors transparently adopt that id
    /// (via `ElementId::new` consuming the TLS slot), so reactive state
    /// reads and observable subscriptions during the initial build attach
    /// to the same id the element ends up presenting on subsequent
    /// rebuilds.
    ///
    /// `build_mounted_node` then runs `View::rebuild` once as an
    /// element-finalize pass. This pass is no longer load-bearing for
    /// subscription establishment, but some elements (e.g.
    /// `RepaintBoundary`) do post-build cache invariant work in their
    /// rebuild that would otherwise have to be duplicated in every
    /// element's build.
    fn build_root(
        &mut self,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
    ) {
        let element = Self::build_mounted_node(view, build_ctx, mount_ctx);
        self.root = Some(ElementTree::new(element));
        self.needs_layout = true;
        // Fresh root is a topology mutation: bumps BOTH versions.
        self.structural_version = self.structural_version.wrapping_add(1);
        self.content_version = self.content_version.wrapping_add(1);
        self.rebuild_dirty_path_index();
    }

    /// Build, finalize, and mount a managed element subtree.
    pub(crate) fn build_mounted_node(
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
    ) -> ElementNode {
        let mut element = view.build_any(build_ctx);
        // Run rebuild once so element-specific post-build hooks
        // (e.g. RepaintBoundary clearing its paint dirty flag to
        // satisfy its cache invariant) execute. Reactive subscriptions
        // have already been wired during build_any's trampoline, so
        // this is no longer required for subscription correctness.
        Self::finalize_built_element(&mut element, view, build_ctx);

        Self::mount_node(&mut element, mount_ctx);
        element
    }

    /// Run `View::rebuild` once on a freshly-built element so element
    /// types can do post-build invariant work that they implement in
    /// their `rebuild` rather than duplicating in `build`.
    fn finalize_built_element(
        element: &mut ElementNode,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
    ) {
        let previous_id = build_ctx.current_element_id();
        build_ctx.set_current_element(Some(element.element_id()));
        build_ctx.reset_slot_counter();
        let transaction = Self::element_transaction(build_ctx, element.as_ref());
        let _ = if let Some(transaction) = transaction {
            build_ctx.with_transaction(transaction, |ctx| view.rebuild_any(element.as_mut(), ctx))
        } else {
            view.rebuild_any(element.as_mut(), build_ctx)
        };
        build_ctx.finish_slot_recording();
        if let Some(flags) = element.dirty_flags_mut() {
            flags.clear_rebuild();
        }
        Self::refresh_descendant_dirty(element.as_mut());
        build_ctx.set_current_element(previous_id);
    }

    /// Recompute the cached descendant-dirty bits from immediate children,
    /// for BOTH the rebuild axis (`descendant_dirty`) and the layout axis
    /// (`descendant_needs_layout`), in one pass.
    ///
    /// The layout aggregate is load-bearing. A reconcile clears an element's
    /// `needs_rebuild` but DELIBERATELY leaves `needs_layout` set (the residue
    /// the per-element layout memo relies on). That leaves the element
    /// "layout-dirty but rebuild-clean": `any_dirty()` (the rebuild axis)
    /// reports false, so without a separate layout aggregate every ancestor
    /// looks clean and every layout cache that gates on the rebuild axis or
    /// its own `needs_layout` (the per-element memo in `LifecycleElement::layout`
    /// AND container child-size caches like `StackElement::layout`) hits — the
    /// layout pass never descends and the layout-dirty descendant is never
    /// re-measured. Live, that surfaced as a widget built but never laid out →
    /// rendered blank.
    ///
    /// `descendant_needs_layout` is kept DISTINCT from this element's own
    /// `needs_layout` on purpose: a container's self-`needs_layout` (e.g. a
    /// stack spacing change) must NOT force its children to re-measure, while
    /// `descendant_needs_layout` must. Because the reconcile refreshes
    /// bottom-up, a child's `any_layout_dirty()` already reflects its own
    /// subtree by the time the parent reads it, so the aggregate propagates
    /// the full way up the reconciled path. The layout walk clears it as it
    /// unwinds, so it does not latch across quiet frames.
    fn refresh_descendant_dirty(element: &mut dyn AnyElement) -> bool {
        let mut descendant_dirty = false;
        let mut descendant_needs_layout = false;
        for child in element.children() {
            descendant_dirty |= child.any_dirty();
            descendant_needs_layout |= child.dirty_flags().any_layout_dirty();
            if descendant_dirty && descendant_needs_layout {
                break;
            }
        }
        if let Some(flags) = element.dirty_flags_mut() {
            flags.set_descendant_dirty(descendant_dirty);
            flags.set_descendant_needs_layout(descendant_needs_layout);
            flags.any_rebuild_dirty()
        } else {
            descendant_dirty
        }
    }

    fn element_transaction(
        build_ctx: &BuildContext<'_>,
        element: &dyn AnyElement,
    ) -> Option<crate::animation::Transaction> {
        let transaction = build_ctx.pending_transaction_for(element.element_id())?;
        Some(build_ctx.transaction().merged(transaction))
    }

    /// Replace the root element with a new one from a different view type.
    fn replace_root(
        &mut self,
        view: &dyn AnyView,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
    ) {
        // Unmount old element (children first, then parent) with state cleanup
        if let Some(mut old) = self.root.take() {
            // Enter the runtime so any spawn from a child's on_unmount finds
            // an ambient context. Held across the entire unmount walk.
            let _guard = self.runtime.enter();
            Self::unmount_node_with_cleanup(
                old.root_node_mut(),
                self.state_storage.as_ref(),
                &self.runtime,
            );
        }

        // Build and mount new element
        self.build_root(view, build_ctx, mount_ctx);
    }

    /// Recursively mount a managed element node.
    fn mount_node(element: &mut ElementNode, ctx: &mut MountContext) {
        Self::mount_tree(element.as_mut(), ctx);
    }

    /// Recursively unmount a managed element node with state cleanup.
    fn unmount_node_with_cleanup(
        element: &mut ElementNode,
        storage: Option<&Arc<RwLock<StateStorage>>>,
        runtime: &RuntimeContext,
    ) {
        Self::unmount_tree_with_cleanup(element.as_mut(), storage, runtime);
    }

    /// Unmount an element tree — the single teardown entry point.
    ///
    /// Parent pre-descendant teardown runs first, then children are unmounted
    /// depth-first, then the element's state and final `on_unmount` hook are
    /// released. Every reactive route is owned by a stored exact lease, so
    /// ordinary field/lifecycle drops perform O(live edges) teardown without
    /// collecting IDs or scanning a process-wide publisher registry.
    /// `ElementId`s are monotonic and never recycled, so skipping state cleanup
    /// leaks the removed elements' state for the life of the process — pass the storage
    /// whenever a context is available
    /// ([`crate::component::BuildContext::state_storage`],
    /// [`crate::component::LayoutCtx::state_storage`],
    /// [`LifecycleContext::state_storage`]).
    ///
    /// Callers also thread a [`RuntimeContext`] (via the surrounding
    /// context's `runtime_context()` / `LifecycleContext::runtime`); the
    /// typed `ctx.runtime()` path from `on_unmount` requires it.
    ///
    /// When tearing down several trees in one operation (scroll recycling,
    /// overlay batch removal), prefer [`Self::unmount_trees_with_cleanup`] so
    /// every hook observes one coherent lifecycle context.
    ///
    /// Passing `storage: None` from production code is always a bug —
    /// only tests may pass `None` (see [`Self::unmount_tree`]).
    ///
    /// # Example
    ///
    /// ```ignore
    /// // In a container rebuild when replacing a type-mismatched child:
    /// Reconciler::unmount_tree_with_cleanup(
    ///     elements[idx].as_mut(),
    ///     ctx.state_storage(),
    ///     ctx.runtime_context().expect("rebuild requires runtime"),
    /// );
    /// elements[idx] = new_view.build_any(ctx);
    /// ```
    pub(crate) fn unmount_tree_with_cleanup(
        element: &mut dyn AnyElement,
        storage: Option<&Arc<RwLock<StateStorage>>>,
        runtime: &RuntimeContext,
    ) {
        Self::unmount_trees_with_cleanup(std::iter::once(element), storage, runtime);
    }

    /// Batch form of [`Self::unmount_tree_with_cleanup`]. Exact reactive
    /// leases make this independent of every unrelated source in the process;
    /// batching exists only to share the lifecycle timestamp/runtime/storage
    /// snapshot across the removed trees.
    pub(crate) fn unmount_trees_with_cleanup<'a, I>(
        elements: I,
        storage: Option<&Arc<RwLock<StateStorage>>>,
        runtime: &RuntimeContext,
    ) where
        I: IntoIterator<Item = &'a mut dyn AnyElement>,
    {
        // One context per walk: every node's `on_unmount` observes the same
        // timestamp AND the storage this walk cleans — hooks that tear down
        // nested retained subtrees (overlay layers, retained removals) rely
        // on `ctx.state_storage()` to clean those subtrees' slots too.
        let ctx = LifecycleContext::new(std::time::Instant::now(), runtime.clone())
            .with_state_storage(storage.cloned());
        for element in elements {
            Self::unmount_tree_with_ctx(element, storage, &ctx);
        }
    }

    /// Per-node recursion behind [`Self::unmount_trees_with_cleanup`].
    fn unmount_tree_with_ctx(
        element: &mut dyn AnyElement,
        storage: Option<&Arc<RwLock<StateStorage>>>,
        ctx: &LifecycleContext,
    ) {
        // Parent-owned routing resources must detach before descendants can
        // run cleanup hooks that write into those publishers.
        element.on_unmounting_descendants(ctx);

        // Unmount children first (depth-first)
        for child in element.children_mut() {
            Self::unmount_tree_with_ctx(child.as_mut(), storage, ctx);
        }

        // Clean up state if storage is provided.
        let id = element.element_id();
        if let Some(storage) = storage {
            storage.write().remove_element(id);
        }
        element.on_unmount(ctx);
    }

    // ========================================================================
    // Internal lifecycle helpers
    // ========================================================================

    /// Unmount an element tree without state storage cleanup.
    ///
    /// Delegates to [`Self::unmount_tree_with_cleanup`] with `storage:
    /// None`. `None` is only acceptable for trees that provably hold no
    /// `use_state` (in practice there are none — pass the storage via
    /// `unmount_tree_with_cleanup` whenever a ctx is available). Gated to
    /// tests so production teardown cannot regress to the storage-blind
    /// path; the shim exists for context-free lifecycle test fixtures.
    #[cfg(test)]
    pub(crate) fn unmount_tree(element: &mut dyn AnyElement, runtime: &RuntimeContext) {
        Self::unmount_tree_with_cleanup(element, None, runtime);
    }

    /// Mount an element tree recursively.
    ///
    /// Always traverses into children, even when the current element instance is
    /// already mounted. This ensures newly replaced child subtrees get mounted.
    /// Framework-built element nodes carry lifecycle state, so their
    /// `on_mount` callbacks run once per element instance.
    ///
    /// Returns the number of nodes visited so the post-reconcile backstop
    /// walk can account its per-frame cost into
    /// [`Self::mount_walk_visits`] (audit G6). Component self-mount call
    /// sites ignore the count.
    ///
    /// # Example
    ///
    /// ```ignore
    /// // After reconciliation completes:
    /// Reconciler::mount_tree(root.as_mut(), &mut mount_ctx);
    /// ```
    pub(crate) fn mount_tree(element: &mut dyn AnyElement, ctx: &mut MountContext) -> usize {
        // Stash the current element id on the context so the element's
        // on_mount can subscribe its animators to dirty-mark itself via
        // ctx.observe(animation, lane). Restore the previous id afterward
        // so nested calls keep the right value at every depth.
        let element_id = element.element_id();
        let prev = ctx.set_current_element_id(Some(element_id));
        element.on_mount(ctx);
        let mut visited = 1usize;
        for child in element.children_mut() {
            visited += Self::mount_tree(child.as_mut(), ctx);
        }
        ctx.set_current_element_id(prev);
        visited
    }

    /// Debug-only post-reconcile assertion (audit G6): a non-structural
    /// outcome must leave no unmounted node in the tree, otherwise the
    /// structural gate on [`Self::mount_tree`] starved a fresh child of
    /// its `on_mount`. This is interim insurance while the G1
    /// structural-outcome contract beds in — remove it once trusted.
    #[cfg(debug_assertions)]
    fn debug_assert_subtree_mounted(element: &mut dyn AnyElement) {
        debug_assert!(
            element.is_mounted(),
            "non-structural reconcile left element {:?} unmounted — a rebuild \
             created a fresh child without reporting StructureChanged (G1 \
             contract violation); its on_mount will never run",
            element.element_id(),
        );
        for child in element.children_mut() {
            Self::debug_assert_subtree_mounted(child.as_mut());
        }
    }

    /// Get a reference to the root element.
    #[inline]
    pub fn root(&self) -> Option<&dyn AnyElement> {
        self.root.as_ref().map(ElementTree::root)
    }

    /// Get a mutable reference to the root element.
    #[inline]
    pub fn root_mut(&mut self) -> Option<&mut dyn AnyElement> {
        self.root.as_mut().map(ElementTree::root_mut)
    }

    /// Prune completed retained removal transitions in the root tree.
    pub fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        let pruned = self
            .root
            .as_mut()
            .is_some_and(|root| root.root_mut().prune_completed_removals(ctx));
        if pruned {
            // Pruning removes element nodes — a topology mutation that
            // bumps both structural_version (the strict signal) and
            // content_version (the looser one).
            self.structural_version = self.structural_version.wrapping_add(1);
            self.content_version = self.content_version.wrapping_add(1);
            self.rebuild_dirty_path_index();
        }
        pruned
    }

    /// Check if the tree needs re-layout after the last reconciliation.
    #[inline]
    pub fn needs_layout(&self) -> bool {
        self.needs_layout
    }

    /// Clear the needs_layout flag (call after performing layout).
    #[inline]
    pub fn clear_needs_layout(&mut self) {
        self.needs_layout = false;
    }

    /// Check if there is a root element.
    #[inline]
    pub fn has_root(&self) -> bool {
        self.root.is_some()
    }

    /// Take ownership of the root element.
    ///
    /// After this call, the reconciler will have no root element.
    /// The element is not unmounted - crate-internal callers take responsibility.
    #[inline]
    #[cfg(test)]
    pub(crate) fn take_root(&mut self) -> Option<ElementTree> {
        self.dirty_path_index.invalidate();
        let taken = self.root.take();
        if taken.is_some() {
            self.structural_version = self.structural_version.wrapping_add(1);
            self.content_version = self.content_version.wrapping_add(1);
        }
        taken
    }

    // ========================================================================
    // Static reconciliation with dirty-skip logic
    // ========================================================================

    /// Reconcile a type-erased view with an existing element, skipping clean subtrees.
    ///
    /// This is used by containers to reconcile children with dirty-skip optimization.
    /// If the element and all descendants are clean (no dirty flags), the rebuild
    /// is skipped entirely.
    ///
    /// Also manages `current_element_id` in BuildContext for reactive dependency tracking.
    ///
    /// # Returns
    ///
    /// A tuple of `(changed, type_matched)`:
    /// - `changed`: Whether the element was modified.
    /// - `type_matched`: Whether the view type matched the element type.
    ///
    /// If `type_matched` is false, the caller must replace the element.
    ///
    /// Convenience wrapper around [`Self::reconcile_any_with_outcome`]
    /// that preserves the legacy `bool` signal — call sites written
    /// before the Phase 3 [`RebuildOutcome`] split (ADR-021) compile
    /// unchanged. Container Views that want the rich outcome (so they
    /// can forward `ContentChanged` vs `StructureChanged` upward) call
    /// [`Self::reconcile_any_with_outcome`] directly.
    pub fn reconcile_any(
        view: &dyn AnyView,
        element: &mut dyn AnyElement,
        ctx: &mut BuildContext,
    ) -> (bool, bool) {
        let (outcome, type_matched) = Self::reconcile_any_with_outcome(view, element, ctx);
        (outcome.any_change(), type_matched)
    }

    /// Reconcile a wrapper view's single child slot, returning the
    /// child's rich [`RebuildOutcome`] — the shared building block for
    /// wrapper `rebuild_outcome` impls (audit G1 step 3).
    ///
    /// Covers the child-side clauses of the three-clause delegation
    /// rule documented on
    /// [`View::rebuild_outcome`](crate::component::View::rebuild_outcome):
    ///
    /// - **Child topology mutation** (clause 2): on a type mismatch —
    ///   a branch or wrapper-stack switch — the old element is handed
    ///   to `retained` (leave transition or unmount), a fresh element
    ///   is built, and the result is `StructureChanged`.
    /// - **Child outcome merge** (clause 3): on a type match the
    ///   child's own outcome passes through unchanged — a deep
    ///   `StructureChanged` reaches the wrapper's parent; a content
    ///   tick stays `ContentChanged`.
    ///
    /// The caller supplies the remaining clause 1: classify its OWN
    /// field changes as `ContentChanged` and
    /// [`RebuildOutcome::merge`] that with this return value.
    pub fn reconcile_child_outcome(
        view: &dyn AnyView,
        child: &mut crate::component::ElementNode,
        child_bounds: crate::layout::Rect,
        retained: &mut crate::component::retained::RetainedRemovals,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let (outcome, matched) = Self::reconcile_any_with_outcome(view, child.as_mut(), ctx);
        if matched {
            return outcome;
        }
        let old = std::mem::replace(child, Self::build_settled(view, ctx));
        retained.retain_or_unmount(
            old,
            child_bounds,
            ctx.transaction(),
            &ctx.lifecycle_context(),
        );
        RebuildOutcome::StructureChanged
    }

    /// Build a child from `view` for a parent that is being reconciled, and
    /// settle it. See [`Self::settle_built_tree`].
    pub(crate) fn build_settled(view: &dyn AnyView, ctx: &mut BuildContext) -> ElementNode {
        let mut node = view.build_any(ctx);
        Self::settle_built_tree(node.as_mut());
        node
    }

    /// Reconcile a type-erased view, returning the rich
    /// [`RebuildOutcome`] of the rebuild.
    ///
    /// Container Views call this in their `View::rebuild_outcome`
    /// override to aggregate child outcomes via
    /// [`RebuildOutcome::merge`] and forward the strictest result to
    /// the reconciler. The reconciler bumps `structural_version` only
    /// when at least one descendant reported `StructureChanged`,
    /// keeping the topology-keyed caches hot on per-tick text content
    /// rewrites. See ADR-021.
    pub fn reconcile_any_with_outcome(
        view: &dyn AnyView,
        element: &mut dyn AnyElement,
        ctx: &mut BuildContext,
    ) -> (RebuildOutcome, bool) {
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_reconcile_visit();
        let type_matches = view.expected_element_type_id() == element.element_type_id();

        if !type_matches {
            // Type mismatch IS a topology mutation.
            return (RebuildOutcome::StructureChanged, false);
        }

        let has_dirty_tracking = element.dirty_flags_mut().is_some();
        if has_dirty_tracking && !element.any_dirty() {
            metrics::metrics().inc_dirty_skip();
            return (RebuildOutcome::NoChange, true);
        }
        #[cfg(feature = "incremental-oracle")]
        crate::incremental_oracle::count_rebuild_run(element.element_id());

        let prev_id = ctx.current_element_id();
        ctx.set_current_element(Some(element.element_id()));
        ctx.reset_slot_counter();

        let transaction = Self::element_transaction(ctx, element);

        let rebuild_result = if let Some(transaction) = transaction {
            ctx.with_transaction(transaction, |ctx| view.rebuild_any(element, ctx))
        } else {
            view.rebuild_any(element, ctx)
        };
        let result = match rebuild_result {
            Some(outcome) => {
                // Record the precise per-element change for layout-engine-v2
                // incremental relayout: only elements whose reconcile actually
                // changed (not unchanged siblings, which the diff leaves as
                // `NoChange`) are marked into the `LayoutOwner` by the
                // container's layout pass. This is the precise signal —
                // `needs_paint` is too broad (a parent rebuild repaints clean
                // children too) and `DirtyFlags::needs_layout` is not cleared
                // in v2 (stale).
                if outcome.any_change()
                    && ctx.records_layout_changes()
                    && let Some(registry) = ctx.dirty_registry()
                {
                    registry.record_layout_changed(element.element_id());
                }
                if let Some(flags) = element.dirty_flags_mut() {
                    flags.clear_rebuild();
                }
                Self::refresh_descendant_dirty(element);
                (outcome, true)
            }
            None => {
                // Shouldn't happen if type_matches — defensive default.
                (RebuildOutcome::StructureChanged, false)
            }
        };

        ctx.finish_slot_recording();
        ctx.set_current_element(prev_id);

        result
    }

    /// Clear the element tree, unmounting all elements.
    pub fn clear(&mut self) {
        let had_root = self.root.is_some();
        if let Some(mut root) = self.root.take() {
            // Enter the runtime so unmount-spawned tasks find an
            // ambient context even when `clear` is called from Drop on
            // a non-async thread.
            let _guard = self.runtime.enter();
            Self::unmount_node_with_cleanup(
                root.root_node_mut(),
                self.state_storage.as_ref(),
                &self.runtime,
            );
        }
        self.needs_layout = false;
        self.dirty_path_index.invalidate();
        if had_root {
            // Full tree teardown is a topology mutation; bump both.
            self.structural_version = self.structural_version.wrapping_add(1);
            self.content_version = self.content_version.wrapping_add(1);
        }
    }

    /// Access the runtime context this reconciler dispatches lifecycle
    /// callbacks against. Used by view-host integrations that need to
    /// reuse the same handle for ambient `enter()` around
    /// non-reconciler-driven dispatch.
    #[inline]
    pub fn runtime_context(&self) -> &RuntimeContext {
        &self.runtime
    }

    /// Read the current *topology* version of the element tree.
    ///
    /// Advances whenever the reconciler observes a structural mutation
    /// (initial mount, root replace, child insert/remove via
    /// [`RebuildOutcome::StructureChanged`], completed-removal pruning,
    /// full clear). Stays stable across content-only rebuilds. See
    /// ADR-021.
    #[inline]
    #[must_use]
    pub fn structural_version(&self) -> u64 {
        self.structural_version
    }

    /// Swap the rebuild-dirty element ids accumulated since the last call
    /// into reusable caller-owned storage — the content-change set marked into the
    /// [`LayoutOwner`](crate::layout::owner::LayoutOwner) for incremental
    /// relayout (layout-engine-v2 Phase 6). Paint-only ids are excluded. The
    /// container drains this every layout pass; on a structural / coarse frame
    /// it clears the ids and does a full relayout instead. Both paths retain
    /// the set's capacity for the next frame.
    pub(crate) fn drain_layout_dirty_ids_into(&mut self, drained: &mut FxHashSet<ElementId>) {
        drained.clear();
        self.layout_dirty_ids_peak
            .record(self.layout_dirty_ids.len());
        std::mem::swap(&mut self.layout_dirty_ids, drained);
    }

    /// Release oversized dirty buffers when the owning window becomes idle.
    /// Pending layout ids survive; the reconcile scratch buffers have already
    /// been consumed and cleared before the window can reach its idle decision.
    pub(crate) fn shrink_idle_capacity(&mut self, now: Instant) {
        for (set, peak) in [
            (&mut self.layout_dirty_ids, &mut self.layout_dirty_ids_peak),
            (
                &mut self.rebuild_dirty_scratch,
                &mut self.rebuild_dirty_scratch_peak,
            ),
            (
                &mut self.paint_dirty_scratch,
                &mut self.paint_dirty_scratch_peak,
            ),
        ] {
            crate::reactive::DirtyRegistry::shrink_idle_set(set, peak, now);
        }
    }

    /// Read the current *content* version of the element tree.
    ///
    /// Advances on any non-`NoChange` rebuild outcome — content-only
    /// AND structural. Strictly looser than
    /// [`Self::structural_version`]. See ADR-021.
    #[inline]
    #[must_use]
    pub fn content_version(&self) -> u64 {
        self.content_version
    }

    /// Legacy single-counter accessor — returns [`Self::content_version`]
    /// for backwards compatibility with callers written before the
    /// Phase 3 split. New code MUST call [`Self::structural_version`] /
    /// [`Self::content_version`] explicitly per ADR-021. This shim
    /// stays deprecated for one commit so downstream callers compile;
    /// it will be removed in a follow-up.
    #[deprecated(note = "Use structural_version() or content_version() explicitly per ADR-021")]
    #[inline]
    #[must_use]
    #[allow(dead_code)]
    pub(crate) fn tree_version(&self) -> u64 {
        self.content_version
    }

    fn rebuild_dirty_path_index(&mut self) {
        if let Some(root) = &self.root {
            self.dirty_path_index
                .rebuild(root.root(), self.structural_version);
        } else {
            self.dirty_path_index.invalidate();
        }
    }

    /// Number of times the dirty-path index actually re-collected its
    /// entries map (cache misses). Cache hits — calls to
    /// `DirtyPathIndex::rebuild` that early-returned because
    /// `tree_version` matched the cached one — do NOT bump this
    /// counter. The `dirty_path_cache_skips_quiet_marks` test pins
    /// the contract that this stays flat across quiet pump frames.
    ///
    /// Test-only: cfg-gated to `test` / `test-introspection` builds so
    /// production binaries do not carry the counter.
    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    #[must_use]
    pub fn dirty_path_rebuild_invocations(&self) -> u64 {
        self.dirty_path_index.rebuild_invocations
    }

    /// Total nodes visited by the post-reconcile backstop mount walk
    /// (audit G6). Content-only and no-change reconcile outcomes must
    /// leave this flat: fresh children can only exist after a
    /// `StructureChanged` outcome (or via a component's own retained
    /// self-mount, which does not count here).
    ///
    /// Test-only: cfg-gated to `test` / `test-introspection` builds so
    /// production binaries do not carry the counter.
    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    #[must_use]
    pub fn mount_walk_visits(&self) -> u64 {
        self.mount_walk_visits
    }

    /// Total tree nodes visited by paint-only marking (audit I2): index
    /// path navigation plus any missed-id fallback walks. One paint
    /// mark on a warmed index must move this by O(depth), not O(tree).
    ///
    /// Test-only: cfg-gated like [`Self::mount_walk_visits`].
    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    #[must_use]
    pub fn paint_mark_visits(&self) -> u64 {
        self.paint_mark_visits
    }

    /// Total tree nodes visited by post-frame paint-flag clearing
    /// (audit I2): the scoped clear must move this by O(marked paths ×
    /// fanout), the full clear by O(tree).
    ///
    /// Test-only: cfg-gated like [`Self::mount_walk_visits`].
    #[cfg(any(test, feature = "test-introspection"))]
    #[inline]
    #[must_use]
    pub fn paint_clear_visits(&self) -> u64 {
        self.paint_clear_visits
    }
}

impl Drop for Reconciler {
    fn drop(&mut self) {
        // Ensure elements are properly unmounted when reconciler is dropped
        self.clear();
    }
}

#[inline]
fn test_runtime_handle() -> tokio::runtime::Handle {
    crate::lifecycle::shared_test_runtime_handle()
}

#[cfg(test)]
mod tests;
