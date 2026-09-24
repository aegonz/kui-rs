//! Scroll-offset clamping, max-range, and post-mutation bookkeeping.
//!
//! Pure-ish offset math: clamp to valid range, compute the max scroll
//! extent, refresh the cached content bounds after a scroll, and pulse
//! the scrollbar fade-in animator when a scroll happens.

use std::time::Instant;

use crate::animation::{AnimationChannel, AnimationSpec};
use crate::layout::Rect;

use super::SCROLLBAR_FADE_IN;
use super::ScrollOffset;
use super::config::ScrollbarVisibility;
use super::element::ScrollViewElement;

impl ScrollViewElement {
    pub(super) fn refresh_render_scroll_offset(&mut self) {
        self.render_scroll_offset = ScrollOffset {
            x: if self.last_layout_bounded_width {
                self.scroll_offset.x
            } else {
                0.0
            },
            y: if self.last_layout_bounded_height {
                self.scroll_offset.y
            } else {
                0.0
            },
        };
    }

    /// Clamp scroll offset to valid range.
    pub(super) fn clamp_scroll_offset(&mut self) {
        self.scroll_offset = self.clamp_scroll_candidate(self.scroll_offset);
    }

    /// Clamp a proposed offset only on axes whose latest layout is
    /// authoritative.
    pub(super) fn clamp_scroll_candidate(&self, mut candidate: ScrollOffset) -> ScrollOffset {
        let max_x = (self.content_size.width - self.viewport_size.width).max(0.0);
        let max_y = (self.content_size.height - self.viewport_size.height).max(0.0);

        if self.last_layout_bounded_width {
            candidate.x = candidate.x.clamp(0.0, max_x);
        }
        if self.last_layout_bounded_height {
            candidate.y = candidate.y.clamp(0.0, max_y);
        }
        candidate
    }

    pub(super) fn max_scroll(&self) -> (f32, f32) {
        (
            (self.content_size.width - self.viewport_size.width).max(0.0),
            (self.content_size.height - self.viewport_size.height).max(0.0),
        )
    }

    /// Mark the scrollbars as freshly active. Pulses opacity to 1.0
    /// and moves the idle deadline forward, re-aiming the one idle-fade
    /// registration instead of replacing it.
    /// Honors the cached [`AnimationPolicy`] — disabled policy snaps.
    pub(super) fn note_scroll_change(&mut self, now: Instant) {
        if matches!(
            self.scrollbar_visibility,
            ScrollbarVisibility::Hidden | ScrollbarVisibility::Always
        ) {
            return;
        }
        // Any scroll re-pulses the bar to 1.0 and moves the idle deadline.
        // One registration follows the whole burst: re-aim it (it may have
        // fired and paused) instead of registering one per event.
        let deadline = now + super::SCROLLBAR_IDLE_DELAY;
        {
            let mut shared = self.shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = Some(deadline);
        }
        if let Some(handle) = &self.scrollbar_idle_handle {
            handle.resume_at(deadline);
        } else {
            self.scrollbar_idle_handle = self.arm_scrollbar_idle_fade(deadline);
        }
        let target = *self.scrollbar_opacity.target();
        if (target - 1.0).abs() > f32::EPSILON {
            self.scrollbar_opacity.set_target(
                1.0,
                AnimationSpec::ease_out(SCROLLBAR_FADE_IN)
                    .resolve(self.current_animation_policy, AnimationChannel::Opacity),
            );
        }
    }

    /// Refresh `cached_child_bounds[0]` (content) after `scroll_offset`
    /// changes mid-event. Layout doesn't re-run before the next
    /// hit-test, so the cached rect must stay in sync.
    pub(super) fn refresh_child_bounds_after_scroll(&mut self) {
        self.refresh_render_scroll_offset();
        self.cached_child_bounds[0] = Rect::from_xywh(
            -self.render_scroll_offset.x,
            -self.render_scroll_offset.y,
            self.content_size.width,
            self.content_size.height,
        );
        self.sync_scrollbar_metrics();
    }
}
