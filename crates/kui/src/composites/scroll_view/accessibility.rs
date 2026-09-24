//! `Accessible` impl for [`ScrollViewElement`] (audit C-030).
//!
//! Publishes the viewport as a `ScrollView` node with its scroll extents
//! and advertises per-axis scroll actions plus `SetScrollOffset`, and
//! services those actions through the same clamped offset pipeline the
//! wheel path uses — never a forked one.

use crate::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    RolePayload,
};
use crate::component::{Accessible, EventOutcome};

use super::element::ScrollViewElement;
use super::offset::ScrollOffset;

/// Fraction of the viewport an AT scroll action pages by. Matches the
/// platform convention of "almost one page" so consecutive pages overlap
/// enough to keep reading context.
const PAGE_FRACTION: f32 = 0.8;

impl Accessible for ScrollViewElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        let (max_x, max_y) = self.max_scroll();
        let mut node = AccessibilityNode::new(AccessibilityRole::ScrollView).element_id(self.id);
        node = node.payload(RolePayload::ScrollView {
            x: self.scroll_offset.x,
            y: self.scroll_offset.y,
            max_x,
            max_y,
        });
        // Advertise per scrollable AXIS, not per current position — the
        // a11y tree is not re-emitted on every scroll frame, so
        // position-conditional actions would go stale. Edge requests
        // no-op in the handler instead.
        if max_y > 0.0 {
            node = node
                .action(AccessibilityAction::ScrollUp)
                .action(AccessibilityAction::ScrollDown);
        }
        if max_x > 0.0 {
            node = node
                .action(AccessibilityAction::ScrollLeft)
                .action(AccessibilityAction::ScrollRight);
        }
        if max_x > 0.0 || max_y > 0.0 {
            node = node.action(AccessibilityAction::SetScrollOffset);
        }
        Some(node)
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        let page_x = self.viewport_size.width * PAGE_FRACTION;
        let page_y = self.viewport_size.height * PAGE_FRACTION;
        let current = self.scroll_offset;
        let target = match request {
            AccessibilityActionRequest::ScrollUp => {
                ScrollOffset::new(current.x, current.y - page_y)
            }
            AccessibilityActionRequest::ScrollDown => {
                ScrollOffset::new(current.x, current.y + page_y)
            }
            AccessibilityActionRequest::ScrollLeft => {
                ScrollOffset::new(current.x - page_x, current.y)
            }
            AccessibilityActionRequest::ScrollRight => {
                ScrollOffset::new(current.x + page_x, current.y)
            }
            AccessibilityActionRequest::SetScrollOffset { x, y } => ScrollOffset::new(*x, *y),
            _ => return EventOutcome::ignored(),
        };
        // Same pipeline as programmatic scrolling: `set_scroll_offset`
        // cancels momentum and clamps to the content extents.
        let previous_render = self.render_scroll_offset;
        self.set_scroll_offset(target);
        if self.scroll_offset == current {
            // Already at the edge — nothing moved, report unhandled so
            // the adapter can surface "can't scroll further".
            return EventOutcome::ignored();
        }
        self.refresh_child_bounds_after_scroll();
        // Mirror the wheel path's invalidation (paint + hit-test: bounds
        // moved under a stationary pointer) and additionally refresh the
        // a11y tree — the AT that initiated the scroll needs the new
        // offsets and node bounds.
        self.translated_content_outcome(crate::layout::Point::new(
            previous_render.x - self.render_scroll_offset.x,
            previous_render.y - self.render_scroll_offset.y,
        ))
        .with_invalidation(crate::component::EventInvalidation::ACCESSIBILITY)
    }
}
