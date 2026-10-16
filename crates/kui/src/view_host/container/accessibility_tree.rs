use std::collections::HashMap;

use super::{
    AccessibilityNode, Action, ActionData, ActionRequest, AnyElement, ElementId, EventOutcome,
    EventTimestamp, FocusReason, Hash, Hasher, InputEvent, Key, KeyboardEvent, NamedKey, Node,
    NodeId, Point, Rect, TreeId, TreeUpdate, ViewContainer, accessibility,
};
use crate::accessibility::{AccessibilityActionRequest, AccessibilityRole};
use crate::input::{Command, CommandScope};
use crate::overlay::host::OverlayHostElement;

/// High-bit-tagged NodeId range used for announcement virtual nodes. The
/// action handler resolves high-bit ids through the virtual-child side
/// table (audit C-041); announcement ids are never entered there, so a
/// stale "click my announcement" request still falls out as ignored.
const ANNOUNCEMENT_NODE_BASE: u64 = 0x8000_0000_0000_0001;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AccessibilityTarget {
    Element(ElementId),
    VirtualChild { owner: ElementId, index: usize },
}

impl ViewContainer {
    /// Build a full AccessKit tree update from the current layout.
    pub fn accessibility_tree_update(&self) -> TreeUpdate {
        let mut nodes = Vec::new();
        let mut root_children = Vec::new();
        let mut targets = HashMap::new();

        if let Some(root) = self.reconciler.root() {
            let host = root
                .as_any()
                .downcast_ref::<OverlayHostElement>()
                .expect("ViewContainer root must be an OverlayHostElement");
            let local_bounds = host.user_view_bounds();
            let user_bounds = Rect::new(
                Point::new(
                    self.root_bounds.origin.x + local_bounds.origin.x,
                    self.root_bounds.origin.y + local_bounds.origin.y,
                ),
                local_bounds.size,
            );
            // Preserve the user's historical path namespace: the former
            // full-host walk reached this subtree through child[0]. Overlay
            // entries remain an explicit second pass below because that
            // route owns their layout gate, absolute bounds, and
            // OverlayId-derived salt.
            let mut path = vec![OverlayHostElement::USER_VIEW];
            if let Some(id) = Self::collect_accessibility_tree(
                host.user_view(),
                user_bounds,
                1,
                &mut path,
                &mut nodes,
                &mut targets,
            ) {
                root_children.push(id);
            }
        }

        if let Some(layer) = Self::overlay_layer_static(&self.reconciler) {
            for entry in layer.entries() {
                let Some(element) = layer.element_for(entry.id) else {
                    continue;
                };
                // Pre-layout entries don't appear in the a11y tree —
                // their geometry is unknown until `layout_overlays`
                // runs. Skipping defers them to the next frame rather
                // than emitting bogus zero-rects.
                let Some(bounds) = entry.bounds else {
                    continue;
                };
                let mut path = vec![entry.id.value() as usize];
                if let Some(id) = Self::collect_accessibility_tree(
                    element,
                    bounds,
                    2 ^ entry.id.value(),
                    &mut path,
                    &mut nodes,
                    &mut targets,
                ) {
                    root_children.push(id);
                }
            }
        }

        // Wholesale replacement is atomic with respect to action routing.
        // Every emit is a full tree, so stale adapter-held ids either retain
        // their exact backing target or miss conservatively.
        *self.a11y_targets.lock() = targets;

        // Drain queued live-region announcements and emit them as virtual
        // nodes parented under the root, shaped to each platform adapter's
        // trigger contract (audit C-040):
        // - macOS (accesskit_macos 0.27) generates the announcement only
        //   when `NodeWrapper::label().is_some() && live != Off` and SPEAKS
        //   that label. For `Role::Label` the label reads `value()`, not the
        //   name, so a name-only Label live node is silent.
        // - Windows / AT-SPI key off the NAME instead. So both are set.
        // - Every adapter first runs the node through accesskit_consumer's
        //   `common_filter`, which excludes `Role::GenericContainer` — the
        //   node must carry a filter-visible role (Text → `Label`).
        // - Adapters announce on `node_added` / value-CHANGED `node_updated`,
        //   so ids come from a monotonic sequence: a repeated identical
        //   announcement still arrives as a fresh node, never as a
        //   no-change diff that would be dropped.
        for announcement in self.announcer_sink.drain() {
            let seq = self
                .a11y_announcement_seq
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let id = NodeId(ANNOUNCEMENT_NODE_BASE.wrapping_add(seq));
            let node = AccessibilityNode::new(AccessibilityRole::Text)
                .name(announcement.text.clone())
                .value(announcement.text)
                .live(announcement.priority);
            nodes.push((id, node.to_accesskit_node(std::iter::empty::<NodeId>())));
            root_children.push(id);
        }

        // The unified focus chain covers user view + modal subtrees;
        // `interaction_state.focused()` is authoritative — but the focus id
        // may only reference a node that was actually emitted:
        // accesskit_consumer validates every update and PANICS on a focus id
        // missing from the node list (audit C-042). kui legally permits
        // Focusable-without-Accessible (and projections missing
        // `.element_id`), so a dangling focus clamps to the window root —
        // a degraded announcement instead of an AT-only main-thread crash.
        // The warn keeps the underlying authoring gap visible.
        let focus = match self
            .interaction_state
            .focused()
            .map(accessibility::node_id_for_element)
        {
            Some(id) if nodes.iter().any(|(node_id, _)| *node_id == id) => id,
            Some(id) => {
                tracing::warn!(
                    target: "kui::accessibility",
                    focused_node = id.0,
                    "focused element emitted no accessibility node; \
                     clamping TreeUpdate.focus to the window root",
                );
                accessibility::ROOT_NODE_ID
            }
            None => accessibility::ROOT_NODE_ID,
        };

        let scale_factor = self
            .environment
            .get::<crate::responsive::ViewportMetrics>()
            .map_or(1.0, |metrics| f64::from(metrics.scale_factor));
        accessibility::full_tree_update(root_children, nodes, focus, scale_factor)
    }

    /// Build + return the accessibility tree update only when assistive
    /// technology is active AND something the tree depends on may have
    /// changed since the last emit; otherwise `None`, so the caller skips
    /// both the O(tree) walk and the cross-thread send.
    ///
    /// Activation gate (audit G7): while the AT latch is inactive,
    /// nothing is built — AccessKit's own laziness is the
    /// `update_if_active` CLOSURE, so building the update eagerly on the
    /// producer side and letting the adapter discard it defeated the
    /// design. The inactive→active transition (AccessKit's
    /// `ActivationHandler` fired; our handler returned `None`, leaving
    /// the platform adapter in placeholder state) forces one emit on the
    /// next produced frame regardless of the change gates; every kui
    /// emit is a full `TreeUpdate`, which is exactly what the
    /// placeholder adapter requires to finish activating. Announcements
    /// queued while inactive are dropped — no AT can hear them, and the
    /// queue must not grow unbounded.
    ///
    /// `tree_or_overlay_changed` is the [`Self::rebuild`] result for this frame
    /// (any reconcile / overlay change). The remaining inputs are read here: a
    /// layout pass that moved bounds (`a11y_dirty`, set by [`Self::layout`]), a
    /// focus move, and pending live-region announcements. A paint-only frame
    /// (e.g. a crosshair following the cursor) changes none of these, so it is
    /// skipped — the dominant per-frame accessibility cost on the mouse-move
    /// hot path.
    ///
    /// Never skips while active with an announcement pending —
    /// [`Self::accessibility_tree_update`] is what drains the announcer queue.
    pub fn accessibility_tree_update_if_changed(
        &mut self,
        tree_or_overlay_changed: bool,
    ) -> Option<TreeUpdate> {
        // Semantic-only dirt belongs to this gate, not rebuild/layout/paint.
        // Drain before checking AT activation: an inactive adapter avoids the
        // tree walk, while `a11y_dirty` remains sticky until a later active
        // emission consumes the semantic change.
        self.dirty_registry
            .drain_accessibility_changed_into(&mut self.accessibility_dirty_scratch);
        self.accessibility_dirty_scratch_peak
            .record(self.accessibility_dirty_scratch.len());
        if !self.accessibility_dirty_scratch.is_empty() {
            self.a11y_dirty = true;
        }
        let active = self
            .a11y_activation
            .load(std::sync::atomic::Ordering::Acquire);
        let just_activated = active && !self.a11y_was_active;
        self.a11y_was_active = active;
        if !active {
            // No assistive tech: skip the build and the send. Drop queued
            // announcements so the sink cannot grow unbounded; the sticky
            // change flags (a11y_dirty, focus bookkeeping) stay latched —
            // the activation emit below refreshes everything anyway.
            if !self.announcer_sink.is_empty() {
                drop(self.announcer_sink.drain());
            }
            return None;
        }
        let focus = self.interaction_state.focused();
        let should = just_activated
            || accessibility_should_emit(
                self.a11y_emitted_once,
                tree_or_overlay_changed,
                self.a11y_dirty,
                !self.announcer_sink.is_empty(),
                focus != self.a11y_last_focus,
            );
        if !should {
            return None;
        }
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.a11y_tree_builds += 1;
        }
        let update = self.accessibility_tree_update();
        self.a11y_emitted_once = true;
        self.a11y_last_focus = focus;
        self.a11y_dirty = false;
        Some(update)
    }

    /// Route an AccessKit action request back into the framework.
    pub fn handle_accessibility_action(&mut self, request: &ActionRequest) -> EventOutcome {
        // Input entry point: actions dispatch focus / command / keyboard
        // work that can mutate overlay-relevant element state without a
        // recompose, so the next `rebuild()` must run the declarative
        // overlay sync (audit G8; see `handle_input_outcome`) — and
        // can auto-paint-mark elements with no ancestor aggregate, so
        // the next paint-flag clear must be the full walk (audit I2).
        self.overlay_sync_pending = true;
        self.poison_scoped_paint_clear();
        if request.target_tree != TreeId::ROOT {
            return EventOutcome::ignored();
        }

        let raw_node = request.target_node.0;
        let mapped = self.a11y_targets.lock().get(&raw_node).copied();
        if let Some(AccessibilityTarget::VirtualChild { owner, index }) = mapped {
            return match request.action {
                Action::Click => self.perform_element_accessibility_action(
                    owner,
                    &AccessibilityActionRequest::ActivateVirtualChild(index),
                ),
                _ => EventOutcome::ignored(),
            };
        }
        if mapped.is_none() && raw_node & 0x8000_0000_0000_0000 != 0 {
            // High-bit ids are synthesized nodes without a backing element:
            // announcements, path-hash groupings — and virtual children.
            // The first two are legitimately unroutable, but virtual
            // children ADVERTISE actions, so their requests resolve through
            // the side table to (owning element, emission index) and
            // dispatch to the owner (audit C-041).
            return EventOutcome::ignored();
        }
        if raw_node == accessibility::ROOT_NODE_ID.0 {
            return EventOutcome::ignored();
        }

        let target_id = match mapped {
            Some(AccessibilityTarget::Element(element)) => element,
            Some(AccessibilityTarget::VirtualChild { .. }) => unreachable!(),
            None => ElementId::from_raw(raw_node),
        };
        let Some(path) = self.path_for_id(target_id).map(ToOwned::to_owned) else {
            return EventOutcome::ignored();
        };

        match request.action {
            Action::Focus => {
                let can_focus = self
                    .element_at_path_mut(&path)
                    .is_some_and(|(element, _)| element.focus_behavior().can_focus());
                if can_focus {
                    self.focus_main_target(target_id, path, FocusReason::Accessibility);
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                }
            }
            Action::Blur => {
                if self.interaction_state.focused() == Some(target_id) {
                    self.clear_main_focus(FocusReason::Accessibility);
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                }
            }
            Action::Click => {
                let direct = self.perform_element_accessibility_action(
                    target_id,
                    &AccessibilityActionRequest::Press,
                );
                if direct.is_handled() {
                    direct
                } else {
                    self.activate_target(target_id, path)
                }
            }
            // Every shipped adapter speaks SetValue for both text
            // (ActionData::Value — macOS setAccessibilityValue:, UIA
            // ValuePattern, AT-SPI) and numeric controls
            // (ActionData::NumericValue — UIA RangeValue). The element
            // services it through its normal mutation path (audit C-029/
            // C-030).
            Action::SetValue => match &request.data {
                Some(ActionData::Value(value)) => self.perform_element_accessibility_action(
                    target_id,
                    &AccessibilityActionRequest::SetValue(value.to_string()),
                ),
                Some(ActionData::NumericValue(value)) => self.perform_element_accessibility_action(
                    target_id,
                    &AccessibilityActionRequest::SetNumericValue(*value),
                ),
                _ => EventOutcome::ignored(),
            },
            // Kept as an additional arm alongside SetValue: no shipped
            // adapter emits ReplaceSelectedText today, but the element-side
            // insert-at-caret semantics are the correct ones if one ever
            // does (audit C-029).
            Action::ReplaceSelectedText => {
                let Some(ActionData::Value(value)) = &request.data else {
                    return EventOutcome::ignored();
                };
                self.perform_element_accessibility_action(
                    target_id,
                    &AccessibilityActionRequest::ReplaceSelectedText(value.to_string()),
                )
            }
            // VoiceOver's adjust gesture / UIA RangeValue stepping
            // (audit C-030).
            Action::Increment => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::Increment,
            ),
            Action::Decrement => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::Decrement,
            ),
            Action::ScrollUp => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::ScrollUp,
            ),
            Action::ScrollDown => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::ScrollDown,
            ),
            Action::ScrollLeft => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::ScrollLeft,
            ),
            Action::ScrollRight => self.perform_element_accessibility_action(
                target_id,
                &AccessibilityActionRequest::ScrollRight,
            ),
            Action::SetScrollOffset => {
                let Some(ActionData::SetScrollOffset(point)) = &request.data else {
                    return EventOutcome::ignored();
                };
                self.perform_element_accessibility_action(
                    target_id,
                    &AccessibilityActionRequest::SetScrollOffset {
                        x: point.x as f32,
                        y: point.y as f32,
                    },
                )
            }
            Action::Expand | Action::Collapse => self.activate_target(target_id, path),
            _ => EventOutcome::ignored(),
        }
    }

    /// Deliver a resolved [`AccessibilityActionRequest`] to the element
    /// with `target_id`, then apply the outcome's invalidation exactly like
    /// an input event's (mirrors [`Self::dispatch_command`]).
    ///
    /// Permissive like every sibling consumer of a cached path (audit G4):
    /// a request against an element that no longer resolves must miss,
    /// never abort.
    fn perform_element_accessibility_action(
        &mut self,
        target_id: ElementId,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let Some(path) = self.path_for_id(target_id).map(ToOwned::to_owned) else {
            return EventOutcome::ignored();
        };
        let outcome = {
            let Some((element, _bounds)) = self.element_at_path_mut(&path) else {
                return EventOutcome::ignored();
            };
            // A stale map entry must not deliver to whatever element now
            // lives at the old path.
            if element.element_id() != target_id {
                return EventOutcome::ignored();
            }
            let outcome = element.perform_accessibility_action(request);
            let invalidate_captures = super::event_dispatch::route_source_invalidation(
                element,
                &outcome,
                &dirty_registry,
            );
            self.invalidate_event_boundaries(invalidate_captures, &path);
            outcome
        };
        if outcome.is_handled() {
            self.apply_event_result(&outcome);
        }
        outcome
    }

    /// Shared activation body for `Click` / `Expand` / `Collapse`: scope the
    /// scene to the target's path, focus it, then dispatch the `activate`
    /// command to the focused element — falling back to routing a synthetic
    /// activation key press when no command handler claims it. Kept as one
    /// method so the activation arms cannot drift apart.
    fn activate_target(&mut self, target_id: ElementId, path: Vec<usize>) -> EventOutcome {
        self.active_scene_id = self.scene_id_for_path(&path);
        self.scene_context_initialized = true;
        self.focus_main_target(target_id, path, FocusReason::Accessibility);
        let focused_id = self.interaction_state.focused();
        let focused_path = self.cached_focus_path.clone();
        let command_result = focused_path.map_or(EventOutcome::ignored(), |path| {
            self.dispatch_command_to_path(
                &path,
                Command::activate(),
                CommandScope::Focused,
                focused_id,
            )
        });
        if command_result.is_handled() {
            command_result
        } else {
            self.route_keyboard_to_focused(&Self::accessibility_activation_event())
        }
    }

    fn accessibility_activation_event() -> InputEvent {
        InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::Enter),
                physical_key: crate::input::PhysicalKey::Unidentified,
                modifiers: crate::input::Modifiers::empty(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        }
    }

    fn collect_accessibility_tree(
        element: &dyn AnyElement,
        bounds: Rect,
        salt: u64,
        path: &mut Vec<usize>,
        nodes: &mut Vec<(NodeId, Node)>,
        targets: &mut HashMap<u64, AccessibilityTarget>,
    ) -> Option<NodeId> {
        let mut child_ids = Vec::new();
        let mut virtual_ids = Vec::new();

        for (index, virtual_child) in element
            .accessibility_virtual_children(bounds)
            .into_iter()
            .enumerate()
        {
            path.push(usize::MAX);
            path.push(index);
            let id = Self::node_id_for_path(path, salt);
            path.pop();
            path.pop();
            nodes.push((id, virtual_child.to_accesskit_node([])));
            child_ids.push(id);
            virtual_ids.push(id);
            // Virtual children have no backing element, so action requests
            // targeting them must route to the OWNER with the emission
            // index (audit C-041).
            targets.insert(
                id.0,
                AccessibilityTarget::VirtualChild {
                    owner: element.element_id(),
                    index,
                },
            );
        }

        if !element.is_semantic_boundary() {
            let child_bounds_cache = element.cached_child_bounds();
            for (index, child) in element.children().iter().enumerate() {
                // A11y-only pruning (audit C-039): a labeled control keeps
                // the visual text child that duplicates its name out of the
                // projection while the child stays live for layout/events.
                if element.accessibility_child_hidden(index) {
                    continue;
                }
                let local_bounds = child_bounds_cache.get(index).copied().unwrap_or(Rect::ZERO);
                let child_bounds = Rect::new(
                    Point::new(
                        bounds.origin.x + local_bounds.origin.x,
                        bounds.origin.y + local_bounds.origin.y,
                    ),
                    local_bounds.size,
                );
                path.push(index);
                if let Some(child_id) = Self::collect_accessibility_tree(
                    child.as_ref(),
                    child_bounds,
                    salt,
                    path,
                    nodes,
                    targets,
                ) {
                    child_ids.push(child_id);
                }
                path.pop();
            }
        }

        if let Some(mut props) = element.accessibility() {
            if props.bounds.is_none() {
                props.bounds = Some(bounds);
            }
            let id = props
                .element_id
                .map(accessibility::node_id_for_element)
                .unwrap_or_else(|| Self::node_id_for_path(path, salt));
            targets.insert(id.0, AccessibilityTarget::Element(element.element_id()));
            let mut node = props.to_accesskit_node(child_ids);
            // Caret/selection positions reference virtual TextRun children
            // by emission index; only here are their NodeIds known
            // (audit C-029).
            if let Some(selection) = props.resolve_text_selection(&virtual_ids) {
                node.set_text_selection(selection);
            }
            nodes.push((id, node));
            return Some(id);
        }

        match child_ids.len() {
            0 => None,
            1 => child_ids.into_iter().next(),
            _ => {
                let id = Self::node_id_for_path(path, salt);
                let props = AccessibilityNode::new(accessibility::AccessibilityRole::Generic)
                    .bounds(bounds);
                nodes.push((id, props.to_accesskit_node(child_ids)));
                Some(id)
            }
        }
    }

    fn node_id_for_path(path: &[usize], salt: u64) -> NodeId {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        salt.hash(&mut hasher);
        path.hash(&mut hasher);
        NodeId(0x8000_0000_0000_0000 | hasher.finish())
    }
}

/// Whether `accessibility_tree_update_if_changed` must rebuild + emit the
/// AccessKit tree this frame, versus skipping because it is provably identical
/// to the last emit.
///
/// Emit on the first frame, on any tree/overlay change (`tree_or_overlay_changed`),
/// any other a11y change with no rebuild (`a11y_dirty`: a layout re-measure or a
/// `needs_accessibility` event), any pending live announcement (the update drains
/// that queue — a skip would strand it), or any focus move. A paint-only frame
/// satisfies none of these, so it skips.
#[allow(clippy::fn_params_excessive_bools)]
#[inline]
fn accessibility_should_emit(
    emitted_once: bool,
    tree_or_overlay_changed: bool,
    a11y_dirty: bool,
    announcements_pending: bool,
    focus_changed: bool,
) -> bool {
    !emitted_once || tree_or_overlay_changed || a11y_dirty || announcements_pending || focus_changed
}

#[cfg(test)]
mod tests {
    use super::accessibility_should_emit;

    #[test]
    fn emits_on_the_first_frame_before_anything_is_known() {
        // Nothing emitted yet → must emit to establish the AccessKit tree.
        assert!(accessibility_should_emit(false, false, false, false, false));
    }

    #[test]
    fn skips_a_clean_repeat_frame() {
        // Already emitted; no tree/layout/focus change and no pending
        // announcement → the tree is identical, so skip the O(tree) walk and
        // the cross-thread send. This is the mouse-move hot path.
        assert!(!accessibility_should_emit(true, false, false, false, false));
    }

    #[test]
    fn emits_when_the_tree_or_overlays_changed() {
        assert!(accessibility_should_emit(true, true, false, false, false));
    }

    #[test]
    fn emits_when_layout_re_measured() {
        // Layout re-measuring can move node bounds, which the a11y tree carries.
        assert!(accessibility_should_emit(true, false, true, false, false));
    }

    #[test]
    fn emits_when_announcements_are_pending() {
        // `accessibility_tree_update` drains the announcer queue as a side
        // effect — skipping with a pending announcement would strand it.
        assert!(accessibility_should_emit(true, false, false, true, false));
    }

    #[test]
    fn emits_when_focus_moved() {
        assert!(accessibility_should_emit(true, false, false, false, true));
    }
}
