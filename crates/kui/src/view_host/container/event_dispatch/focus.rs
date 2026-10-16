//! Focus management: refresh, restore, visibility, notification,
//! target collection, and pending auto-focus / focus-request flushing.

use super::super::{
    AnyElement, ElementId, EventTimestamp, FocusBehavior, FocusDomain, FocusIndicatorPolicy,
    FocusReason, FocusedElement, InputEvent, PendingFocusRestore, ViewContainer,
};
use super::synthetic_target_ctx;

impl ViewContainer {
    /// Refresh focused path after layout and clear focus only if the target
    /// vanished or no longer accepts focus.
    pub(in crate::view_host::container) fn refresh_focus_path_after_layout(&mut self) {
        if let Some(focused_id) = self.interaction_state.focused() {
            // Layout-time virtualization can move or recycle children without
            // a reconciler structural-version change. `refresh_id_to_path`
            // has already performed the authoritative live-tree census for
            // this layout pass, so always validate the cached `(id, path)`
            // pair against that fresh identity map. Keep the equal live pair
            // allocation-free: keyboard routing also calls this guard between
            // layout passes, while re-resolution owns a new path only when the
            // pair actually drifted or disappeared.
            let cached_pair_is_live = self.cached_focus_path.as_deref().is_some_and(|cached| {
                self.path_for_id(focused_id) == Some(cached)
                    && self.element_id_at_index_path(cached) == Some(focused_id)
            });
            if !cached_pair_is_live {
                self.refresh_current_focus_path_after_layout(focused_id);
            }
        }

        self.restore_pending_focus_after_layout();
    }

    pub(in crate::view_host::container) fn refresh_active_scene_after_layout(&mut self) {
        if let Some(path) = self.cached_focus_path.clone() {
            self.active_scene_id = self.scene_id_for_path(&path);
            self.scene_context_initialized = true;
            return;
        }

        if let Some(scene_id) = self.active_scene_id.clone() {
            if self.scene_scope_exists(&scene_id) {
                return;
            }
            self.active_scene_id = self.unique_scene_activation_id();
            self.scene_context_initialized = true;
            return;
        }

        if !self.scene_context_initialized
            && let Some(scene_id) = self
                .unique_scene_activation_id()
                .or_else(|| self.unique_scene_scope_id())
        {
            self.active_scene_id = Some(scene_id);
            self.scene_context_initialized = true;
        }
    }

    pub(super) fn refresh_current_focus_path_after_layout(&mut self, focused_id: ElementId) {
        // Try the spatial index first (fast path), fall back to a tree walk
        // if the index is stale. Focus must survive any in-place reconcile
        // where the focused element is still in the tree, even if the
        // spatial index hasn't been refreshed in lock-step. This matches
        // the SwiftUI/React invariant that focused elements are not silently
        // unfocused by a parent rebuild.
        let path = self
            .path_for_id(focused_id)
            .map(ToOwned::to_owned)
            .filter(|path| self.element_id_at_index_path(path) == Some(focused_id))
            .or_else(|| self.walk_tree_for_element_id(focused_id));

        let Some(path) = path else {
            // Focused element was removed. Apply the restoration policy
            // (nearest surviving sibling in tab order → first focusable →
            // clear focus) before giving up.
            if !self.try_restore_focus_after_removal() {
                self.clear_main_focus(FocusReason::Removed);
            }
            return;
        };

        let Some((element, _)) = self.element_at_path_mut(&path) else {
            self.clear_main_focus(FocusReason::Removed);
            return;
        };
        let focus_behavior = element.focus_behavior();
        let restore_when_focusable = element.focus_restore_policy().restores_when_focusable();

        if focus_behavior.can_focus() {
            self.cached_focus_path = Some(path.clone());
            let visible = self.focus_manager.focus_visible();
            self.focus_manager.set_focus(
                FocusedElement::new(FocusDomain::Main, focused_id, path),
                visible,
            );
        } else {
            self.pending_focus_restore =
                restore_when_focusable.then(|| PendingFocusRestore {
                    target: self.focus_manager.focused().cloned().unwrap_or_else(|| {
                        FocusedElement::new(FocusDomain::Main, focused_id, path)
                    }),
                    visible: self.focus_manager.focus_visible(),
                });
            self.clear_main_focus_preserving_restore(FocusReason::Removed);
        }
    }

    /// Apply the focus-restoration policy after the focused element has
    /// been unmounted. Returns `true` if a replacement target was selected.
    ///
    /// Order of preference (per the Phase 4 plan):
    /// 1. Nearest surviving sibling in tab order — defined as the first
    ///    surviving entry whose path shares the same parent prefix as the
    ///    removed element's path, walking forward, then backward.
    /// 2. First focusable in the same focus domain — falls back to the
    ///    document root for any focusable element.
    /// 3. Clear focus.
    pub(super) fn try_restore_focus_after_removal(&mut self) -> bool {
        use crate::interaction::FocusDomain;
        let Some(removed) = self.focus_manager.focused().cloned() else {
            return false;
        };

        // Collect the focus chain at use time (audit G8): the per-layout
        // eager collection is gone, and restoration runs precisely when
        // the tree just changed (the focused element was removed), so the
        // stored order would be stale. One O(tree) walk per removal
        // event.
        self.refresh_focus_chain_cache();
        let order = self.focus_manager.tab_order(FocusDomain::Main).to_vec();
        if order.is_empty() {
            return false;
        }

        let parent_prefix: &[usize] = removed
            .path
            .split_last()
            .map(|(_, prefix)| prefix)
            .unwrap_or(&[]);

        let same_parent = |target: &crate::interaction::FocusedElement| -> bool {
            target.path.len() == removed.path.len() && target.path.starts_with(parent_prefix)
        };

        let visible = self.focus_manager.focus_visible();

        if let Some(sibling) = order
            .iter()
            .find(|target| target.element_id != removed.element_id && same_parent(target))
            .cloned()
        {
            self.focus_main_target_with_visibility(
                sibling.element_id,
                sibling.path,
                visible,
                FocusReason::Removed,
            );
            return true;
        }

        // No surviving sibling. Walk the removed element's ancestor chain
        // outward, nearest first, and take the closest surviving focusable.
        //
        // This replaces an unconditional "first focusable in whole-tree
        // document order", which teleported focus across the document on tree
        // churn — in a real app, to whatever happens to be top-left. The walk
        // still reaches the root as a last resort, so nothing that previously
        // restored now clears; it just stops preferring a stranger over a
        // neighbour. (Stage 3 replaces the root step with the enclosing
        // focus layer's default target.)
        let mut prefix: &[usize] = parent_prefix;
        loop {
            if let Some(near) = order
                .iter()
                .find(|target| {
                    target.element_id != removed.element_id && target.path.starts_with(prefix)
                })
                .cloned()
            {
                self.focus_main_target_with_visibility(
                    near.element_id,
                    near.path,
                    visible,
                    FocusReason::Removed,
                );
                return true;
            }
            let Some((_, shorter)) = prefix.split_last() else {
                break;
            };
            prefix = shorter;
        }

        false
    }

    /// Defensive fallback: walk the unified element tree depth-first and
    /// return the path to the element with `target_id`, if any. Used by
    /// the post-layout focus refresh when the spatial index lookup misses
    /// — e.g., when the index hasn't been refreshed in lock-step with the
    /// reconciler. O(N) in tree size; runs at most once per focus refresh.
    pub(in crate::view_host::container) fn walk_tree_for_element_id(
        &self,
        target_id: ElementId,
    ) -> Option<Vec<usize>> {
        let root = self.reconciler.root()?;
        let mut path = Vec::new();
        if Self::walk_for_id_recursive(root, target_id, &mut path) {
            Some(path)
        } else {
            None
        }
    }

    pub(super) fn walk_for_id_recursive(
        element: &dyn AnyElement,
        target: ElementId,
        path: &mut Vec<usize>,
    ) -> bool {
        if element.element_id() == target {
            return true;
        }
        for (index, child) in element.children().iter().enumerate() {
            path.push(index);
            if Self::walk_for_id_recursive(child.as_ref(), target, path) {
                return true;
            }
            path.pop();
        }
        false
    }

    pub(super) fn restore_pending_focus_after_layout(&mut self) {
        if self.focus_manager.focused().is_some() || self.interaction_state.focused().is_some() {
            self.pending_focus_restore = None;
            return;
        }

        let Some(pending) = self.pending_focus_restore.clone() else {
            return;
        };

        if pending.target.domain != FocusDomain::Main {
            self.pending_focus_restore = None;
            return;
        }

        let Some(path) = self
            .path_for_id(pending.target.element_id)
            .map(ToOwned::to_owned)
        else {
            self.pending_focus_restore = None;
            return;
        };

        let Some((element, _)) = self.element_at_path_mut(&path) else {
            self.pending_focus_restore = None;
            return;
        };
        let focus_behavior = element.focus_behavior();
        let restore_when_focusable = element.focus_restore_policy().restores_when_focusable();

        if !restore_when_focusable {
            self.pending_focus_restore = None;
            return;
        }

        if !focus_behavior.can_focus() {
            return;
        }

        self.focus_main_target_with_visibility(
            pending.target.element_id,
            path,
            pending.visible,
            FocusReason::Programmatic,
        );
    }

    /// Apply a focus request from an event outcome if the target still exists
    /// and accepts keyboard focus.
    pub(in crate::view_host::container) fn apply_focus_request(&mut self, id: ElementId) {
        let Some(path) = self.path_for_id(id).map(ToOwned::to_owned) else {
            return;
        };

        let can_focus = self
            .element_at_path_mut(&path)
            .is_some_and(|(element, _)| element.focus_behavior().can_focus());
        if can_focus {
            self.focus_main_target(id, path, FocusReason::Programmatic);
        }
    }

    /// Move keyboard focus to an element in the main tree and synthesize focus
    /// lost/gained events for the affected elements.
    pub(in crate::view_host::container) fn focus_main_target(
        &mut self,
        id: ElementId,
        path: Vec<usize>,
        reason: FocusReason,
    ) {
        let behavior = self
            .element_at_path_mut(&path)
            .map(|(element, _)| element.focus_behavior())
            .unwrap_or(FocusBehavior::none());
        let visible = Self::focus_visible_for_reason(behavior.indicator_policy(), reason);
        self.focus_main_target_with_visibility(id, path, visible, reason);
    }

    pub(super) fn focus_main_target_with_visibility(
        &mut self,
        id: ElementId,
        path: Vec<usize>,
        visible: bool,
        reason: FocusReason,
    ) {
        self.pending_focus_restore = None;
        self.active_scene_id = self.scene_id_for_path(&path);
        self.scene_context_initialized = true;
        let target = FocusedElement::new(FocusDomain::Main, id, path);
        let change = self.focus_manager.set_focus(target, visible);
        if !change.changed {
            self.interaction_state.set_focus(Some(id));
            self.cached_focus_path = change.new.as_ref().map(|target| target.path.clone());
            return;
        }

        if change.target_changed
            && let Some(old) = change.old
        {
            self.notify_focus_change(&old, false, reason);
        }

        let reveal_target = change.target_changed.then(|| change.new.clone()).flatten();

        if change.target_changed {
            if let Some(new_target) = change.new {
                self.interaction_state
                    .set_focus(Some(new_target.element_id));
                self.cached_focus_path = Some(new_target.path.clone());
                self.notify_focus_change(&new_target, true, reason);
            }
        } else if change.visibility_changed
            && let Some(new_target) = change.new
        {
            self.interaction_state
                .set_focus(Some(new_target.element_id));
            self.cached_focus_path = Some(new_target.path.clone());
            self.notify_focus_visibility_change(&new_target, change.visible, reason);
        }

        if matches!(
            reason,
            FocusReason::Keyboard | FocusReason::Programmatic | FocusReason::Accessibility
        ) && let Some(target) = reveal_target
        {
            self.scroll_focus_target_into_view(&target);
        }

        self.request_redraw();
    }

    /// Reveal a newly focused descendant through each nested scroll ancestor,
    /// inside-out. Each responder reports the translation it applied, letting
    /// the next outer ancestor evaluate the target's updated window-space rect
    /// without an intermediate layout pass.
    fn scroll_focus_target_into_view(&mut self, target: &FocusedElement) {
        let dirty_registry = self.dirty_registry.clone();
        let Some(event_path) = self.build_event_path(&target.path, Some(target.element_id)) else {
            return;
        };
        let depth = event_path.depth();
        let mut target_bounds = event_path.node_at(depth).bounds;
        let resolved_path = event_path.target_indices().to_vec();
        let ancestor_bounds: Vec<_> = (0..depth).map(|d| event_path.node_at(d).bounds).collect();
        drop(event_path);
        let now = self.animation_time;

        for ancestor_depth in (0..depth).rev() {
            let prefix = &resolved_path[..ancestor_depth];
            let Some((element, _)) = self.element_at_path_mut(prefix) else {
                continue;
            };
            let Some(reveal) =
                element.scroll_rect_into_view(target_bounds, ancestor_bounds[ancestor_depth], now)
            else {
                continue;
            };
            let invalidate_captures =
                super::route_source_invalidation(element, &reveal.outcome, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, prefix);
            target_bounds.origin.x += reveal.content_translation.x;
            target_bounds.origin.y += reveal.content_translation.y;
            self.apply_event_result(&reveal.outcome);
        }
    }

    /// Clear keyboard focus in the main tree.
    pub(in crate::view_host::container) fn clear_main_focus(&mut self, reason: FocusReason) {
        self.pending_focus_restore = None;
        self.clear_main_focus_preserving_restore(reason);
    }

    pub(super) fn clear_main_focus_preserving_restore(&mut self, reason: FocusReason) {
        let change = self.focus_manager.clear_focus();
        if let Some(old) = change.old {
            self.notify_focus_change(&old, false, reason);
        }

        self.interaction_state.set_focus(None);
        self.cached_focus_path = None;

        if change.changed {
            self.request_redraw();
        }
    }

    pub(super) fn notify_focus_change(
        &mut self,
        target: &FocusedElement,
        focused: bool,
        reason: FocusReason,
    ) {
        let dirty_registry = self.dirty_registry.clone();
        if target.domain != FocusDomain::Main {
            return;
        }

        let event = if focused {
            InputEvent::FocusGained {
                reason,
                visible: self.focus_manager.focus_visible(),
                timestamp: EventTimestamp::now(),
            }
        } else {
            InputEvent::FocusLost {
                reason,
                timestamp: EventTimestamp::now(),
            }
        };
        let request_writer = self.session_request_writer(false);

        if let Some((element, bounds)) = self.element_at_path_mut(&target.path)
            && element.element_id() == target.element_id
        {
            let ctx = synthetic_target_ctx(Some(target.element_id), request_writer);
            let result = { element.on_event(&event, &ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(element, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &target.path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(target.element_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(&event),
            );
        }
    }

    pub(super) fn notify_focus_visibility_change(
        &mut self,
        target: &FocusedElement,
        visible: bool,
        reason: FocusReason,
    ) {
        let dirty_registry = self.dirty_registry.clone();
        if target.domain != FocusDomain::Main {
            return;
        }

        let event = InputEvent::FocusVisibilityChanged {
            reason,
            visible,
            timestamp: EventTimestamp::now(),
        };
        let request_writer = self.session_request_writer(false);

        if let Some((element, bounds)) = self.element_at_path_mut(&target.path)
            && element.element_id() == target.element_id
        {
            let ctx = synthetic_target_ctx(Some(target.element_id), request_writer);
            let result = { element.on_event(&event, &ctx, bounds) };
            let invalidate_captures =
                super::route_source_invalidation(element, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, &target.path);
            #[cfg(any(test, feature = "test-introspection"))]
            self.record_dispatch(
                Some(target.element_id),
                super::super::DispatchChannel::Event,
                super::input_event_kind(&event),
            );
        }
    }

    #[inline]
    pub(super) fn focus_visible_for_reason(
        policy: FocusIndicatorPolicy,
        reason: FocusReason,
    ) -> bool {
        match policy {
            FocusIndicatorPolicy::Always => true,
            FocusIndicatorPolicy::Never => false,
            FocusIndicatorPolicy::Automatic => matches!(
                reason,
                FocusReason::Keyboard | FocusReason::Programmatic | FocusReason::Accessibility
            ),
        }
    }

    pub(super) fn refresh_focus_chain_cache(&mut self) {
        let chain = self.focus_chain();
        self.focus_manager.set_tab_order(FocusDomain::Main, chain);
    }

    pub(super) fn focus_chain(&self) -> Vec<FocusedElement> {
        let mut targets = Vec::new();
        let mut path = Vec::new();
        if let Some(root) = self.reconciler.root() {
            Self::collect_focus_targets(root, &mut path, &mut targets);
        }
        targets
    }

    pub(in crate::view_host::container) fn collect_focus_targets(
        element: &dyn AnyElement,
        path: &mut Vec<usize>,
        targets: &mut Vec<FocusedElement>,
    ) {
        let behavior = element.focus_behavior();

        // A `ScopeRoot` (modal barrier) restarts the targets list: any
        // focus targets discovered earlier in the walk belong to the
        // user view "below" the modal and must be excluded so Tab stays
        // trapped. Later scope roots overwrite earlier ones — topmost
        // modal wins.
        if behavior.is_scope_root() {
            targets.clear();
        }

        if behavior.is_tab_stop() {
            targets.push(FocusedElement::new(
                FocusDomain::Main,
                element.element_id(),
                path.clone(),
            ));
        }

        if element.is_semantic_boundary() {
            return;
        }

        for (index, child) in element.children().iter().enumerate() {
            path.push(index);
            Self::collect_focus_targets(child.as_ref(), path, targets);
            path.pop();
        }
    }

    /// Find the first element with a pending one-shot auto-focus, clear
    /// its flag, and focus its first focusable descendant. Returns
    /// whether a pending element was FOUND (regardless of whether focus
    /// could be applied), so the census-gated caller (audit G8) can loop
    /// until a multi-arm frame is fully drained — the pre-gate code
    /// re-walked every layout pass and drained one arm per frame.
    pub(in crate::view_host::container) fn apply_pending_auto_focus(&mut self) -> bool {
        let request = {
            let Some(root) = self.reconciler.root() else {
                return false;
            };
            self.spatial_path.clear();
            let request = Self::find_pending_auto_focus(root, &mut self.spatial_path);
            self.spatial_path.clear();
            request
        };

        let Some((auto_focus_path, target)) = request else {
            return false;
        };

        if let Some((element, _)) = self.element_at_path_mut(&auto_focus_path) {
            element.clear_auto_focus_pending();
        }

        let Some(target) = target else {
            return true;
        };

        let can_focus = self
            .element_at_path_mut(&target.path)
            .is_some_and(|(element, _)| element.focus_behavior().can_focus());
        if can_focus {
            self.focus_main_target(target.element_id, target.path, FocusReason::Programmatic);
        }
        true
    }

    pub(super) fn find_pending_auto_focus(
        element: &dyn AnyElement,
        path: &mut Vec<usize>,
    ) -> Option<(Vec<usize>, Option<FocusedElement>)> {
        if element.auto_focus_pending() {
            let auto_focus_path = path.clone();
            let mut targets = Vec::new();
            Self::collect_focus_targets(element, path, &mut targets);
            return Some((auto_focus_path, targets.into_iter().next()));
        }

        if element.is_semantic_boundary() {
            return None;
        }

        for (index, child) in element.children().iter().enumerate() {
            path.push(index);
            let request = Self::find_pending_auto_focus(child.as_ref(), path);
            path.pop();
            if request.is_some() {
                return request;
            }
        }

        None
    }

    /// Apply any pending programmatic focus requests posted by elements via
    /// `pending_focus_request`. Called by the host after layout, after
    /// `apply_pending_auto_focus`. Walks the tree once; collects every
    /// requesting path along with its first focusable descendant; applies
    /// in document order.
    pub(in crate::view_host::container) fn apply_pending_focus_requests(&mut self) {
        let requests = {
            let Some(root) = self.reconciler.root() else {
                return;
            };
            self.spatial_path.clear();
            let mut collected = Vec::new();
            Self::collect_pending_focus_requests(root, &mut self.spatial_path, &mut collected);
            self.spatial_path.clear();
            collected
        };

        for (request_path, target) in requests {
            // Atomically claim the request at apply time (audit B9): the
            // value applied is exactly the value drained. The old
            // peek (collect) -> apply -> clear sequence erased, unapplied,
            // any request that landed between the peek and the clear, and
            // applied stale values when the request changed in between.
            // The take drains whether or not the apply below succeeds, so
            // a failed apply doesn't loop on the next pass.
            let Some((element, _)) = self.element_at_path_mut(&request_path) else {
                continue;
            };
            let Some(request) = element.take_pending_focus_request() else {
                continue;
            };

            match request {
                crate::state::FocusRequest::Focus => {
                    let Some(target) = target else {
                        continue;
                    };
                    let can_focus = self
                        .element_at_path_mut(&target.path)
                        .is_some_and(|(elem, _)| elem.focus_behavior().can_focus());
                    if can_focus {
                        self.focus_main_target(
                            target.element_id,
                            target.path,
                            FocusReason::Programmatic,
                        );
                    }
                }
                crate::state::FocusRequest::Blur => {
                    // Only act when the requesting subtree currently owns
                    // focus — never let a stale request steal focus from
                    // another element.
                    let Some(focused_id) = self.interaction_state.focused() else {
                        continue;
                    };
                    let request_owns_focus = target.is_some_and(|t| t.element_id == focused_id);
                    if request_owns_focus {
                        self.clear_main_focus(FocusReason::Programmatic);
                    }
                }
            }
        }
    }

    /// Collect the path (and first focusable descendant) of every element
    /// with a pending focus request. The request VALUE is deliberately not
    /// collected: this immutable walk only locates requesters; the apply
    /// loop claims the value atomically via `take_pending_focus_request`
    /// at apply time, so the request can't change (or be erased) between
    /// observation and drain (audit B9).
    pub(super) fn collect_pending_focus_requests(
        element: &dyn AnyElement,
        path: &mut Vec<usize>,
        out: &mut Vec<(Vec<usize>, Option<FocusedElement>)>,
    ) {
        if element.pending_focus_request().is_some() {
            let request_path = path.clone();
            let mut targets = Vec::new();
            Self::collect_focus_targets(element, path, &mut targets);
            out.push((request_path, targets.into_iter().next()));
        }

        if element.is_semantic_boundary() {
            return;
        }

        for (index, child) in element.children().iter().enumerate() {
            path.push(index);
            Self::collect_pending_focus_requests(child.as_ref(), path, out);
            path.pop();
        }
    }

    /// Debug-checked census (audit G8 follow-up): when the focus-request
    /// gate decides to SKIP the post-layout scan, verify the skip was
    /// sound by running the same collection walk the scan would have
    /// run. A pending request found here was armed without bumping the
    /// request generation — the gate will skip it forever, so fail loud
    /// instead of silently never applying focus. Uses the identical
    /// traversal (same semantic-boundary pruning) so anything
    /// unreachable by the real scan cannot false-positive here.
    #[cfg(debug_assertions)]
    pub(in crate::view_host::container) fn debug_assert_no_uncensused_focus_requests(&mut self) {
        let Some(root) = self.reconciler.root() else {
            return;
        };
        self.spatial_path.clear();
        let mut collected = Vec::new();
        Self::collect_pending_focus_requests(root, &mut self.spatial_path, &mut collected);
        self.spatial_path.clear();
        assert!(
            collected.is_empty(),
            "element at path {:?} holds a pending focus request the \
             focus-request census never saw: the census-gated post-layout \
             scan (audit G8) skipped this frame and will never apply it. \
             Arm through FocusState::request_focus/request_blur, or call \
             kui::state::notify_focus_request_armed() after arming a \
             plain-field request (see Focusable::pending_focus_request).",
            collected[0].0,
        );
    }

    /// Auto-focus twin of
    /// [`debug_assert_no_uncensused_focus_requests`](Self::debug_assert_no_uncensused_focus_requests):
    /// verifies a skipped `apply_pending_auto_focus` scan had nothing to
    /// find. A pending arm found here came from a custom
    /// `Focusable::auto_focus_pending` implementation that never called
    /// `kui::state::notify_auto_focus_armed()`.
    #[cfg(debug_assertions)]
    pub(in crate::view_host::container) fn debug_assert_no_uncensused_auto_focus(&mut self) {
        let Some(root) = self.reconciler.root() else {
            return;
        };
        self.spatial_path.clear();
        let pending = Self::find_pending_auto_focus(root, &mut self.spatial_path);
        self.spatial_path.clear();
        assert!(
            pending.is_none(),
            "element at path {:?} has auto-focus pending that the arm \
             census never saw: the census-gated post-layout scan (audit \
             G8) skipped this frame and will never apply it. Arm through \
             the AutoFocus wrapper, or call \
             kui::state::notify_auto_focus_armed() after arming a \
             plain-field flag (see Focusable::auto_focus_pending).",
            pending.as_ref().map(|(path, _)| path),
        );
    }
}
