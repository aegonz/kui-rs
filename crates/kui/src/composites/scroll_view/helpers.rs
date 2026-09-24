//! Free helpers shared by sibling files in the `scroll_view` module.

#[cfg(test)]
use crate::layout::{Axis, Rect};

use super::config::{ScrollDirection, ScrollWheelBehavior, ScrollbarVisibility};
use super::element::ScrollViewElement;
use super::scrollbar::{ScrollbarAxisMetrics, axis_metrics_from_absolute};

impl ScrollViewElement {
    pub(super) fn current_scrollbar_metrics(&self) -> (ScrollbarAxisMetrics, ScrollbarAxisMetrics) {
        (
            axis_metrics_from_absolute(
                self.last_layout_bounded_width,
                self.scroll_offset.x,
                self.viewport_size.width,
                self.content_size.width,
            ),
            axis_metrics_from_absolute(
                self.last_layout_bounded_height,
                self.scroll_offset.y,
                self.viewport_size.height,
                self.content_size.height,
            ),
        )
    }

    pub(super) fn sync_scrollbar_metrics(&self) {
        let (horizontal, vertical) = self.current_scrollbar_metrics();
        let mut shared = self.shared.lock();
        shared.horizontal = horizontal;
        shared.vertical = vertical;
    }
}

pub(super) fn can_scroll_x(element: &ScrollViewElement) -> bool {
    element.content_size.width > element.viewport_size.width + 0.5
}

pub(super) fn can_scroll_y(element: &ScrollViewElement) -> bool {
    element.content_size.height > element.viewport_size.height + 0.5
}

pub(super) fn vertical_scrollbar_visible(element: &ScrollViewElement) -> bool {
    if !matches!(
        element.direction,
        ScrollDirection::Vertical | ScrollDirection::Both
    ) {
        return false;
    }
    if element.scrollbar_visibility == ScrollbarVisibility::Hidden {
        return false;
    }
    element.scrollbar_visibility == ScrollbarVisibility::Always || can_scroll_y(element)
}

pub(super) fn horizontal_scrollbar_visible(element: &ScrollViewElement) -> bool {
    if !matches!(
        element.direction,
        ScrollDirection::Horizontal | ScrollDirection::Both
    ) {
        return false;
    }
    if element.scrollbar_visibility == ScrollbarVisibility::Hidden {
        return false;
    }
    element.scrollbar_visibility == ScrollbarVisibility::Always || can_scroll_x(element)
}

pub(super) fn scroll_delta_for_direction(
    element: &ScrollViewElement,
    dx: f32,
    dy: f32,
) -> (f32, f32) {
    // Noise rejection lives in `PreciseDeltaBank` on the element (audit
    // C-076): callers hand this function already-banked deltas, so a
    // second per-event threshold here would re-drop legitimate motion.

    match element.direction {
        ScrollDirection::Horizontal => {
            let x = if dx != 0.0 {
                dx
            } else if element.wheel_behavior == ScrollWheelBehavior::CrossAxisFallback {
                dy
            } else {
                0.0
            };
            (x, 0.0)
        }
        ScrollDirection::Vertical => {
            let y = if dy != 0.0 {
                dy
            } else if element.wheel_behavior == ScrollWheelBehavior::CrossAxisFallback {
                dx
            } else {
                0.0
            };
            (0.0, y)
        }
        ScrollDirection::Both => (dx, dy),
    }
}

#[cfg(test)]
pub(super) fn compute_thumb_bounds(
    track: Rect,
    axis: Axis,
    metrics: ScrollbarAxisMetrics,
    thickness: f32,
    min_thumb_length: f32,
) -> Option<Rect> {
    if !metrics.can_scroll() {
        return None;
    }
    // Metrics are finite and clamped before reaching this viewport-local f32
    // geometry helper.
    let visible_fraction = metrics.visible_fraction() as f32;
    let position_fraction = metrics.position_fraction() as f32;
    match axis {
        Axis::Vertical => {
            let thumb_height = (track.height() * visible_fraction).max(min_thumb_length);
            let thumb_y = track.top() + position_fraction * (track.height() - thumb_height);
            Some(Rect::from_xywh(
                track.right() - thickness,
                thumb_y,
                thickness,
                thumb_height,
            ))
        }
        Axis::Horizontal => {
            let thumb_width = (track.width() * visible_fraction).max(min_thumb_length);
            let thumb_x = track.left() + position_fraction * (track.width() - thumb_width);
            Some(Rect::from_xywh(
                thumb_x,
                track.bottom() - thickness,
                thumb_width,
                thickness,
            ))
        }
    }
}
