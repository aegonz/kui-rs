//! What each [`Overflow`] gives a tile's content.

use kui_core::layout::{Constraints, Size};

use crate::tiles::Overflow;

/// The constraints `overflow` gives content whose box is `size` points:
/// exactly the box under `Fit`, and within it under `Clip` (a bounded
/// maximum, so text ellipsizes and flex shares it; the frame's clip row
/// cuts the rest). A scrolling tile's content is under a `Scroll` measured
/// in exactly the box, whose port lets the content grow along its axes.
#[must_use]
pub(crate) fn content_constraints(overflow: Overflow, size: Size) -> Constraints {
    match overflow {
        Overflow::Fit | Overflow::Scroll(_) => Constraints::tight(size),
        Overflow::Clip => Constraints::loose(size),
    }
}

#[cfg(test)]
mod tests {
    use kui_widgets::ScrollAxes;

    use super::*;

    #[test]
    fn fit_is_the_box_and_clip_is_within_it() {
        let size = Size::new(120.0, 80.0);
        assert_eq!(
            content_constraints(Overflow::Fit, size),
            Constraints::tight(size)
        );
        let clip = content_constraints(Overflow::Clip, size);
        assert_eq!((clip.min, clip.max), (Size::ZERO, size));
        let scroll = content_constraints(Overflow::Scroll(ScrollAxes::Vertical), size);
        assert_eq!(scroll, Constraints::tight(size));
    }
}
