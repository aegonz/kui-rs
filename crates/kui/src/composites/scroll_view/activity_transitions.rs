//! Scroll-activity state machine and per-frame momentum/drag drain.
//!
//! Houses the single source of truth for [`ScrollActivity`] transitions
//! ([`ScrollViewElement::set_activity`]), the per-layout momentum
//! sampler ([`Self::consume_momentum_updates`]), the per-layout
//! scrollbar-pending-action drain ([`Self::apply_pending_scrollbar_action`]),
//! the shared-state mirror writer ([`Self::sync_shared_state`]), and the
//! momentum-registration pause/resume pump
//! ([`Self::refresh_momentum_ticker`]).

use std::time::Instant;

use crate::frame::{Activity, ControlFlow, Lane};
use crate::layout::Axis;

use super::activity::ScrollActivity;
use super::element::ScrollViewElement;
use super::scrollbar::{ScrollbarPendingAction, absolute_offset_from_fraction};

impl ScrollViewElement {
    /// Transition the scroll activity to `new`. Single source of
    /// truth for transitions:
    ///
    /// * Leaving [`ScrollActivity::Ballistic`] cancels any in-flight
    ///   momentum (decay or programmatic tween). This is the hot path
    ///   for "user grabbed the thumb mid-inertia" — the press
    ///   triggers [`ScrollActivity::ScrollbarDrag`], which ends the
    ///   ballistic activity here.
    /// * Entering [`ScrollActivity::ScrollbarDrag`] mirrors the axis
    ///   into [`ScrollbarShared::drag_axis`] so the scrollbar element
    ///   paints the active thumb color.
    /// * Leaving [`ScrollActivity::ScrollbarDrag`] clears
    ///   `drag_axis` back to `None`.
    ///
    /// Idempotent: calling with the current activity is a no-op.
    pub(super) fn set_activity(&mut self, new: ScrollActivity) {
        if self.activity == new {
            return;
        }
        let was_ballistic = matches!(self.activity, ScrollActivity::Ballistic);
        if was_ballistic && !matches!(new, ScrollActivity::Ballistic) {
            self.momentum.cancel();
            self.refresh_momentum_ticker();
        }
        if self.activity.is_user_drag() && !new.is_user_drag() {
            self.shared.lock().drag_axis = None;
        }
        if let ScrollActivity::ScrollbarDrag { axis } = new {
            self.shared.lock().drag_axis = Some(axis);
        }
        self.activity = new;
    }

    /// Apply any pending offset writes from per-axis controllers and
    /// promote pending OS-inertia decay if its window has elapsed.
    /// Called at the top of `layout()` to promote pending decay and consume
    /// controller-pushed offsets.
    ///
    /// Gated on the current activity — while
    /// [`ScrollActivity::ScrollbarDrag`] is in effect, momentum writes
    /// are dropped so the user's drag input takes precedence. When
    /// momentum settles the activity falls back to
    /// [`ScrollActivity::Idle`] automatically.
    ///
    /// Returns `true` if the offset changed.
    pub(super) fn consume_momentum_updates(&mut self, now: Instant) -> bool {
        self.momentum.promote_pending_if_expired(now);
        if !self.activity.allows_momentum() {
            // Drain anything the listeners staged so we don't apply
            // stale writes once momentum re-engages.
            let _ = self.momentum.take_offset_updates();
            return false;
        }
        let pre = self.scroll_offset;
        let updates = self.momentum.take_offset_updates();
        if let Some(x) = updates.x {
            self.scroll_offset.x = x;
        }
        if let Some(y) = updates.y {
            self.scroll_offset.y = y;
        }
        if matches!(self.activity, ScrollActivity::Ballistic) && !self.momentum.is_active() {
            self.set_activity(ScrollActivity::Idle);
        }
        self.refresh_momentum_ticker();
        self.scroll_offset != pre
    }

    /// Apply any pending scrollbar action (begin/end drag, drag move,
    /// or track-click page step) that a scrollbar child recorded
    /// since the last layout.
    ///
    /// Called automatically at the top of every `layout()`; routed scrollbar
    /// input never drains this queue eagerly.
    pub(super) fn apply_pending_scrollbar_action(&mut self, now: Instant) {
        let actions = self.shared.lock().take_actions();
        if actions.is_empty() {
            return;
        }
        for action in actions {
            match action {
                ScrollbarPendingAction::BeginDrag { axis } => {
                    // Transition to drag — this cancels any in-flight
                    // momentum so the thumb grab beats inertia. No offset
                    // change yet; the drag handler's first on_move will
                    // emit a SetFraction once the cursor moves.
                    self.set_activity(ScrollActivity::ScrollbarDrag { axis });
                    self.note_scroll_change(now);
                }
                ScrollbarPendingAction::SetFraction { axis, fraction } => {
                    let (viewport_extent, content_extent) = match axis {
                        Axis::Vertical => (self.viewport_size.height, self.content_size.height),
                        Axis::Horizontal => (self.viewport_size.width, self.content_size.width),
                    };
                    let Some(offset) =
                        absolute_offset_from_fraction(fraction, viewport_extent, content_extent)
                    else {
                        continue;
                    };
                    // Defensive: a SetFraction should always come from an
                    // active drag. If we somehow received one outside a
                    // drag, force the transition (which cancels momentum).
                    if !self.activity.is_user_drag() {
                        self.set_activity(ScrollActivity::ScrollbarDrag { axis });
                    }
                    match axis {
                        Axis::Vertical => self.scroll_offset.y = offset,
                        Axis::Horizontal => self.scroll_offset.x = offset,
                    }
                    self.clamp_scroll_offset();
                    self.note_scroll_change(now);
                }
                ScrollbarPendingAction::PageStep { axis, direction } => {
                    self.set_activity(ScrollActivity::Idle);
                    let (max_x, max_y) = self.max_scroll();
                    let dir = f32::from(direction.signum() as i8);
                    match axis {
                        Axis::Vertical => {
                            let page = self.viewport_size.height.max(1.0);
                            self.scroll_offset.y =
                                (self.scroll_offset.y + dir * page).clamp(0.0, max_y);
                        }
                        Axis::Horizontal => {
                            let page = self.viewport_size.width.max(1.0);
                            self.scroll_offset.x =
                                (self.scroll_offset.x + dir * page).clamp(0.0, max_x);
                        }
                    }
                    self.note_scroll_change(now);
                }
                ScrollbarPendingAction::EndDrag { axis } => {
                    if matches!(self.activity, ScrollActivity::ScrollbarDrag { axis: active } if active == axis)
                    {
                        self.set_activity(ScrollActivity::Idle);
                    }
                }
            }
        }
        // Mirror the new metrics into shared so the scrollbar children
        // (and the test accessors that read through shared) see fresh
        // data without waiting for the next layout pass.
        self.refresh_child_bounds_after_scroll();
    }

    /// Mirror live scroll state into the shared struct so scrollbar
    /// children read fresh data on next layout/render. `now` is the
    /// caller's frame time — used to sample the animated scrollbar
    /// values and resolve the opacity.
    pub(super) fn sync_shared_state(&self, _now: Instant) {
        let (horizontal, vertical) = self.current_scrollbar_metrics();
        let mut shared = self.shared.lock();
        shared.horizontal = horizontal;
        shared.vertical = vertical;
        shared.direction = self.direction;
        shared.visibility = self.scrollbar_visibility;
        if shared.style != self.style {
            shared.style = self.style.clone();
        }
        drop(shared);
        self.mirror_animated_scrollbar_visuals();
    }

    /// Mirror ONLY the animated scrollbar values (opacity / strip
    /// thickness / track alpha) into the shared struct.
    ///
    /// Split out of [`Self::sync_shared_state`] for the paint-only fade
    /// path (ADR-032 / audit H9): the render-only fade animators mark
    /// the host paint-dirty, so no layout pass — and therefore no
    /// `sync_shared_state` — runs between ticks. `render()` calls this
    /// before painting the scrollbar children so they read the live
    /// animated values instead of the mirror from the last layout pass.
    /// Everything else in the shared mirror is layout-derived and
    /// cannot have changed without a layout pass.
    pub(super) fn mirror_animated_scrollbar_visuals(&self) {
        let opacity = self.scrollbar_opacity_now();
        // Clamp the animated values into their valid ranges — the
        // tween can overshoot momentarily on bouncy curves, but the
        // shared mirror is what render reads.
        let strip_thickness = self
            .scrollbar_strip_thickness
            .value()
            .clamp(0.0, self.style.thickness_expanded);
        let track_alpha = self.scrollbar_track_alpha.value().clamp(0.0, 1.0);
        let mut shared = self.shared.lock();
        shared.opacity = opacity;
        shared.strip_thickness = strip_thickness;
        shared.track_alpha = track_alpha;
    }

    /// Resume or pause the momentum keep-alive registration to mirror
    /// [`MomentumState::is_active`].
    ///
    /// The registration is a Layout-lane registration on this ScrollView.
    /// Each firing attributes a relayout to this node, so
    /// `consume_momentum_updates` advances the offset without a full-tree
    /// relayout (PERF-06). The first momentum run of a mounted ScrollView
    /// creates it, because registering wakes the host; later runs resume the
    /// same registration, and it stays paused between runs.
    pub(super) fn refresh_momentum_ticker(&mut self) {
        if let Some(registration) = self.momentum_ticker.as_ref() {
            if self.momentum.is_active() {
                if !registration.is_active() {
                    registration.resume();
                }
            } else {
                registration.pause();
            }
        } else if self.momentum.is_active()
            && let Some(mount_ctx) = self.mount_ctx.as_ref()
        {
            let registration = mount_ctx.scheduler().on_frame(
                Lane::Layout,
                Activity::Essential,
                Some(self.id),
                |_| ControlFlow::Continue,
            );
            self.momentum_ticker = Some(registration);
        }
    }
}
