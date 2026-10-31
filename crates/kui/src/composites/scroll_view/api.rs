//! Public scroll API on [`ScrollViewElement`].
//!
//! Programmatic scrolling (`scroll_to*` family, animated variants),
//! and sizing accessors (`content_size`, `viewport_size`). Framework-internal
//! tests also use the crate-private scrollbar diagnostics in this module.

use crate::animation::{AnimationChannel, AnimationSpec, AnimationSpecError};
#[cfg(test)]
use crate::layout::{Axis, Rect};
use crate::layout::{Point, Size};

use super::activity::ScrollActivity;
use super::element::ScrollViewElement;
#[cfg(test)]
use super::helpers::{compute_thumb_bounds, vertical_scrollbar_visible};
use super::offset::ScrollOffset;
#[cfg(test)]
use super::style::ScrollbarStyle;

impl ScrollViewElement {
    /// Get the current scroll offset.
    #[inline]
    pub fn scroll_offset(&self) -> ScrollOffset {
        self.scroll_offset
    }

    /// Set the scroll offset programmatically. Cancels any in-flight
    /// momentum so external callers stay in control.
    ///
    /// This moves the content's bounds without a layout pass and schedules
    /// nothing itself. The event handler that calls it reports the move in
    /// its outcome with a hit-test invalidation beside the repaint, as in
    /// `EventOutcome::redraw().or(EventOutcome::hit_test())`, so that hover,
    /// hit testing and a popup or tooltip anchored inside the content follow
    /// the content on the next frame. An outcome that only repaints leaves
    /// them where the content was.
    pub fn set_scroll_offset(&mut self, offset: ScrollOffset) {
        self.set_activity(ScrollActivity::Idle);
        self.scroll_offset = offset;
        self.clamp_scroll_offset();
        self.refresh_child_bounds_after_scroll();
    }

    /// Scroll to make a specific position visible.
    ///
    /// The caller reports the move as for [`Self::set_scroll_offset`].
    pub fn scroll_to(&mut self, position: crate::layout::Point) {
        self.set_activity(ScrollActivity::Idle);

        if position.x < self.scroll_offset.x {
            self.scroll_offset.x = position.x;
        } else if position.x > self.scroll_offset.x + self.viewport_size.width {
            self.scroll_offset.x = position.x - self.viewport_size.width;
        }

        if position.y < self.scroll_offset.y {
            self.scroll_offset.y = position.y;
        } else if position.y > self.scroll_offset.y + self.viewport_size.height {
            self.scroll_offset.y = position.y - self.viewport_size.height;
        }

        self.clamp_scroll_offset();
        self.refresh_child_bounds_after_scroll();
    }

    /// Scroll to the top.
    ///
    /// The caller reports the move as for [`Self::set_scroll_offset`].
    pub fn scroll_to_top(&mut self) {
        self.set_activity(ScrollActivity::Idle);
        self.scroll_offset.y = 0.0;
        self.refresh_child_bounds_after_scroll();
    }

    /// Scroll to the bottom.
    ///
    /// The caller reports the move as for [`Self::set_scroll_offset`].
    pub fn scroll_to_bottom(&mut self) {
        self.set_activity(ScrollActivity::Idle);
        self.scroll_offset.y = (self.content_size.height - self.viewport_size.height).max(0.0);
        self.refresh_child_bounds_after_scroll();
    }

    /// Animate the scroll offset to `offset` over `animation`.
    ///
    /// # Errors
    ///
    /// Returns [`AnimationSpecError::InfiniteAnimationNotAllowed`] for an
    /// animation that cannot settle.
    pub fn set_scroll_offset_animated(
        &mut self,
        offset: ScrollOffset,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        let now = self.last_frame_time;
        let target = self.clamp_scroll_candidate(offset);
        let Some(animation) =
            animation.resolve_finite(self.current_animation_policy, AnimationChannel::Motion)?
        else {
            self.set_scroll_offset(target);
            self.note_scroll_change(now);
            return Ok(());
        };
        self.momentum
            .animate_to(target, self.scroll_offset, animation);
        if self.momentum.is_active() && !matches!(self.activity, ScrollActivity::Ballistic) {
            self.set_activity(ScrollActivity::Ballistic);
        }
        self.refresh_momentum_ticker();
        self.note_scroll_change(now);
        Ok(())
    }

    /// Animate the scroll offset so `position` becomes visible.
    ///
    /// # Errors
    ///
    /// Returns the same finite-animation error as
    /// [`Self::set_scroll_offset_animated`].
    pub fn scroll_to_animated(
        &mut self,
        position: Point,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        let mut target = self.scroll_offset;
        if position.x < target.x {
            target.x = position.x;
        } else if position.x > target.x + self.viewport_size.width {
            target.x = position.x - self.viewport_size.width;
        }
        if position.y < target.y {
            target.y = position.y;
        } else if position.y > target.y + self.viewport_size.height {
            target.y = position.y - self.viewport_size.height;
        }
        self.set_scroll_offset_animated(target, animation)
    }

    /// Animate scroll to the top.
    ///
    /// # Errors
    ///
    /// Returns the same finite-animation error as
    /// [`Self::set_scroll_offset_animated`].
    pub fn scroll_to_top_animated(
        &mut self,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        self.set_scroll_offset_animated(ScrollOffset::new(self.scroll_offset.x, 0.0), animation)
    }

    /// Animate scroll to the bottom.
    ///
    /// # Errors
    ///
    /// Returns the same finite-animation error as
    /// [`Self::set_scroll_offset_animated`].
    pub fn scroll_to_bottom_animated(
        &mut self,
        animation: AnimationSpec,
    ) -> Result<(), AnimationSpecError> {
        let max_y = (self.content_size.height - self.viewport_size.height).max(0.0);
        self.set_scroll_offset_animated(ScrollOffset::new(self.scroll_offset.x, max_y), animation)
    }

    /// Get the content size.
    #[inline]
    pub fn content_size(&self) -> Size {
        self.content_size
    }

    /// Get the viewport size.
    #[inline]
    pub fn viewport_size(&self) -> Size {
        self.viewport_size
    }

    /// Whether kinetic momentum decay (or its OS-inertia guard window) is
    /// currently in flight.
    #[cfg(test)]
    #[inline]
    pub(crate) fn is_momentum_active(&self) -> bool {
        self.momentum.is_active()
    }

    /// Currently-dragged scrollbar axis, if any. Test/diagnostic
    /// accessor mirroring `shared.drag_axis`.
    #[cfg(test)]
    pub(crate) fn scrollbar_drag_axis(&self) -> Option<Axis> {
        self.shared.lock().drag_axis
    }

    /// Whether the pointer is currently inside a scrollbar's track.
    /// Test/diagnostic accessor.
    #[cfg(test)]
    pub(crate) fn scrollbar_hover(&self) -> bool {
        self.shared.lock().hover_axis.is_some()
    }

    /// Vertical thumb bounds in window coords, given the scroll view's
    /// window-coord bounds. Computed from live shared state. Test /
    /// diagnostic accessor.
    #[cfg(test)]
    pub(crate) fn vertical_thumb_bounds(&self, bounds: Rect) -> Option<Rect> {
        let track = self.vertical_track_bounds(bounds)?;
        let shared = self.shared.lock();
        compute_thumb_bounds(
            track,
            Axis::Vertical,
            shared.vertical,
            self.style.thickness,
            self.style.min_thumb_length,
        )
    }

    /// Vertical scrollbar hit-test hot-zone in window coords —
    /// matches the slot's `cached_child_bounds`, sized to
    /// `thickness_expanded` so the hover zone is stable across the
    /// strip animation. Test / diagnostic accessor.
    #[cfg(test)]
    pub(crate) fn vertical_track_bounds(&self, bounds: Rect) -> Option<Rect> {
        if !vertical_scrollbar_visible(self) {
            return None;
        }
        let thickness = self.style.thickness_expanded;
        Some(Rect::from_xywh(
            bounds.right() - thickness,
            bounds.top(),
            thickness,
            bounds.height(),
        ))
    }

    /// Currently-resolved scrollbar visual style. Test / diagnostic
    /// accessor.
    #[cfg(test)]
    pub(crate) fn scrollbar_style(&self) -> &ScrollbarStyle {
        &self.style
    }

    /// Slot index in `children` for the scrollbar element on `axis`.
    /// Test accessor.
    #[cfg(test)]
    pub(crate) fn scrollbar_slot(&self, axis: Axis) -> Option<usize> {
        match axis {
            Axis::Vertical => self.vertical_slot,
            Axis::Horizontal => self.horizontal_slot,
        }
    }
}
