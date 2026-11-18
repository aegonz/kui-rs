use std::sync::Arc;

use super::{
    AnyElement, BuildContext, DeclarativeOverlayState, ElementId, Environment, FocusDomain,
    FocusReason, FocusScopeBehavior, FocusedElement, HashSet, MountContext, OverlayFocusRestore,
    OverlayHostElement, OverlayKind, OverlayRequest, OverlayRequestKey, OverlayShowOptions, Rect,
    ViewContainer,
};
use crate::overlay::OverlayChange;

/// What one post-layout anchor refresh did.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct AnchorRefresh {
    /// An active overlay's kind or policies changed.
    pub(super) changed: bool,
    /// An anchor element sits inside overlay content (or could not be shown
    /// to sit in the user view), so its window rect depends on where the
    /// layer places that overlay.
    pub(super) anchor_in_overlay: bool,
}

/// The anchor element and local anchor rect of a request whose anchor the
/// post-layout refresh resolves from that element. `None` when the kind's
/// anchor is used as it is.
fn element_local_anchor(request: &OverlayRequest) -> Option<(ElementId, Rect)> {
    request.anchor_element.zip(request.kind.anchor())
}

/// Result of resolving one registered overlay provider through its
/// cached `id_to_path` entry (audit C-019).
enum ProviderPathOutcome {
    /// The path verified and the provider's requests were collected.
    Collected,
    /// A strict ancestor returned `allows_overlay_descendant_collection
    /// == false` — the whole-tree walk would not have reached this element
    /// directly (the ancestor collects its chosen subset itself, e.g.
    /// `ViewThatFits`' active branch), so skipping it IS walk parity,
    /// not an inconsistency.
    Suppressed,
    /// The path no longer describes this id (index drift or a dead
    /// element) — the pass must fall back to the full walk.
    Stale,
}

impl ViewContainer {
    /// Collect all declarative overlay requests (audit C-019).
    ///
    /// Fast path: resolve the live providers registered by the mount
    /// lifecycle through `id_to_path` — O(providers x depth) instead of
    /// the O(tree) fallback walk — sorted by tree path so requests keep
    /// the walk's pre-order emission (a path sorts before its
    /// extensions, so ancestors still collect before descendants; the
    /// overlay layer stacks entries in request order).
    ///
    /// Any inconsistency degrades soundly to the whole-tree fallback walk
    /// for this pass: an id missing from the index (a provider born
    /// since the last index refresh — reconcile-built this frame, or
    /// realized at layout time by a lazy container — or a dead one) or
    /// a stale path (sibling churn since the refresh, G2 discipline).
    /// The fallback then refreshes `id_to_path` and prunes registered
    /// ids the fresh index proves unreachable (`ElementId`s are never
    /// recycled, and the refresh walk covers every element reachable
    /// from the root — exactly the population the whole-tree walk could
    /// reach), restoring the fast path for the next pass.
    fn collect_overlay_requests(&mut self) -> Vec<OverlayRequest> {
        let mut visits = 0u64;
        let requests = self.collect_overlay_requests_impl(&mut visits);
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.overlay_collect_visits = self.overlay_collect_visits.saturating_add(visits);
        }
        requests
    }

    fn collect_overlay_requests_impl(&mut self, visits: &mut u64) -> Vec<OverlayRequest> {
        let mut ids = std::mem::take(&mut self.overlay_provider_scratch);
        self.overlay_providers.snapshot_into(&mut ids);
        if ids.is_empty() {
            // No live providers: nothing can request an overlay.
            // Registration happens at mount, which strictly precedes
            // any pass that could observe the provider's requests.
            self.overlay_provider_scratch = ids;
            return Vec::new();
        }

        // Resolve every registered id to its cached tree path. A single
        // miss sends the whole pass to the fallback — the missing
        // provider may hold a request the fast path cannot see. The
        // resolved list lives in a retained buffer, emptied before every
        // return, so a pass whose providers emit no request allocates
        // nothing.
        let mut resolved = std::mem::take(&mut self.overlay_provider_paths);
        resolved.reserve(ids.len());
        let mut consistent = true;
        for &id in &ids {
            if let Some(path) = self.id_to_path.get(&id) {
                resolved.push((Arc::clone(path), id));
            } else {
                consistent = false;
                break;
            }
        }

        if consistent {
            // Lexicographic child-index order == the whole-tree walk's
            // pre-order DFS emission order.
            resolved.sort_unstable_by(|a, b| a.0.cmp(&b.0));
            let mut requests = Vec::new();
            if let Some(root) = self.reconciler.root() {
                for (path, id) in &resolved {
                    match Self::collect_from_provider_at_path(
                        root,
                        path,
                        *id,
                        &mut requests,
                        visits,
                    ) {
                        ProviderPathOutcome::Collected | ProviderPathOutcome::Suppressed => {}
                        ProviderPathOutcome::Stale => {
                            consistent = false;
                            break;
                        }
                    }
                }
            }
            if consistent {
                resolved.clear();
                self.overlay_provider_paths = resolved;
                self.overlay_provider_scratch = ids;
                return requests;
            }
        }
        resolved.clear();
        self.overlay_provider_paths = resolved;

        // The whole-tree fallback preserves exact behavior on
        // inconsistency frames (provider birth/death, sibling churn).
        let mut requests = Vec::new();
        if let Some(root) = self.reconciler.root() {
            Self::collect_overlay_requests_recursive(root, &mut requests, visits);
        }
        // Restore the fast path: rebuild the id-path index against the
        // current tree, then drop registered ids it cannot resolve —
        // provably unreachable from the root, which is walk parity
        // (retained exit-transition subtrees are unreachable too, and
        // never reattach; scene switches rebuild + remount, which
        // re-registers).
        self.refresh_id_to_path();
        let id_to_path = &self.id_to_path;
        self.overlay_providers
            .retain_live(|id| id_to_path.contains_key(&id));
        self.overlay_provider_scratch = ids;
        requests
    }

    /// Resolve one registered provider by walking `path` down from
    /// `root`, honoring the walk's descent-suppression contract at
    /// every strict ancestor and verifying the leaf's identity (G2
    /// discipline — paths are positional caches). Tallies
    /// `path.len() + 1` visited nodes into `visits`, mirroring
    /// `DirtyPathMarkReport::nodes_visited`.
    fn collect_from_provider_at_path(
        root: &dyn AnyElement,
        path: &[usize],
        id: ElementId,
        requests: &mut Vec<OverlayRequest>,
        visits: &mut u64,
    ) -> ProviderPathOutcome {
        let mut current = root;
        for &index in path {
            *visits += 1;
            if !current.allows_overlay_descendant_collection() {
                return ProviderPathOutcome::Suppressed;
            }
            let Some(child) = current.children().get(index) else {
                return ProviderPathOutcome::Stale;
            };
            current = child.as_ref();
        }
        *visits += 1;
        if current.element_id() != id {
            return ProviderPathOutcome::Stale;
        }
        current.collect_overlay_requests(requests);
        ProviderPathOutcome::Collected
    }

    /// Recursively collect overlay requests from this element and
    /// descendants — the O(tree) pass kept as the fallback for
    /// inconsistency frames (audit C-019).
    fn collect_overlay_requests_recursive(
        element: &dyn AnyElement,
        requests: &mut Vec<OverlayRequest>,
        visits: &mut u64,
    ) {
        *visits += 1;
        element.collect_overlay_requests(requests);
        if !element.allows_overlay_descendant_collection() {
            return;
        }
        for child in element.children() {
            Self::collect_overlay_requests_recursive(child.as_ref(), requests, visits);
        }
    }

    /// Return inactive declarative keys ordered by the matching live layer
    /// entries from topmost to bottommost. Missing layer entries sort last and
    /// are still returned for defensive bookkeeping cleanup.
    fn stale_overlay_keys_topmost_first(
        &self,
        active_keys: &HashSet<OverlayRequestKey>,
    ) -> Vec<OverlayRequestKey> {
        let mut stale_keys: Vec<_> = self
            .declarative_overlays
            .keys()
            .copied()
            .filter(|key| !active_keys.contains(key))
            .collect();
        if stale_keys.is_empty() {
            return stale_keys;
        }
        let Some(layer) = Self::overlay_layer_static(&self.reconciler) else {
            return stale_keys;
        };
        stale_keys.sort_by_key(|key| {
            std::cmp::Reverse(self.declarative_overlays.get(key).and_then(|state| {
                layer
                    .entries()
                    .iter()
                    .position(|entry| entry.id == state.overlay_id)
            }))
        });
        stale_keys
    }

    /// Drain bookkeeping for mappings whose layer entries disappeared outside
    /// semantic dismissal. This recovery path intentionally does not synthesize
    /// `on_dismiss`.
    fn cleanup_missing_declarative_overlays(&mut self) {
        let missing_keys: Vec<_> =
            Self::overlay_layer_static(&self.reconciler).map_or_else(Vec::new, |layer| {
                self.declarative_overlays
                    .iter()
                    .filter_map(|(key, state)| {
                        layer.get(state.overlay_id).is_none().then_some(*key)
                    })
                    .collect()
            });
        for key in missing_keys {
            if let Some(state) = self.declarative_overlays.remove(&key) {
                self.restore_focus_for_overlay(state.overlay_id);
            }
        }
    }

    /// First half of the declarative overlay sync: collect the current
    /// overlay requests and drop the bookkeeping of overlays whose layer
    /// entries disappeared. It needs no build or mount context, so
    /// `rebuild()` runs it first and builds those contexts for
    /// [`Self::sync_declarative_overlays`] only when a request or a live
    /// declarative overlay leaves something to reconcile.
    pub(super) fn collect_declarative_overlay_requests(&mut self) -> Vec<OverlayRequest> {
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.overlay_collect_walks += 1;
        }
        let requests = self.collect_overlay_requests();

        self.cleanup_missing_declarative_overlays();
        requests
    }

    /// Synchronize declarative overlay requests, as collected by
    /// [`Self::collect_declarative_overlay_requests`], with the runtime
    /// overlay layer.
    ///
    /// Returns the merged [`OverlayChange`] across every add / remove /
    /// update this sync performed (audit C-019): shows and dismissals
    /// are structural; per-overlay updates report their own axes.
    ///
    /// With `gate_content_refresh` set (recompose / input frames), an
    /// already-active overlay whose request carries an unchanged
    /// provider `content_generation` takes the presentation-only update
    /// path — see [`Self::run_overlay_sync`] for the frame-class split.
    pub(super) fn sync_declarative_overlays(
        &mut self,
        requests: Vec<OverlayRequest>,
        build_ctx: &mut BuildContext,
        mount_ctx: &mut MountContext,
        gate_content_refresh: bool,
    ) -> OverlayChange {
        let mut active_keys = HashSet::with_capacity(requests.len());
        let mut changed = OverlayChange::NONE;

        for mut request in requests {
            active_keys.insert(request.key);
            let local_anchor = element_local_anchor(&request);
            let mut options = OverlayShowOptions::new(request.barrier, request.focus_scope)
                .with_dismiss_on_outside_press(request.dismiss_on_outside_press)
                .with_dismiss_on_escape(request.dismiss_on_escape);
            if let Some(focused) = request.focus_region_of {
                options = options.with_focus_region_of(focused);
            }

            let isolation_transition = self.classify_isolation_transition(&request);
            let current_focus_owner = (isolation_transition.is_some()
                || !self.declarative_overlays.contains_key(&request.key))
            .then(|| self.focused_overlay_owner())
            .flatten();

            let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) else {
                continue;
            };
            if let Some(state) = self.declarative_overlays.get_mut(&request.key)
                && let Some((previous_focus_scope, entry_anchor)) = layer
                    .get(state.overlay_id)
                    .map(|entry| (entry.focus_scope, entry.kind.anchor()))
            {
                // The request carries its anchor element's local rect, while
                // the entry holds the window rect the post-layout refresh
                // resolved from the local rect it last saw. While the request
                // names that same element with that same local rect, give it
                // the entry's anchor, so the layer compares window with
                // window and an unchanged anchor reports no change.
                //
                // A provider records a new local rect only while it is laid
                // out, and the refresh rounds in `layout()` resolve it in that
                // same pass: after the main tree for an anchor in the user
                // view, after the overlay placement for one in overlay
                // content. So the sync normally sees a rect the refresh has
                // already resolved, and this equality is the fallback for one
                // it has not, such as when the refresh rounds stop at their
                // cap: that request is applied as it is, the layer reports a
                // positional change, and the refresh after the next layout
                // pass resolves the new rect.
                if local_anchor.is_some()
                    && local_anchor == state.local_anchor
                    && let Some(resolved) = entry_anchor
                    && let Some(anchor) = request.kind.anchor_mut()
                {
                    *anchor = resolved;
                }
                state.local_anchor = local_anchor;
                let overlay_id = state.overlay_id;
                if gate_content_refresh && state.content_generation == request.content_generation {
                    // The provider has not rebuilt since the last full
                    // sync, so the request's content props are unchanged
                    // by construction (audit C-019; closure drift inside
                    // `build_view` is the same accepted deferral as the
                    // pure-paint sync skip, audit G8). Only kind /
                    // dismiss policies may have moved — a follow-cursor
                    // tooltip's `Placement::Point` — so skip the content
                    // build + force-marked reconcile entirely and keep
                    // the overlay subtree's dirty-skip and paint caches
                    // live.
                    changed |= layer.update_overlay_presentation(
                        state.overlay_id,
                        request.kind,
                        mount_ctx,
                        options,
                    );
                } else {
                    // The content reconcile marks the whole overlay subtree
                    // dirty (rebuild implies paint) with no ancestor paint
                    // aggregate, and may still report no change, so the next
                    // paint-flag clear must be the full walk (audit I2).
                    self.scoped_paint_clear_ok = false;
                    let view = request.build_view();
                    changed |= layer.update_overlay(
                        state.overlay_id,
                        request.kind,
                        view.as_ref(),
                        build_ctx,
                        mount_ctx,
                        options,
                    );
                    state.content_generation = request.content_generation;
                }
                state.on_dismiss = request.on_dismiss;
                state.on_pop_attempt = request.on_pop_attempt;
                match (previous_focus_scope, request.focus_scope) {
                    (FocusScopeBehavior::Inherit, FocusScopeBehavior::Isolated) => {
                        let (is_topmost, refresh_opener) =
                            isolation_transition.unwrap_or((false, false));
                        self.focus_manager.isolate_overlay(
                            overlay_id,
                            refresh_opener,
                            current_focus_owner,
                        );
                        if is_topmost {
                            self.auto_focus_overlay_content(overlay_id);
                        }
                    }
                    (FocusScopeBehavior::Isolated, FocusScopeBehavior::Inherit) => {
                        self.focus_manager.discard_for_overlay(overlay_id);
                    }
                    _ => {}
                }
                continue;
            }

            let view = request.build_view();
            let owns_focus_scope = request.focus_scope == FocusScopeBehavior::Isolated;
            let overlay_id =
                layer.show_with_options(request.kind, view.as_ref(), build_ctx, mount_ctx, options);
            self.declarative_overlays.insert(
                request.key,
                DeclarativeOverlayState {
                    overlay_id,
                    content_generation: request.content_generation,
                    local_anchor,
                    on_dismiss: request.on_dismiss,
                    on_pop_attempt: request.on_pop_attempt,
                },
            );
            // Every mounted route contributes an ordered focus frame. Inherited
            // routes are non-restoring guards: focus stays where it is, but a
            // lower route cannot restore behind their live focused content.
            // Isolated routes additionally restore their opener on pop.
            self.focus_manager
                .register_overlay(overlay_id, owns_focus_scope, current_focus_owner);
            if owns_focus_scope {
                // Auto-focus the first focusable element inside the newly
                // shown isolated route. Runs after registration so the saved
                // opener reflects pre-route focus, not the route's own field.
                self.auto_focus_overlay_content(overlay_id);
            }
            changed |= OverlayChange::STRUCTURAL;
        }

        // Remove overlays that are no longer requested.
        // Declarative routes form a stack, but the bookkeeping map has no
        // ordering guarantee. Unwind live stale entries from the layer's
        // topmost z position downward so nested focus scopes restore in LIFO
        // order. `FocusManager` independently repairs middle removals, keeping
        // non-stack mutation paths sound as well.
        for key in self.stale_overlay_keys_topmost_first(&active_keys) {
            if let Some(state) = self.declarative_overlays.remove(&key) {
                // Restore before dismissal so focus-lost/gained handlers observe
                // the caller's focused world while the overlay subtree is still
                // mounted, matching explicit dismiss-request handling below.
                self.restore_focus_for_overlay(state.overlay_id);
                if let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler)
                    && layer.dismiss_with_transaction(
                        state.overlay_id,
                        build_ctx.transaction(),
                        &build_ctx.lifecycle_context(),
                    )
                {
                    changed |= OverlayChange::STRUCTURAL;
                }
                if let Some(on_dismiss) = state.on_dismiss {
                    on_dismiss();
                }
            }
        }

        changed
    }

    /// Refresh anchored declarative overlay geometry after the main tree has
    /// laid out the current frame.
    ///
    /// Declarative popup/tooltip requests are first synchronized during
    /// rebuild, before anchor elements know their current bounds. This pass
    /// updates only already-active anchored overlays with fresh anchor rects;
    /// it deliberately does not create, dismiss, or revive overlays, and it
    /// ignores modal requests so exit transitions are not reset mid-flight.
    pub(super) fn refresh_declarative_anchor_overlays(
        &mut self,
        environment: &Environment,
    ) -> AnchorRefresh {
        #[cfg(any(test, feature = "test-introspection"))]
        {
            self.overlay_collect_walks += 1;
        }
        // A handle on the step's budget that borrows nothing of `self`: the
        // loop below borrows all of it.
        let work = self.work.clone();
        let mut build_ctx = BuildContext::with_state_support(
            environment,
            self.dirty_registry.clone(),
            self.state_storage.clone(),
            self.redraw_signal.clone(),
        );
        build_ctx.set_animation_time(self.animation_time);
        build_ctx.set_services(self.services.clone());
        build_ctx.set_runtime_context(Some(self.runtime_context.clone()));
        build_ctx.set_work_budget(work.budget());
        let mut mount_ctx = MountContext::with_runtime_context_and_services(
            self.runtime_context.clone(),
            self.services.clone(),
        )
        .with_dirty_registry(self.dirty_registry.clone())
        .with_overlay_providers(self.overlay_providers.clone());
        let requests = self.collect_overlay_requests();
        let mut refresh = AnchorRefresh::default();

        for mut request in requests {
            if !matches!(
                request.kind,
                OverlayKind::Popup { .. } | OverlayKind::Tooltip { .. }
            ) {
                continue;
            }
            let local_anchor = element_local_anchor(&request);
            // Resolve the absolute anchor. Anchored providers (popup,
            // tooltip) captured only a LOCAL anchor rect at single-pass
            // `layout` time — every such overlay would otherwise anchor at
            // (0,0). This pass runs after the main tree layout, so the
            // element's absolute window bounds are now available; rewrite
            // the kind's anchor origin to them, keeping the locally-
            // measured size. Requests with no `anchor_element` (e.g. a
            // context menu opened at a pointer Point) keep their kind's
            // anchor verbatim.
            if let Some(anchor_id) = request.anchor_element
                && let Some(abs) = self.element_bounds_current_geometry(anchor_id)
                && let Some(anchor) = request.kind.anchor_mut()
            {
                *anchor = Rect::new(abs.origin, anchor.size);
            }
            let Some(state) = self.declarative_overlays.get_mut(&request.key) else {
                continue;
            };
            let overlay_id = state.overlay_id;
            let generation_synced = state.content_generation == request.content_generation;
            let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) else {
                continue;
            };
            if layer.get(overlay_id).is_some_and(|entry| entry.exiting) {
                continue;
            }
            if layer.get(overlay_id).is_none() {
                continue;
            }
            // An anchor element outside the user view is inside overlay
            // content: its window rect depends on where the layer places
            // that overlay, and the layer places overlays after this pass.
            // Only a request this pass applies counts, so a skipped one arms
            // no extra round in `layout()`.
            refresh.anchor_in_overlay |= request.anchor_element.is_some_and(|anchor_id| {
                self.id_to_path
                    .get(&anchor_id)
                    .is_none_or(|path| path.first() != Some(&OverlayHostElement::USER_VIEW))
            });
            let mut options = OverlayShowOptions::new(request.barrier, request.focus_scope)
                .with_dismiss_on_outside_press(request.dismiss_on_outside_press)
                .with_dismiss_on_escape(request.dismiss_on_escape);
            if let Some(focused) = request.focus_region_of {
                options = options.with_focus_region_of(focused);
            }
            if generation_synced {
                // Same provider-generation gate as
                // `sync_declarative_overlays` (audit C-019). The rebuild
                // pass already synced this generation's content (any
                // provider rebuild runs the declarative sync before
                // layout), so this post-layout pass only rewrites the
                // kind's anchor origin — no second content build +
                // force-marked reconcile per frame.
                refresh.changed |= layer
                    .update_overlay_presentation(overlay_id, request.kind, &mut mount_ctx, options)
                    .any();
            } else {
                // See `sync_declarative_overlays`: the content reconcile can
                // leave paint flags no aggregate covers (audit I2).
                self.scoped_paint_clear_ok = false;
                let view = request.build_view();
                refresh.changed |= layer
                    .update_overlay(
                        overlay_id,
                        request.kind,
                        view.as_ref(),
                        &mut build_ctx,
                        &mut mount_ctx,
                        options,
                    )
                    .any();
                state.content_generation = request.content_generation;
            }
            // The entry's anchor is now resolved from this local rect; the
            // next sync compares the request with it (see
            // `sync_declarative_overlays`).
            state.local_anchor = local_anchor;
        }

        self.deferred_work.extend(build_ctx.take_deferred());
        refresh
    }

    /// Whether bounds that moved without a layout pass may carry the anchor
    /// element of a shown anchored overlay, whose window rect only the
    /// post-layout refresh resolves. `moved_root` is the root of the rigid
    /// translation the event outcome attributed, if any; only an anchor at or
    /// under it moved. An unattributed move, or a root or anchor whose cached
    /// index path the live tree does not confirm, may carry any anchor.
    ///
    /// Costs one hash lookup and one walk down the tree's depth for the root
    /// and for each anchored overlay, with no allocation.
    pub(super) fn moved_bounds_may_carry_an_overlay_anchor(
        &self,
        moved_root: Option<ElementId>,
    ) -> bool {
        let mut anchors = self
            .declarative_overlays
            .values()
            .filter_map(|state| state.local_anchor.map(|(anchor, _)| anchor))
            .peekable();
        if anchors.peek().is_none() {
            return false;
        }
        let Some(root_path) = moved_root.and_then(|root| self.live_index_path(root)) else {
            return true;
        };
        anchors.any(|anchor| {
            self.live_index_path(anchor)
                .is_none_or(|path| path.starts_with(root_path))
        })
    }

    /// The cached index path of `id`, when the live tree still holds `id` at
    /// that path.
    fn live_index_path(&self, id: ElementId) -> Option<&[usize]> {
        self.id_to_path
            .get(&id)
            .map(AsRef::as_ref)
            .filter(|path| self.element_id_at_index_path(path) == Some(id))
    }

    /// Dismiss overlays that requested dismiss (e.g. backdrop click) and run callbacks.
    pub(super) fn process_overlay_dismiss_requests(&mut self) -> bool {
        let dismiss_batches = match Self::overlay_layer_mut_static(&mut self.reconciler) {
            Some(layer) => layer.take_dismiss_batches(),
            None => return false,
        };
        if dismiss_batches.is_empty() {
            return false;
        }

        let mut changed = false;
        for dismiss_ids in dismiss_batches {
            for overlay_id in dismiss_ids {
                // Resolve the route's declarative state (callbacks). Keep
                // the entry around through the veto check — only remove it
                // once we commit to dismissing.
                let request_key = self
                    .declarative_overlays
                    .iter()
                    .find_map(|(key, state)| (state.overlay_id == overlay_id).then_some(*key));

                // Consult the route's on_pop_attempt callback before
                // dismissing. A veto leaves the overlay mounted; we leave
                // the declarative state intact so subsequent dismiss
                // attempts re-consult the callback.
                let pop_attempt = request_key
                    .and_then(|key| self.declarative_overlays.get(&key))
                    .and_then(|state| state.on_pop_attempt.clone());
                if let Some(callback) = pop_attempt {
                    let decision = callback();
                    if !decision.is_allowed() {
                        // The remaining ids are ancestors/lower routes from the
                        // same causal light-dismiss chain. Keep them mounted so a
                        // vetoed child is never orphaned by the initiating press.
                        break;
                    }
                }

                // Allowed (or no callback): remove the declarative entry
                // and proceed with dismissal. This mutates overlay
                // bookkeeping OUTSIDE the rebuild flow, so the next
                // `rebuild()` must run the declarative sync even if the
                // frame has no recompose work (audit G8) — e.g. to re-show
                // an overlay whose request is still active after a backdrop
                // dismissal with no state-flipping callback. The dismissal
                // also dispatches into elements (focus restoration, exit
                // transitions), so the next paint-flag clear must be the
                // full walk (audit I2).
                self.overlay_sync_pending = true;
                self.poison_scoped_paint_clear();
                let callback = request_key
                    .and_then(|key| self.declarative_overlays.remove(&key))
                    .and_then(|state| state.on_dismiss);

                // Restore focus BEFORE dismiss + callback so the user's
                // callback observes the pre-modal focused world. Re-resolve
                // the saved target by id; the saved path can be stale if
                // the user view rebuilt while the modal was open.
                self.restore_focus_for_overlay(overlay_id);

                if let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) {
                    let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
                        self.animation_time,
                        self.runtime_context.clone(),
                    )
                    .with_state_storage(Some(self.state_storage.clone()));
                    changed |= layer.dismiss_with_transaction(
                        overlay_id,
                        crate::animation::Transaction::default(),
                        &lifecycle_ctx,
                    );
                }
                if let Some(on_dismiss) = callback {
                    on_dismiss();
                }
            }
        }

        if changed {
            self.prepare_overlay_structure_for_scoped_layout();
            self.request_redraw();
        }

        changed
    }

    /// Classify an existing Inherit -> Isolated transition before the mutable
    /// layer borrow. Only the topmost active route may move focus. Its opener
    /// may refresh only from a live target outside its own content; lower
    /// routes must not snapshot upper content that disappears earlier.
    fn classify_isolation_transition(&self, request: &OverlayRequest) -> Option<(bool, bool)> {
        let state = self.declarative_overlays.get(&request.key)?;
        let layer = Self::overlay_layer_static(&self.reconciler)?;
        let entry = layer.get(state.overlay_id)?;
        if entry.focus_scope != FocusScopeBehavior::Inherit
            || request.focus_scope != FocusScopeBehavior::Isolated
        {
            return None;
        }
        let is_topmost = layer
            .entries()
            .iter()
            .rev()
            .find(|entry| !entry.exiting)
            .is_some_and(|entry| entry.id == state.overlay_id);
        let refresh_opener =
            is_topmost && self.current_focus_is_live_outside_overlay(state.overlay_id);
        Some((is_topmost, refresh_opener))
    }

    /// Whether the current focus is safe to use as a newly isolated route's
    /// opener. A focused target must still be live and must sit outside the
    /// route's content subtree. `None` is also safe: it records that no target
    /// should be restored when the route disappears.
    fn current_focus_is_live_outside_overlay(&self, overlay_id: crate::overlay::OverlayId) -> bool {
        let Some(focused_id) = self.focus_manager.focused_element_id() else {
            return true;
        };
        let Some(root) = self.reconciler.root() else {
            return false;
        };
        if Self::find_element(root, focused_id).is_none() {
            return false;
        }
        let Some(content) = Self::overlay_layer_static(&self.reconciler)
            .and_then(|layer| layer.element_for(overlay_id))
        else {
            return false;
        };
        Self::find_element(content, focused_id).is_none()
    }

    /// Return the topmost active overlay route whose content subtree owns the
    /// current focused element. Pointer barriers and exiting routes do not own
    /// focus-frame shielding authority.
    fn focused_overlay_owner(&self) -> Option<crate::overlay::OverlayId> {
        let focused_id = self.focus_manager.focused_element_id()?;
        let layer = Self::overlay_layer_static(&self.reconciler)?;
        layer
            .entries()
            .iter()
            .rev()
            .filter(|entry| !entry.exiting)
            .find_map(|entry| {
                layer
                    .element_for(entry.id)
                    .is_some_and(|content| Self::find_element(content, focused_id).is_some())
                    .then_some(entry.id)
            })
    }

    /// Walk the just-shown overlay's content subtree and focus the
    /// first focusable element. Path layout: child[0] of the host is
    /// the user view, child[1] is the layer; inside the layer, the
    /// content child sits at the entry's `content_idx`. The walk uses
    /// `collect_focus_targets`, which already honors `ScopeRoot`, so
    /// it naturally stops at the barrier when run from within the
    /// content subtree. Routes with no focusable content leave focus unchanged.
    fn auto_focus_overlay_content(&mut self, overlay_id: crate::overlay::OverlayId) {
        let Some(layer) = Self::overlay_layer_static(&self.reconciler) else {
            return;
        };
        let Some(content_idx) = layer.content_idx_for(overlay_id) else {
            return;
        };
        let Some(content_element) = layer.element_for(overlay_id) else {
            return;
        };

        let mut path = vec![1usize, content_idx];
        let mut targets: Vec<FocusedElement> = Vec::new();
        ViewContainer::collect_focus_targets(content_element, &mut path, &mut targets);

        let Some(first) = targets.into_iter().next() else {
            return;
        };
        debug_assert_eq!(first.domain, FocusDomain::Main);
        self.focus_main_target(first.element_id, first.path, FocusReason::Programmatic);
    }

    /// Apply the restore action produced when an ordered overlay frame leaves.
    /// Re-resolves the target's element id through the unified id-to-
    /// path map (`path_for_id`) so a rebuild that moved the target
    /// inside the user view doesn't break the restore. Falls back to
    /// `clear_main_focus` if the saved element has been removed.
    pub(super) fn restore_focus_for_overlay(&mut self, overlay_id: crate::overlay::OverlayId) {
        let focused_owner = self.focused_overlay_owner();
        let restore = self
            .focus_manager
            .restore_for_overlay_with_focus_owner(overlay_id, focused_owner);
        let saved_target = match restore {
            OverlayFocusRestore::Unchanged => return,
            OverlayFocusRestore::Clear => {
                // Clear immediately when there is no safe target to restore
                // now, so focus cannot dangle inside disappearing content.
                self.clear_main_focus(FocusReason::Removed);
                return;
            }
            OverlayFocusRestore::Restore(target) => target,
        };
        if let Some(path) = self
            .path_for_id(saved_target.element_id)
            .map(ToOwned::to_owned)
        {
            self.focus_main_target(saved_target.element_id, path, FocusReason::Programmatic);
        } else {
            self.clear_main_focus(FocusReason::Removed);
        }
    }
}
