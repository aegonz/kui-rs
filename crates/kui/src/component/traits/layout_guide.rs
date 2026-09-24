//! `LayoutGuide` capability trait — split off from [`Element`].
//!
//! Custom alignment-guide overrides are an opt-in capability used by
//! [`AlignmentGuideElement`](crate::component::layout::alignment_guide::AlignmentGuideElement)
//! and a small number of stack-positioning wrappers. Most elements never
//! override guides, so the methods do not belong on the [`Element`](super::Element)
//! trait surface.
//!
//! Elements that publish custom guides implement `LayoutGuide` directly and
//! return `Some(self)` from [`Element::as_layout_guide`](super::Element::as_layout_guide)
//! / [`Element::as_layout_guide_mut`](super::Element::as_layout_guide_mut).
//!
//! The framework keeps calling `element.horizontal_guide_override(..)` /
//! `element.vertical_guide_override(..)` on `dyn AnyElement`; those methods
//! delegate through the projection so call sites stay unchanged.

use crate::layout::{GuideValue, HorizontalAlignment, VerticalAlignment};

/// Custom alignment-guide overrides for an element.
///
/// Implement this trait on elements that need to participate in alignment-guide
/// resolution beyond the default behavior (deriving guides from bounds + the
/// requested alignment). Elements that do not implement `LayoutGuide` behave as
/// if both methods returned `None`.
pub trait LayoutGuide: Send + 'static {
    /// Get a custom horizontal alignment guide override for the requested
    /// alignment, or `None` to use the default.
    #[inline]
    fn horizontal_guide_override(&self, _alignment: HorizontalAlignment) -> Option<GuideValue> {
        None
    }

    /// Get a custom vertical alignment guide override for the requested
    /// alignment, or `None` to use the default.
    #[inline]
    fn vertical_guide_override(&self, _alignment: VerticalAlignment) -> Option<GuideValue> {
        None
    }
}
