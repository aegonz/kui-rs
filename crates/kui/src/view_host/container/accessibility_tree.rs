use std::collections::HashMap;

use smallvec::SmallVec;

use super::{
    AccessibilityNode, Action, ActionData, ActionRequest, AnyElement, ElementId, EventOutcome,
    EventTimestamp, FocusReason, Hash, Hasher, InputEvent, Key, KeyboardEvent, NamedKey, Node,
    NodeId, Point, Rect, TreeId, TreeUpdate, ViewContainer, accessibility,
};
use crate::accessibility::{AccessibilityActionRequest, AccessibilityRole};
use crate::frame::WorkBudget;
use crate::input::{Command, CommandScope};
use crate::overlay::OverlayId;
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

/// One root child of the accessibility tree (FW1'): the user view, or one
/// laid-out overlay entry. The tree is built, sent and deferred by these.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum A11ySubtree {
    /// The user's view, through the overlay host's user slot.
    UserView,
    /// One overlay entry.
    Overlay(OverlayId),
}

/// A subtree AccessKit holds, and the root it was last sent with (`None`
/// when it projected no node).
#[derive(Clone, Copy, Debug)]
pub(super) struct SentSubtree {
    key: A11ySubtree,
    root: Option<NodeId>,
}

/// What [`ViewContainer::accessibility_update`] produced (FW1').
#[derive(Debug, Default)]
pub struct AccessibilityEmit {
    /// The update to send to the platform adapter, if anything was built.
    pub update: Option<TreeUpdate>,
    /// Subtrees are left to build. The frame step defers
    /// [`DeferredWork::Accessibility`](crate::frame::DeferredWork::Accessibility),
    /// and its next step continues the build.
    pub deferred: bool,
}

/// The action-target table as one subtree's collection writes it: every
/// entry carries the subtree.
struct SubtreeTargets<'m> {
    key: A11ySubtree,
    map: &'m mut HashMap<u64, (A11ySubtree, AccessibilityTarget)>,
}

impl SubtreeTargets<'_> {
    fn insert(&mut self, id: u64, target: AccessibilityTarget) {
        self.map.insert(id, (self.key, target));
    }
}

impl ViewContainer {
    /// Build a whole AccessKit tree update from the current layout, for a
    /// query (devtools, tests). It replaces the action-target table with
    /// this tree's, so actions on what it returns route. It leaves the
    /// per-frame emit's record of what AccessKit holds alone, and the
    /// build counter does not count it.
    pub fn accessibility_tree_update(&self) -> TreeUpdate {
        let mut nodes = Vec::new();
        let mut root_children = Vec::new();
        let mut targets = HashMap::new();
        for key in self.accessibility_subtrees() {
            if let Some(root) = self.collect_subtree(key, &mut nodes, &mut targets) {
                root_children.push(root);
            }
        }
        // Wholesale replacement is atomic with respect to action routing.
        *self.a11y_targets.lock() = targets;
        self.drain_announcements(&mut nodes, &mut root_children);
        let focus = self.accessibility_focus(|id| nodes.iter().any(|(node_id, _)| *node_id == id));
        accessibility::full_tree_update(
            root_children,
            nodes,
            focus,
            self.accessibility_scale_factor(),
        )
    }

    /// This frame's accessibility update, built by subtree under `budget`
    /// (FW1'; design §1 step 12 and §5). The frame step calls it after
    /// publish, so the build is off the input-to-present path.
    ///
    /// Activation gate (audit G7): while the AT latch is inactive, nothing
    /// is built — AccessKit's own laziness is the `update_if_active`
    /// closure, so building the update eagerly and letting the adapter
    /// discard it defeated the design. Announcements queued while inactive
    /// are dropped (no AT can hear them, and the queue must not grow
    /// unbounded), and so is the record of what AccessKit holds. The
    /// inactive→active transition (AccessKit's `ActivationHandler` fired;
    /// our handler returned `None`, leaving the platform adapter in
    /// placeholder state) sends one whole tree on the next emit whatever
    /// the budget, which is what the placeholder adapter needs to finish
    /// activating. So does the first emit.
    ///
    /// Change gate: `tree_or_overlay_changed` is the [`Self::rebuild`]
    /// result for this frame. The other inputs are read here: a layout pass
    /// that moved bounds (`a11y_dirty`, set by [`Self::layout`]), semantic
    /// marks, a focus move, and pending live-region announcements. A
    /// paint-only frame (a crosshair following the cursor) changes none of
    /// these and builds nothing, unless subtrees are left from an earlier
    /// emit. It never skips with an announcement pending: this is what
    /// drains the announcer queue.
    ///
    /// By subtree: the tree's root children are the user view and each
    /// laid-out overlay entry. kui keeps no per-node accessibility dirt, so
    /// a change makes every subtree pending. The subtree that holds focus
    /// is built first, then the oldest pending one, then the rest while
    /// `budget` has time left: every emit makes progress, so no subtree
    /// starves. The update lists each subtree AccessKit holds by the root
    /// it was last sent with, so AccessKit keeps it, and leaves out a
    /// subtree AccessKit never received until it is built. `deferred`
    /// reports subtrees still pending; an emit with nothing new continues
    /// them.
    pub fn accessibility_update(
        &mut self,
        tree_or_overlay_changed: bool,
        budget: WorkBudget<'_>,
    ) -> AccessibilityEmit {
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
            // the activation emit sends a whole tree anyway.
            if !self.announcer_sink.is_empty() {
                drop(self.announcer_sink.drain());
            }
            self.a11y_sent.clear();
            self.a11y_pending.clear();
            return AccessibilityEmit::default();
        }
        let focus = self.interaction_state.focused();
        let full = just_activated || !self.a11y_emitted_once;
        let should = full
            || accessibility_should_emit(
                self.a11y_emitted_once,
                tree_or_overlay_changed,
                self.a11y_dirty,
                !self.announcer_sink.is_empty(),
                focus != self.a11y_last_focus,
            );
        // Nothing changed and nothing is left (the paint-only hot path):
        // the overlay entries are not walked.
        if !should && self.a11y_pending.is_empty() {
            return AccessibilityEmit::default();
        }
        let current = self.accessibility_subtrees();
        // A subtree that is gone leaves AccessKit's tree when its root is
        // no longer listed, and takes its action targets with it: only a
        // subtree that is built drops its own, so without this the table
        // would grow with every overlay the window shows and closes.
        let tracked = self.a11y_pending.len() + self.a11y_sent.len();
        self.a11y_pending.retain(|key| current.contains(key));
        self.a11y_sent.retain(|sent| current.contains(&sent.key));
        if self.a11y_pending.len() + self.a11y_sent.len() < tracked {
            self.a11y_targets
                .lock()
                .retain(|_, (key, _)| current.contains(key));
        }
        if should {
            for key in &current {
                if !self.a11y_pending.contains(key) {
                    self.a11y_pending.push(*key);
                }
            }
        } else if self.a11y_pending.is_empty() {
            return AccessibilityEmit::default();
        }
        let mut pending = std::mem::take(&mut self.a11y_pending);
        let mut nodes = Vec::new();
        let built = self.build_pending(full, focus, budget, &mut pending, &mut nodes);
        let mut sent = std::mem::take(&mut self.a11y_sent);
        if full {
            sent.clear();
        }
        let mut root_children = merge_roots(&current, &built, &mut sent);
        self.drain_announcements(&mut nodes, &mut root_children);
        // The focus may name only a node AccessKit holds after this update:
        // one of a subtree built now or held.
        let focus_id = {
            let targets = self.a11y_targets.lock();
            self.accessibility_focus(|id| {
                targets
                    .get(&id.0)
                    .is_some_and(|(key, _)| sent.iter().any(|held| held.key == *key))
            })
        };
        let update = accessibility::full_tree_update(
            root_children,
            nodes,
            focus_id,
            self.accessibility_scale_factor(),
        );
        #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
        {
            self.a11y_tree_builds += 1;
        }
        self.a11y_emitted_once = true;
        self.a11y_last_focus = focus;
        self.a11y_dirty = false;
        let deferred = !pending.is_empty();
        self.a11y_pending = pending;
        self.a11y_sent = sent;
        AccessibilityEmit {
            update: Some(update),
            deferred,
        }
    }

    /// Whether accessibility subtrees are left from a budgeted emit while
    /// assistive technology listens (FW1'). The frame step continues them
    /// in its next step, clean or not.
    pub fn accessibility_continuation_pending(&self) -> bool {
        !self.a11y_pending.is_empty()
            && self
                .a11y_activation
                .load(std::sync::atomic::Ordering::Acquire)
    }

    /// The tree's root children in emit order: the user view, then each
    /// laid-out overlay entry. An entry with no bounds yet is left out
    /// until its first layout (its geometry is unknown, and a zero rect
    /// would be bogus).
    fn accessibility_subtrees(&self) -> SmallVec<[A11ySubtree; 4]> {
        let mut keys = SmallVec::new();
        if self.reconciler.root().is_some() {
            keys.push(A11ySubtree::UserView);
        }
        if let Some(layer) = Self::overlay_layer_static(&self.reconciler) {
            keys.extend(
                layer
                    .entries()
                    .iter()
                    .filter(|entry| entry.bounds.is_some() && layer.element_for(entry.id).is_some())
                    .map(|entry| A11ySubtree::Overlay(entry.id)),
            );
        }
        keys
    }

    /// Collect subtree `key` into `nodes` and its action targets into
    /// `targets`, and return its root. The user view keeps the user's
    /// historical path namespace: the former full-host walk reached it
    /// through child[0], salt 1. An overlay entry is projected with its
    /// window-space bounds, path `[id]` and salt `2 ^ id`.
    fn collect_subtree(
        &self,
        key: A11ySubtree,
        nodes: &mut Vec<(NodeId, Node)>,
        targets: &mut HashMap<u64, (A11ySubtree, AccessibilityTarget)>,
    ) -> Option<NodeId> {
        let mut targets = SubtreeTargets { key, map: targets };
        match key {
            A11ySubtree::UserView => {
                let root = self.reconciler.root()?;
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
                let mut path = vec![OverlayHostElement::USER_VIEW];
                Self::collect_accessibility_tree(
                    host.user_view(),
                    user_bounds,
                    1,
                    &mut path,
                    nodes,
                    &mut targets,
                )
            }
            A11ySubtree::Overlay(id) => {
                let layer = Self::overlay_layer_static(&self.reconciler)?;
                let element = layer.element_for(id)?;
                let bounds = layer
                    .entries()
                    .iter()
                    .find(|entry| entry.id == id)?
                    .bounds?;
                let mut path = vec![id.value() as usize];
                Self::collect_accessibility_tree(
                    element,
                    bounds,
                    2 ^ id.value(),
                    &mut path,
                    nodes,
                    &mut targets,
                )
            }
        }
    }

    /// Build what this emit builds out of `pending`, into `nodes`: every
    /// subtree for a whole tree; otherwise the focused subtree if it is
    /// pending, the oldest pending one, then more, oldest first, while
    /// `budget` has time left (one clock read per check). Returns each
    /// built subtree with its root.
    fn build_pending(
        &self,
        full: bool,
        focus: Option<ElementId>,
        budget: WorkBudget<'_>,
        pending: &mut Vec<A11ySubtree>,
        nodes: &mut Vec<(NodeId, Node)>,
    ) -> SmallVec<[(A11ySubtree, Option<NodeId>); 4]> {
        let mut built = SmallVec::new();
        if full {
            self.a11y_targets.lock().clear();
            for key in pending.drain(..) {
                built.push((key, self.build_subtree(key, nodes)));
            }
            return built;
        }
        let focused = focus.and_then(|id| self.accessibility_subtree_of(id));
        if let Some(at) = focused.and_then(|key| pending.iter().position(|held| *held == key)) {
            let key = pending.remove(at);
            built.push((key, self.build_subtree(key, nodes)));
        }
        if !pending.is_empty() {
            let key = pending.remove(0);
            built.push((key, self.build_subtree(key, nodes)));
        }
        while !pending.is_empty() && !budget.remaining().is_zero() {
            let key = pending.remove(0);
            built.push((key, self.build_subtree(key, nodes)));
        }
        built
    }

    /// Build subtree `key` into `nodes`: its old action targets go, its new
    /// ones come in, and its root comes back.
    fn build_subtree(&self, key: A11ySubtree, nodes: &mut Vec<(NodeId, Node)>) -> Option<NodeId> {
        let mut targets = self.a11y_targets.lock();
        targets.retain(|_, (owner, _)| *owner != key);
        self.collect_subtree(key, nodes, &mut targets)
    }

    /// The subtree that holds element `id`: the one its node was last built
    /// in, else its place in the reconciled tree (the host's user slot, or
    /// an overlay entry's content slot).
    fn accessibility_subtree_of(&self, id: ElementId) -> Option<A11ySubtree> {
        let held = self
            .a11y_targets
            .lock()
            .get(&accessibility::node_id_for_element(id).0)
            .map(|&(key, _)| key);
        if held.is_some() {
            return held;
        }
        let path = self.path_for_id(id)?;
        if path.first() == Some(&OverlayHostElement::USER_VIEW) {
            return Some(A11ySubtree::UserView);
        }
        let content_idx = *path.get(1)?;
        let layer = Self::overlay_layer_static(&self.reconciler)?;
        layer
            .entries()
            .iter()
            .find(|entry| layer.content_idx_for(entry.id) == Some(content_idx))
            .map(|entry| A11ySubtree::Overlay(entry.id))
    }

    /// The action target of node `raw_node`, as the build that projected
    /// the node recorded it.
    fn accessibility_target(&self, raw_node: u64) -> Option<AccessibilityTarget> {
        self.a11y_targets
            .lock()
            .get(&raw_node)
            .map(|&(_, target)| target)
    }

    /// Drain queued live-region announcements into `nodes`, as virtual
    /// nodes parented under the root.
    fn drain_announcements(
        &self,
        nodes: &mut Vec<(NodeId, Node)>,
        root_children: &mut Vec<NodeId>,
    ) {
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
    }

    /// The update's focus: the focused element's node when `emitted` says
    /// AccessKit holds it after the update, else the window root.
    fn accessibility_focus(&self, emitted: impl Fn(NodeId) -> bool) -> NodeId {
        // The unified focus chain covers user view + modal subtrees;
        // `interaction_state.focused()` is authoritative — but the focus id
        // may only reference a node that was actually emitted:
        // accesskit_consumer validates every update and PANICS on a focus id
        // missing from the node list (audit C-042). kui legally permits
        // Focusable-without-Accessible (and projections missing
        // `.element_id`), so a dangling focus clamps to the window root —
        // a degraded announcement instead of an AT-only main-thread crash.
        // The warn keeps the underlying authoring gap visible.
        match self
            .interaction_state
            .focused()
            .map(accessibility::node_id_for_element)
        {
            Some(id) if emitted(id) => id,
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
        }
    }

    /// The window's scale: AccessKit's root converts logical points to
    /// physical pixels with it.
    fn accessibility_scale_factor(&self) -> f64 {
        self.environment
            .get::<crate::responsive::ViewportMetrics>()
            .map_or(1.0, |metrics| f64::from(metrics.scale_factor))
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
        let mapped = self.accessibility_target(raw_node);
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
        targets: &mut SubtreeTargets<'_>,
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

/// The window's children in the tree's order, and the record of what
/// AccessKit holds after this update (FW1'): a subtree built now by its new
/// root, one AccessKit holds by the root it holds, and one AccessKit never
/// received is left out until it is built. A child that AccessKit does not
/// hold and the update does not carry makes `accesskit_consumer` panic.
fn merge_roots(
    current: &[A11ySubtree],
    built: &[(A11ySubtree, Option<NodeId>)],
    sent: &mut Vec<SentSubtree>,
) -> Vec<NodeId> {
    let mut now_held: SmallVec<[SentSubtree; 4]> = SmallVec::new();
    let mut roots = Vec::with_capacity(current.len());
    for &key in current {
        let root = built
            .iter()
            .find(|(built_key, _)| *built_key == key)
            .map(|&(_, root)| root)
            .or_else(|| {
                sent.iter()
                    .find(|held| held.key == key)
                    .map(|held| held.root)
            });
        // `None`: never sent, and not built now.
        let Some(root) = root else {
            continue;
        };
        roots.extend(root);
        now_held.push(SentSubtree { key, root });
    }
    debug_assert!(
        roots
            .iter()
            .enumerate()
            .all(|(at, id)| !roots[..at].contains(id)),
        "two accessibility subtrees share a root: {roots:?}"
    );
    sent.clear();
    sent.extend(now_held);
    roots
}

/// Whether `accessibility_update` must rebuild + emit the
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
