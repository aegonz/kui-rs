//! Rebuild orchestration for [`ViewContainer`].
//!
//! Split out of `container.rs` to keep the rebuild cluster
//! (rebuild + dirty-trigger evaluation + reconcile dispatch +
//! overlay sync + post-rebuild bookkeeping) co-located. The
//! container module itself retains the type definition,
//! construction, accessors, and the per-frame `layout()` /
//! `render()` entry points.
//!
//! Methods continue to live on `impl ViewContainer` so external
//! callers see no API surface change.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::ViewContainer;
use crate::animation::{AnimationPolicy, Transaction};
use crate::component::BuildContext;
use crate::environment::Environment;
use crate::interaction::ElementId;
use crate::lifecycle::MountContext;
use crate::metrics;
use crate::overlay::OverlayRequest;

/// What a reconcile pass and a declarative overlay sync build against: the
/// frame's environment snapshot, its animation transaction, and the mount
/// context for the elements they mount. `rebuild()` builds it on first use
/// and shares it between both, so a frame with nothing to reconcile builds
/// none of it. The snapshot shares the container's environment, so a frame
/// that reconciles does not copy it either.
struct ReconcileInputs {
    environment: Arc<Environment>,
    animation_transaction: Transaction,
    mount_ctx: MountContext,
}

impl ViewContainer {
    /// Rebuild the view tree if the widget provides a view.
    ///
    /// Reconciles explicit full-tree invalidations or exact dirty element
    /// paths against the retained root blueprint. Outside a frame step,
    /// the rebuild marks the target of the work it deferred on its lane as
    /// it returns, since no step takes that work.
    ///
    /// Returns `true` if the tree was rebuilt.
    pub fn rebuild(&mut self) -> bool {
        // A theme switch is reconciled by this rebuild: the sync marks the
        // whole tree before `evaluate_dirty_triggers` takes the mark below,
        // so it asks for no further frame.
        self.sync_theme_controller();
        // Long-press deadline pump (audit G3): a stationary hold
        // produces no input events, so the wall-clock timer wakes the
        // frame loop and the due long-press fires here — before
        // `evaluate_dirty_triggers`, so state written by the gesture's
        // handlers is picked up by this same rebuild.
        self.pump_long_press_deadline();
        // Timer-backed and layout-gated providers can change their emitted
        // request set without dirtying the retained user tree. Drain their
        // clone-shared one-shot before pure-paint/accessibility classification
        // so continuous paint work cannot starve declarative overlay sync.
        self.overlay_sync_pending |= self.overlay_providers.take_sync_requested();
        let should_rebuild_tree = self.evaluate_dirty_triggers();
        self.reconciled = should_rebuild_tree;

        // Pending explicit transactions are drained on every frame, whether
        // or not anything reconciles; taking an empty set allocates nothing.
        let pending_transactions = self.dirty_registry.take_pending_transactions();
        // The environment snapshot, animation transaction and mount context
        // are built on first use: only the reconcile and an overlay sync
        // with something to reconcile need them, so a frame with nothing to
        // reconcile allocates none of them.
        let mut reconcile_inputs: Option<ReconcileInputs> = None;

        let mut pure_paint_frame = false;
        let structural_version_before = self.reconciler.structural_version();
        let (tree_changed, mut session_cancellations) = if should_rebuild_tree {
            let inputs = reconcile_inputs.insert(self.reconcile_inputs());
            self.run_reconcile(
                &inputs.environment,
                inputs.animation_transaction.clone(),
                pending_transactions.clone(),
                &mut inputs.mount_ctx,
            )
        } else {
            // No rebuild-dirty work this frame, but render-only (paint) marks
            // may be pending — an opacity pulse, or a `DirtyKind::Paint`
            // observable. Apply them to the existing tree so the subsequent
            // `render_recorded` pass repaints exactly those elements from the
            // retained primitive cache, without re-running the view factory,
            // reconcile, or layout. (When `should_rebuild_tree` is true, the
            // paint-only set is drained inside `run_reconcile` instead.)
            pure_paint_frame = self.apply_paint_only_marks();
            (false, SmallVec::new())
        };
        // The version is the fast structural signal, but custom containers can
        // accidentally mutate child lists while reporting ContentChanged. Fold
        // topology detection into the routing-id census already required for a
        // changed tree so those lossy outcomes enter the safe-miss epoch too.
        let routing_topology_changed = tree_changed && self.refresh_id_to_path_detecting_changes();
        let topology_changed = (should_rebuild_tree
            && self.reconciler.structural_version() != structural_version_before)
            || routing_topology_changed;
        if topology_changed {
            self.mark_spatial_tree_awaiting_layout();
        } else if tree_changed {
            // Topology and cached positional slots still align, but a
            // content-only rebuild can change hit-test transparency,
            // participation, signal occlusion, or cursor policy immediately.
            // Force live contract validation without materializing the index.
            self.mark_spatial_geometry_unknown();
        }

        // Skip the declarative overlay sync on pure paint frames (audit
        // G8): a frame whose only dirt is paint marks — a render-only
        // animation tick or a `DirtyKind::Paint` data tick — ran no
        // recompose and dispatched no input since the last sync, so
        // neither overlay-request source can have moved: element state
        // mutates through recompose (covered by `should_rebuild_tree`)
        // or through event dispatch (covered by `overlay_sync_pending`,
        // raised by every input entry point — e.g. follow-cursor tooltip
        // anchors move on MouseMoved). Mark-free closure drift inside a
        // request's `build_view` (interior-mutable state captured by the
        // overlay closure) is the one source this defers from a paint
        // tick to the next non-paint frame; frames with NO dirt at all
        // keep the unconditional catch-all sync, so the tree-clean overlay
        // reconcile contract (audit G4 routing tests) is unchanged.
        let accessibility_only_frame = !should_rebuild_tree
            && !pure_paint_frame
            && !self.overlay_sync_pending
            && self.dirty_registry.has_accessibility_changed();
        let (overlay_change, overlay_session_cancellations) =
            if (pure_paint_frame && !self.overlay_sync_pending) || accessibility_only_frame {
                (crate::overlay::OverlayChange::NONE, SmallVec::new())
            } else {
                let input_synced = self.overlay_sync_pending;
                self.overlay_sync_pending = false;
                // The provider-generation gate (audit C-019) applies only on
                // recompose and input frames — the hot per-frame paths where
                // a clean provider guarantees unchanged content props. The
                // no-dirt catch-all sync (neither flag) keeps the explicit
                // unconditional content reconcile: it is the designated
                // pickup point for mark-free closure drift inside a
                // request's `build_view` (the tree-clean overlay reconcile
                // contract, audit G4 routing tests).
                let requests = self.collect_declarative_overlay_requests();
                if requests.is_empty() && self.declarative_overlays.is_empty() {
                    // No request to show or update and no declarative
                    // overlay left to dismiss: the sync has nothing to
                    // reconcile, so it builds no context for it.
                    (crate::overlay::OverlayChange::NONE, SmallVec::new())
                } else {
                    let ReconcileInputs {
                        environment,
                        animation_transaction,
                        mut mount_ctx,
                    } = reconcile_inputs
                        .take()
                        .unwrap_or_else(|| self.reconcile_inputs());
                    self.run_overlay_sync(
                        requests,
                        &environment,
                        animation_transaction,
                        pending_transactions,
                        &mut mount_ctx,
                        should_rebuild_tree || input_synced,
                    )
                }
            };
        session_cancellations.extend(overlay_session_cancellations);
        if overlay_change.positional && !overlay_change.structural {
            // Same overlay topology and interaction contract; cached slots
            // still describe one coherent frame until layout applies the new
            // anchor. Use exact live-tree queries and refresh the index lazily.
            self.mark_spatial_geometry_unknown();
        }

        self.finalize_rebuild(tree_changed, overlay_change, tree_changed);
        self.cancel_pointer_sessions_requested_by_rebuild(&session_cancellations);

        // `FocusState` is a direct dependency of its bound focusable, so a
        // programmatic request wakes that element for rebuild. The rebuild can
        // legitimately reconcile to `NoChange`: `pending` is routing state,
        // not view description, and therefore needs no geometry work. Drain
        // requests here whenever the retained tree is already spatially
        // stable instead of waiting for an unrelated future layout pass.
        //
        // When this rebuild changed geometry/topology, `needs_layout` remains
        // true and the established post-layout drain owns the request. That
        // preserves correct bounds for focus reveal and lets a request for a
        // conditionally mounted element resolve only after its first layout.
        if !self.needs_layout {
            let request_generation = self.focus_request_census();
            if request_generation != self.focus_request_generation_seen {
                // Claim before walking, matching the post-layout drain: a
                // request landing during the walk advances the generation
                // again and is picked up by the next produced frame.
                self.focus_request_generation_seen = request_generation;
                self.apply_pending_focus_requests();
            } else {
                #[cfg(debug_assertions)]
                self.debug_assert_no_uncensused_focus_requests();
            }
        }

        if should_rebuild_tree || overlay_change.any() {
            metrics::metrics().inc_rebuild();
            // Recompose / overlay sync can set `needs_paint` without the
            // ancestor aggregate (rebuild-implied paint, fresh builds) —
            // the next paint-flag clear must be the full walk (audit I2).
            // Pure paint ticks skip both branches and stay
            // scoped-eligible.
            self.poison_scoped_paint_clear();
        }
        // Forget the owner records of everything unmounted since the last
        // drain (this rebuild's reconcile and overlay sync, and any event
        // dispatch before it). Draining here as well as in `layout()` keeps
        // the retirement log bounded by one rebuild's retirements even for a
        // host that rebuilds without laying out. Every record the owner holds
        // was written by an earlier layout pass (reconcile and mount write
        // none), so each forget drops a stale record, including that of an
        // id this rebuild retired and re-mounted; the re-mounted element's
        // fresh record is written by the next layout, after this drain.
        self.forget_retired_layout_nodes();
        // Outside a frame step no step takes what this rebuild deferred.
        self.rearm_deferred_outside_step();
        should_rebuild_tree || overlay_change.any()
    }

    /// Drain pending paint-only dirty ids and mark them on the existing
    /// element tree — no view-factory recompose, no reconcile, no layout.
    ///
    /// Called from [`Self::rebuild`] on frames whose only dirt is paint-only
    /// (render-only animations such as `PulseOpacity`, or observables tuned to
    /// [`DirtyKind::Paint`](crate::component::DirtyKind)). The subsequent
    /// `render_recorded` pass repaints exactly these elements from the
    /// retained primitive cache and clears the flags.
    ///
    /// Deliberately drains ONLY the paint set (not `drain_all`, audit
    /// B7): this branch runs after `evaluate_dirty_triggers` decided the
    /// frame has no rebuild work, so taking the rebuild set here would
    /// discard any rebuild mark that landed after that decision — it
    /// must survive for the next frame's evaluation. The single
    /// paint-lock take is the atomic acquisition appropriate to this
    /// branch; the rebuilding branch drains both sets atomically in the
    /// reconcile prologue instead.
    ///
    /// Returns whether any paint marks were applied — `rebuild()` uses
    /// this to classify the frame as a pure paint tick eligible to skip
    /// the declarative overlay sync (audit G8).
    pub(super) fn apply_paint_only_marks(&mut self) -> bool {
        self.dirty_registry
            .drain_paint_only_into(&mut self.paint_dirty_scratch);
        self.paint_dirty_scratch_peak
            .record(self.paint_dirty_scratch.len());
        if self.paint_dirty_scratch.is_empty() {
            return false;
        }
        self.reconciler.apply_paint_only(&self.paint_dirty_scratch);
        true
    }

    /// Resolve whether the next reconcile pass should run.
    ///
    /// Exact reactive or input work is represented by element ids in the
    /// dirty registry. The only root-wide path is the closed set of explicit
    /// environment-description causes retained by `ViewContainer`.
    pub(super) fn evaluate_dirty_triggers(&mut self) -> bool {
        let initial_mount = self.root_mount_pending;
        let has_dirty_elements = self.dirty_registry.has_rebuild_dirty();
        let has_full_tree_reason = self.full_tree_reconcile_reason.take().is_some();
        initial_mount || has_dirty_elements || has_full_tree_reason
    }

    /// Snapshot the environment and assemble the mount context for this
    /// frame's reconcile and overlay sync.
    fn reconcile_inputs(&self) -> ReconcileInputs {
        let animation_policy = self
            .environment
            .get::<AnimationPolicy>()
            .copied()
            .unwrap_or_default();
        ReconcileInputs {
            environment: Arc::clone(&self.environment),
            animation_transaction: Transaction::default().with_policy(animation_policy),
            mount_ctx: MountContext::with_runtime_context_and_services(
                self.runtime_context.clone(),
                self.services.clone(),
            )
            .with_dirty_registry(self.dirty_registry.clone())
            .with_overlay_providers(self.overlay_providers.clone()),
        }
    }

    /// Reconcile the retained root blueprint with the current environment and
    /// pending per-element animation transactions.
    pub(super) fn run_reconcile(
        &mut self,
        environment: &Environment,
        animation_transaction: Transaction,
        pending_transactions: FxHashMap<ElementId, Transaction>,
        mount_ctx: &mut MountContext,
    ) -> (bool, SmallVec<[ElementId; 2]>) {
        // A handle on the step's budget that borrows nothing of `self`.
        let work = self.work.clone();
        let mut build_ctx = BuildContext::with_state_support(
            environment,
            self.dirty_registry.clone(),
            self.state_storage.clone(),
            self.redraw_signal.clone(),
        );
        build_ctx.set_animation_time(self.animation_time);
        build_ctx.set_transaction(animation_transaction);
        build_ctx.set_pending_transactions(pending_transactions);
        build_ctx.set_services(self.services.clone());
        build_ctx.set_runtime_context(Some(self.runtime_context.clone()));
        build_ctx.set_work_budget(work.budget());

        // Overlays now live inside the unified reconciler tree (host →
        // layer → overlay subtrees) so the dirty walk reaches them
        // without needing a separate `ReactiveRoot` for the manager.
        let changed = self.reconciler.reconcile_with_reactive_roots(
            &self.root_blueprint,
            &mut build_ctx,
            mount_ctx,
            &mut [],
        );
        self.root_mount_pending = false;
        self.deferred_work.extend(build_ctx.take_deferred());
        let cancellations = build_ctx.take_pointer_session_cancellations();
        (changed, cancellations)
    }

    /// Sync declarative overlay state with the overlay requests just
    /// collected from the user view (`requests`, from
    /// `collect_declarative_overlay_requests`). Mirrors `run_reconcile`'s
    /// build-context construction but feeds the overlay-specific path.
    ///
    /// `gate_content_refresh` enables the provider-generation gate
    /// (audit C-019): on recompose / input frames an already-active
    /// overlay whose request carries an unchanged `content_generation`
    /// skips the content build + reconcile. The no-dirt catch-all sync
    /// passes `false` to keep the unconditional catch-all reconcile.
    pub(super) fn run_overlay_sync(
        &mut self,
        requests: Vec<OverlayRequest>,
        environment: &Environment,
        animation_transaction: Transaction,
        pending_transactions: FxHashMap<ElementId, Transaction>,
        mount_ctx: &mut MountContext,
        gate_content_refresh: bool,
    ) -> (crate::overlay::OverlayChange, SmallVec<[ElementId; 2]>) {
        // A handle on the step's budget that borrows nothing of `self`:
        // `sync_declarative_overlays` borrows all of it.
        let work = self.work.clone();
        let mut overlay_build_ctx = BuildContext::with_state_support(
            environment,
            self.dirty_registry.clone(),
            self.state_storage.clone(),
            self.redraw_signal.clone(),
        );
        overlay_build_ctx.set_animation_time(self.animation_time);
        overlay_build_ctx.set_transaction(animation_transaction);
        overlay_build_ctx.set_pending_transactions(pending_transactions);
        overlay_build_ctx.set_services(self.services.clone());
        overlay_build_ctx.set_runtime_context(Some(self.runtime_context.clone()));
        overlay_build_ctx.set_work_budget(work.budget());
        let change = self.sync_declarative_overlays(
            requests,
            &mut overlay_build_ctx,
            mount_ctx,
            gate_content_refresh,
        );
        self.deferred_work.extend(overlay_build_ctx.take_deferred());
        let cancellations = overlay_build_ctx.take_pointer_session_cancellations();
        (change, cancellations)
    }

    /// Apply post-rebuild bookkeeping: flag needs_layout, refresh
    /// caches when tree structure changed, or refresh cursor when
    /// neither the tree nor overlays changed but a cursor-policy
    /// reactive write may have landed.
    pub(super) fn finalize_rebuild(
        &mut self,
        tree_changed: bool,
        overlay_change: crate::overlay::OverlayChange,
        main_paths_already_refreshed: bool,
    ) {
        if tree_changed || overlay_change.positional {
            self.needs_layout = true;
        }
        if overlay_change.structural {
            // Structural overlay work has a precise retained owner. Refresh
            // routing and owner state, then dirty only the layer layout island;
            // independent main-tree topology still triggers the full fallback
            // through the reconciler structural version.
            self.prepare_overlay_structure_for_scoped_layout();
        }
        if overlay_change.positional {
            // The incremental pass reports `bounds_moved` only for main-tree
            // boundaries; an overlay repositioned by `layout_overlays` moves
            // bounds the accessibility tree carries, so flag it explicitly.
            // Structural changes do the same inside the scoped helper.
            self.a11y_dirty = true;
        }

        if tree_changed && !overlay_change.structural {
            // Refresh `id_to_path` eagerly so captured-id lookups resolve
            // against the just-rebuilt tree even before the next layout
            // pass runs. Without this, an event arriving between rebuild
            // and layout sees a stale or empty map → capture is silently
            // released mid-drag, drag handlers stop receiving events.
            // Cheap pre-order walk that only fills the id-path table.
            //
            // Run this BEFORE the hover reconciliation below so the
            // precise-invalidation lookups resolve against the just-rebuilt
            // tree.
            // Main-tree reconciliation already performed the census used to
            // detect lossy content-reported topology changes. Reuse that map.
            if !main_paths_already_refreshed {
                self.refresh_id_to_path();
            }
            self.release_capture_if_missing();
        }

        if tree_changed {
            // Hover / passive-hover are intentionally NOT reconciled here.
            //
            // Hover liveness across a tree change is decided by RE-HIT-TESTING
            // at the cursor — the topmost-hit invariant — which the post-layout
            // `refresh_hover_path_after_layout` /
            // `refresh_passive_hover_path_after_layout` do UNCONDITIONALLY
            // after `rebuild_spatial_index`. Reconciling hover here was the
            // scrub-button bug: re-resolving the cached id by mere SURVIVAL
            // (`path_for_id` still succeeds) kept a stale path "live" whenever
            // the hovered element was no longer the topmost hit — e.g. a
            // hit-testing leaf (a `Button`) churning its `ElementId` under a
            // surviving hit-testing ancestor (an always-hit-testing `DynView`
            // wrapper). A non-`None` cached path then SUPPRESSED the post-layout
            // re-hit-test (it early-returned), stranding hover on the ancestor:
            // the live leaf under a stationary pointer was never re-entered and
            // the OS cursor stuck at `Default`, re-applied every clock frame.
            //
            // The cached hover path may be momentarily stale between here and
            // the post-layout refresh, but nothing reads it in that window (the
            // cursor is resolved at the end of `layout()`, after the refresh),
            // and the refresh overwrites it from the freshly rebuilt spatial
            // index regardless of its prior value. `id_to_path` was still
            // refreshed above for capture/focus routing in the rebuild→layout
            // window.

            // Focus path stays nulled here: focus restoration runs strictly
            // after layout (see `Self::layout`); it depends on tree-walk order
            // that assumes the post-layout shape, and doing it eagerly here
            // would conflict with `try_restore_focus_after_removal`'s
            // sibling-search semantics.
            self.cached_focus_path = None;
            // Live pointer ownership is intentionally preserved: a
            // mid-transaction rebuild must not flip its target identity.
            // Moved owners retain identity and lazily refresh their cached
            // path; removed main-tree identities safe-miss on their next
            // dispatch. Overlay structure uses the scoped helper above, which
            // eagerly prunes ownership against the refreshed census.
        }

        if !(tree_changed || overlay_change.any()) {
            // Cursor policy can change without affecting layout or render.
            // Refresh it here so stationary pointers do not wait for the
            // next MouseMoved event.
            self.interaction_state.invalidate_cursor();
            self.refresh_cursor_for_current_position();
        }
    }
}
