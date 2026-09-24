//! `Accessible` capability trait — split off from [`Element`].
//!
//! Accessibility metadata is opt-in. Most elements emit no accessibility
//! node (the framework derives structure from interactive elements that
//! return `Some(AccessibilityNode)`), so the methods do not belong on the
//! [`Element`](super::Element) trait surface.
//!
//! Elements that publish accessibility metadata implement `Accessible` and
//! return `Some(self)` from
//! [`Element::as_accessible`](super::Element::as_accessible) /
//! [`Element::as_accessible_mut`](super::Element::as_accessible_mut).
//!
//! The framework keeps calling `element.accessibility()`,
//! `element.accessibility_virtual_children()`, and
//! `element.is_semantic_boundary()` on `dyn AnyElement`; those methods
//! delegate through the projection so call sites stay unchanged.

use crate::accessibility::{AccessibilityActionRequest, AccessibilityNode};
use crate::component::traits::EventOutcome;
use crate::layout::Rect;

/// Accessibility metadata surface for an element.
///
/// Implement this trait on elements that expose semantic structure to
/// assistive technologies — buttons, text fields, lists, sliders, etc.
pub trait Accessible: Send + 'static {
    /// Return accessibility metadata for this element.
    #[inline]
    fn accessibility(&self) -> Option<AccessibilityNode> {
        None
    }

    /// Return virtual accessibility-only children that are not separate
    /// elements. Useful for grouping when a single element exposes
    /// multiple semantic targets.
    ///
    /// `bounds` is the element's most recently laid-out absolute bounds,
    /// so implementers that publish per-child geometry (menu rows, list
    /// rows, etc.) can derive each virtual child's absolute bounds.
    /// Implementers that don't need geometry can ignore the parameter.
    #[inline]
    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        let _ = bounds;
        Vec::new()
    }

    /// Returns true when this element should hide descendants from semantic
    /// traversals such as hit testing, focus collection, and accessibility.
    ///
    /// Lifecycle, dirty propagation, layout, and rendering still traverse
    /// children normally. Use this for controls whose children are visual
    /// content rather than independently interactive subcontrols.
    #[inline]
    fn is_semantic_boundary(&self) -> bool {
        false
    }

    /// Returns true when the child at `index` should be omitted from the
    /// accessibility tree while remaining fully live for layout, hit
    /// testing, focus, and events.
    ///
    /// Softer than [`Self::is_semantic_boundary`]: a boundary hides ALL
    /// descendants from every semantic traversal, while this prunes one
    /// child subtree from the accessibility projection only. Composites
    /// whose accessible node carries an explicit name use it to suppress
    /// the visual text that duplicates that name (audit C-039: static text
    /// projects automatically, so a labeled control with a visible text
    /// child would otherwise be announced twice — peers merge the label
    /// run into the control the same way).
    #[inline]
    fn accessibility_child_hidden(&self, index: usize) -> bool {
        let _ = index;
        false
    }

    /// Perform an assistive-technology action on this element
    /// (audit C-029/C-030/C-041).
    ///
    /// The container resolves the AccessKit `ActionRequest` to this
    /// element (including virtual-child targets, which arrive as
    /// [`AccessibilityActionRequest::ActivateVirtualChild`] with the
    /// child's emission index) and delivers it here. Implementations MUST
    /// reuse the element's normal mutation paths — the same binding
    /// writes, change callbacks, clamping, and input validation that
    /// pointer and keyboard input run — so AT-driven changes are
    /// indistinguishable from user input.
    ///
    /// Return [`EventOutcome::ignored`] for unsupported or rejected
    /// requests; a handled outcome's invalidation flags are applied by the
    /// container exactly like an input event's.
    #[inline]
    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        let _ = request;
        EventOutcome::ignored()
    }
}
