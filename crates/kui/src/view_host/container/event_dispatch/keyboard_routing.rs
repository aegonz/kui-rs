//! Focused-element keyboard delivery, modal escape, and tab traversal.

use smallvec::SmallVec;

use super::super::{
    EventOutcome, FocusDirection, FocusDomain, FocusReason, InputEvent, Key, KeyboardEvent,
    NamedKey, Point, ViewContainer,
};

/// Inline capacity for the per-keystroke focus-path copy. Matches the pointer
/// hot path's hover-path scratch: a focus path shallower than this routes a key
/// to its element without heap-allocating. Mirrors `event_path::PATH_INLINE`.
const PATH_INLINE: usize = 16;

impl ViewContainer {
    /// Route keyboard events to the focused element using three-phase dispatch.
    ///
    /// Keyboard events are NOT broadcast to all elements. They use the focus path
    /// (instead of hit-test path) but still follow the three-phase model:
    /// capture → target → bubble.
    ///
    /// This allows parent elements to intercept keyboard events during capture
    /// (e.g., for keyboard shortcuts) or react during bubble (e.g., form validation).
    /// If the event is a non-repeat Esc press, consult exactly the topmost
    /// active overlay. Its z-order and explicit `dismiss_on_escape` policy are
    /// authoritative across every barrier type.
    pub(super) fn handle_overlay_escape(&mut self, event: &InputEvent) -> bool {
        if !Self::is_escape_press(event) {
            return false;
        }
        let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler) else {
            return false;
        };

        layer.request_dismiss_topmost_escape().is_some()
    }

    pub(super) fn request_non_blocking_overlay_dismiss_for_pointer(&mut self, event: &InputEvent) {
        // A reconcile-before-layout topology has neither authoritative content
        // bounds nor authoritative kind anchors. Its positional safe miss must
        // not be reinterpreted as an outside press by light-dismiss routing.
        if !self.authoritative_spatial_geometry_is_available() {
            return;
        }
        let InputEvent::MouseButton {
            pressed: true,
            x,
            y,
            ..
        } = event
        else {
            return;
        };
        let point = Point::new(*x, *y);
        if let Some(layer) = Self::overlay_layer_mut_static(&mut self.reconciler)
            && !layer
                .request_dismiss_non_blocking_chain_at(point)
                .is_empty()
        {
            self.request_redraw();
        }
    }

    /// Keys a focused text input owns for editing: caret navigation, deletion,
    /// and plain text entry.
    ///
    /// Deliberately excludes `Tab` (traversal owns it — see
    /// `handle_tab_traversal`), `Escape` (dismiss/clear, handled earlier), and
    /// `Enter` (submit semantics belong to the form, not the field). Any
    /// modifier other than Shift means a shortcut, not editing — `Cmd+A` /
    /// `Cmd+C` reach the field through the *command* path as
    /// `CommandScope::Focused` bindings, which must keep working.
    pub(super) fn is_text_editing_key(event: &InputEvent) -> bool {
        let InputEvent::Keyboard {
            event: KeyboardEvent::Pressed { key, modifiers, .. },
            ..
        } = event
        else {
            return false;
        };
        if modifiers.control || modifiers.alt || modifiers.super_key {
            return false;
        }
        match key {
            Key::Named(
                NamedKey::ArrowLeft
                | NamedKey::ArrowRight
                | NamedKey::ArrowUp
                | NamedKey::ArrowDown
                | NamedKey::Home
                | NamedKey::End
                | NamedKey::Backspace
                | NamedKey::Delete
                | NamedKey::Space,
            ) => true,
            Key::Character(_) => true,
            Key::Named(_) | Key::Unidentified => false,
        }
    }

    pub(super) fn is_escape_press(event: &InputEvent) -> bool {
        matches!(
            event,
            InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::Escape),
                    repeat: false,
                    ..
                },
                ..
            }
        )
    }

    pub(super) fn handle_tab_traversal(&mut self, event: &InputEvent) -> bool {
        let Some(direction) = Self::tab_direction(event) else {
            return false;
        };

        // Collect the focus chain at use time (audit G8): the per-layout
        // eager collection is gone, so Tab traversal refreshes the chain
        // here — one O(tree) walk per user keypress instead of one per
        // frame, and the order is always exact for the CURRENT tree
        // (the cached order could be a frame stale before).
        self.refresh_focus_chain_cache();

        // Nothing to traverse: fall through rather than swallow the key. A
        // consumed-but-inert Tab is indistinguishable from a handled one and
        // forecloses every legitimate consumer of Tab (a rich-text or code
        // editor that indents). Also leaves `pending_focus_restore` intact —
        // no navigation happened, so there is nothing to cancel.
        if self.focus_manager.tab_order(FocusDomain::Main).is_empty() {
            return false;
        }

        let current = self.focus_manager.focused().cloned();
        let Some(target) =
            self.focus_manager
                .next_tab_target(FocusDomain::Main, current.as_ref(), direction)
        else {
            return false;
        };

        // Focus is actually moving, so a pending restore is now stale: the user
        // navigated away deliberately.
        self.pending_focus_restore = None;
        self.focus_main_target(target.element_id, target.path, FocusReason::Keyboard);
        true
    }

    pub(super) fn tab_direction(event: &InputEvent) -> Option<FocusDirection> {
        let InputEvent::Keyboard {
            event:
                KeyboardEvent::Pressed {
                    key,
                    modifiers,
                    repeat,
                    ..
                },
            ..
        } = event
        else {
            return None;
        };

        if *repeat || *key != Key::Named(NamedKey::Tab) {
            return None;
        }

        Some(if modifiers.shift {
            FocusDirection::Backward
        } else {
            FocusDirection::Forward
        })
    }

    pub(in crate::view_host::container) fn route_keyboard_to_focused(
        &mut self,
        event: &InputEvent,
    ) -> EventOutcome {
        // Copy the focus path into inline scratch to release the borrow on
        // `self.cached_focus_path` without a per-keystroke heap allocation
        // (mirrors the pointer hot path's `SmallVec` hover-path copy).
        let focus_path: SmallVec<[usize; PATH_INLINE]> = match self.cached_focus_path.as_deref() {
            Some(path) => SmallVec::from_slice(path),
            None => {
                self.refresh_focus_path_after_layout();
                match self.cached_focus_path.as_deref() {
                    Some(path) => SmallVec::from_slice(path),
                    None => return EventOutcome::ignored(),
                }
            }
        };

        // Get the focused element's ID for identity verification
        let Some(focused_id) = self.interaction_state.focused() else {
            // Inconsistent state - clear cached path
            self.clear_main_focus(FocusReason::Removed);
            return EventOutcome::ignored();
        };

        // Build the frozen path, verified against the focused id; `None`
        // means the focused element is gone (a stale path that merely
        // SHIFTED re-resolves to the element's true location inside
        // `build_event_path` — keyboard input must reach the focused
        // element, never whichever sibling slid into its old indices).
        let Some(event_path) = self.build_event_path(&focus_path, Some(focused_id)) else {
            self.clear_main_focus(FocusReason::Removed);
            return EventOutcome::ignored();
        };

        // If verification re-resolved a shifted path, heal the cache so
        // subsequent keystrokes skip the fresh tree walk.
        if event_path.target_indices() != focus_path.as_slice() {
            self.cached_focus_path = Some(event_path.target_indices().to_vec());
        }

        self.route_three_phase(event, &event_path)
    }

    /// Apply native default scrolling after the focused route left a scroll
    /// key unhandled. Nearest scroll ancestor wins; an ancestor pinned at its
    /// edge returns `Ignored`, allowing the same key to chain outward.
    pub(in crate::view_host::container) fn route_unhandled_scroll_key(
        &mut self,
        input: &InputEvent,
    ) -> EventOutcome {
        let dirty_registry = self.dirty_registry.clone();
        let InputEvent::Keyboard { event, timestamp } = input else {
            return EventOutcome::ignored();
        };
        if !matches!(
            event,
            KeyboardEvent::Pressed {
                key: Key::Named(
                    NamedKey::ArrowUp
                        | NamedKey::ArrowDown
                        | NamedKey::ArrowLeft
                        | NamedKey::ArrowRight
                        | NamedKey::PageUp
                        | NamedKey::PageDown
                        | NamedKey::Home
                        | NamedKey::End
                ),
                ..
            }
        ) {
            return EventOutcome::ignored();
        }

        // Focus determines keyboard ownership when present. Display-only
        // scrollers (notably data tables whose cells are not focusable) fall
        // back first to the hover path, then to the pointer-signal target at
        // the current cursor. The latter includes passive/empty scroll surfaces
        // that deliberately do not participate in hover hit testing.
        let mut path: Option<SmallVec<[usize; PATH_INLINE]>> = self
            .cached_focus_path
            .as_deref()
            .map(SmallVec::from_slice)
            .or_else(|| self.hover.path().map(SmallVec::from_slice));
        if path.is_none()
            && let Some(cursor) = self.interaction_state.cursor_position()
        {
            self.rebuild_spatial_index();
            path = self
                .hit_test_pointer_signal_target(Point::new(cursor.x, cursor.y))
                .and_then(|(id, candidate)| self.resolve_latched_target_path(id, &candidate));
        }
        let Some(path) = path else {
            return EventOutcome::ignored();
        };
        for depth in (0..=path.len()).rev() {
            let prefix = &path[..depth];
            let Some((element, bounds)) = self.element_at_path_mut(prefix) else {
                continue;
            };
            let result = element.on_scroll_key(event, timestamp.instant, bounds);
            let invalidate_captures =
                super::route_source_invalidation(element, &result, &dirty_registry);
            self.invalidate_event_boundaries(invalidate_captures, prefix);
            if result.is_handled() {
                return result;
            }
        }
        EventOutcome::ignored()
    }
}
