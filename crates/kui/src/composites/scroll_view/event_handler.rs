//! [`EventHandler`] impl plus wheel/pointer signal helpers.

use crate::animation::AnimationChannel;
use crate::component::{
    EventHandler, EventOutcome, PointerGestureEvent, PointerSignalEvent, ScrollReveal,
};
use crate::input::{Key, KeyboardEvent, NamedKey};
use crate::layout::{Point, Rect};

use super::activity::ScrollActivity;
use super::element::ScrollViewElement;
use super::helpers::{can_scroll_x, can_scroll_y, scroll_delta_for_direction};
use super::offset::ScrollOffset;

impl EventHandler for ScrollViewElement {
    fn on_pointer_signal(&mut self, event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        self.apply_scroll(
            crate::input::ScrollInput::from_signal(event),
            event.timestamp().instant,
        )
    }

    fn on_pointer_gesture(&mut self, event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        self.apply_scroll(
            crate::input::ScrollInput::from_gesture(event),
            event.timestamp().instant,
        )
    }

    fn on_scroll_key(
        &mut self,
        event: &KeyboardEvent,
        timestamp: std::time::Instant,
        _bounds: Rect,
    ) -> EventOutcome {
        self.apply_scroll_key(event, timestamp)
    }

    fn scroll_rect_into_view(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        timestamp: std::time::Instant,
    ) -> Option<ScrollReveal> {
        self.reveal_rect(target_bounds, viewport_bounds, timestamp)
    }
}

impl ScrollViewElement {
    /// Platform-default keyboard scrolling, invoked only when the focused
    /// control left the key unhandled. At an edge this returns `Ignored` so a
    /// nested outer scroll container can consume the same key.
    fn apply_scroll_key(&mut self, event: &KeyboardEvent, now: std::time::Instant) -> EventOutcome {
        let KeyboardEvent::Pressed {
            key: Key::Named(key),
            modifiers,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };
        if modifiers.control || modifiers.alt || modifiers.super_key || self.activity.is_user_drag()
        {
            return EventOutcome::ignored();
        }

        let mut target = self.scroll_offset;
        let (max_x, max_y) = self.max_scroll();
        const LINE_STEP: f32 = 40.0;
        match key {
            NamedKey::ArrowUp if can_scroll_y(self) => target.y -= LINE_STEP,
            NamedKey::ArrowDown if can_scroll_y(self) => target.y += LINE_STEP,
            NamedKey::ArrowLeft if can_scroll_x(self) => target.x -= LINE_STEP,
            NamedKey::ArrowRight if can_scroll_x(self) => target.x += LINE_STEP,
            NamedKey::PageUp if can_scroll_y(self) => target.y -= self.viewport_size.height,
            NamedKey::PageDown if can_scroll_y(self) => target.y += self.viewport_size.height,
            NamedKey::PageUp if can_scroll_x(self) => target.x -= self.viewport_size.width,
            NamedKey::PageDown if can_scroll_x(self) => target.x += self.viewport_size.width,
            NamedKey::Home if can_scroll_y(self) => target.y = 0.0,
            NamedKey::End if can_scroll_y(self) => target.y = max_y,
            NamedKey::Home if can_scroll_x(self) => target.x = 0.0,
            NamedKey::End if can_scroll_x(self) => target.x = max_x,
            _ => return EventOutcome::ignored(),
        }

        if let Some(translation) = self.commit_direct_scroll(target, now) {
            self.translated_content_outcome(translation)
        } else {
            EventOutcome::ignored()
        }
    }

    /// Bring a focused descendant into the viewport using the smallest offset
    /// change on each enabled axis.
    fn reveal_rect(
        &mut self,
        target_bounds: Rect,
        viewport_bounds: Rect,
        now: std::time::Instant,
    ) -> Option<ScrollReveal> {
        if self.activity.is_user_drag() {
            return None;
        }
        let mut target = self.scroll_offset;
        if can_scroll_x(self) {
            if target_bounds.width() <= viewport_bounds.width() {
                if target_bounds.left() < viewport_bounds.left() {
                    target.x += target_bounds.left() - viewport_bounds.left();
                } else if target_bounds.right() > viewport_bounds.right() {
                    target.x += target_bounds.right() - viewport_bounds.right();
                }
            } else if !(viewport_bounds.left()..viewport_bounds.right())
                .contains(&target_bounds.left())
            {
                target.x += target_bounds.left() - viewport_bounds.left();
            }
        }
        if can_scroll_y(self) {
            if target_bounds.height() <= viewport_bounds.height() {
                if target_bounds.top() < viewport_bounds.top() {
                    target.y += target_bounds.top() - viewport_bounds.top();
                } else if target_bounds.bottom() > viewport_bounds.bottom() {
                    target.y += target_bounds.bottom() - viewport_bounds.bottom();
                }
            } else if !(viewport_bounds.top()..viewport_bounds.bottom())
                .contains(&target_bounds.top())
            {
                target.y += target_bounds.top() - viewport_bounds.top();
            }
        }

        let translation = self.commit_direct_scroll(target, now)?;
        Some(ScrollReveal {
            outcome: self.translated_content_outcome(translation),
            content_translation: translation,
        })
    }

    /// Commit a non-pointer scroll and return the window-space translation
    /// applied to descendants (`-offset_delta`).
    fn commit_direct_scroll(
        &mut self,
        target: ScrollOffset,
        now: std::time::Instant,
    ) -> Option<Point> {
        let previous = self.scroll_offset;
        let previous_render = self.render_scroll_offset;
        self.set_activity(ScrollActivity::Idle);
        self.momentum.cancel();
        self.refresh_momentum_ticker();
        self.scroll_offset = target;
        self.clamp_scroll_offset();
        if self.scroll_offset == previous {
            return None;
        }
        let delta_x = self.scroll_offset.x - previous.x;
        let delta_y = self.scroll_offset.y - previous.y;
        self.last_frame_time = now;
        self.note_scroll_change(now);
        self.refresh_child_bounds_after_scroll();
        debug_assert!(delta_x != 0.0 || delta_y != 0.0);
        Some(Point::new(
            previous_render.x - self.render_scroll_offset.x,
            previous_render.y - self.render_scroll_offset.y,
        ))
    }

    /// Apply a device-normalized scroll sample to the offset, running
    /// the rubber-band / momentum / wheel-smoothing / activity logic.
    ///
    /// Shared by the wheel (`on_pointer_signal`) and trackpad
    /// (`on_pointer_gesture`) channels so both devices drive one code
    /// path. `now` is the originating event's timestamp (real-time
    /// input), threaded into the velocity tracker and activity clock.
    // Keeping the device/phase/activity state machine linear makes ownership
    // precedence and the single terminal outcome auditable. Extracting its
    // interdependent branches obscures the ordering invariants.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn apply_scroll(
        &mut self,
        input: crate::input::ScrollInput,
        now: std::time::Instant,
    ) -> EventOutcome {
        // Consume wheel / trackpad signals while the user is actively
        // dragging the scrollbar thumb. Matches Flutter: the drag
        // activity takes precedence so a stray trackpad twitch can't
        // fight the user's precise thumb positioning. This must be a handled
        // no-op rather than `Ignored`: ignored signals chain to ancestor
        // scrollables and would move the outer surface under an inner thumb
        // drag.
        if self.activity.is_user_drag()
            && !matches!(input.phase, crate::input::TouchPhase::Cancelled)
        {
            return EventOutcome::handled();
        }

        self.last_frame_time = now;
        let physics = *self.momentum.physics();
        let previous = self.scroll_offset;
        let previous_render = self.render_scroll_offset;
        let (max_x, max_y) = self.max_scroll();
        let allows_overscroll =
            physics.rubber_band && input.source == crate::input::ScrollSource::Trackpad;
        if matches!(
            input.phase,
            crate::input::TouchPhase::Started
                | crate::input::TouchPhase::Ended
                | crate::input::TouchPhase::Cancelled
        ) {
            self.precise_delta_bank.reset();
        }

        // Map axes before banking, then let only a surface that can move in
        // this direction retain sub-threshold input. This prevents nested
        // scrollables from banking the same pixels at two levels.
        let (raw_x, raw_y) = scroll_delta_for_direction(self, input.dx, input.dy);
        let overscroll_cap = if allows_overscroll {
            physics.max_overscroll
        } else {
            0.0
        };
        let accept_x = can_scroll_x(self)
            && crate::input::can_consume_offset_delta(
                self.scroll_offset.x,
                -raw_x,
                max_x,
                overscroll_cap,
            );
        let accept_y = can_scroll_y(self)
            && crate::input::can_consume_offset_delta(
                self.scroll_offset.y,
                -raw_y,
                max_y,
                overscroll_cap,
            );
        let banked = self
            .precise_delta_bank
            .apply_filtered(raw_x, raw_y, accept_x, accept_y);
        let (scroll_x, scroll_y) = (banked.dx, banked.dy);
        let wheel_smoothing = physics.smooth_wheel
            && input.source == crate::input::ScrollSource::Wheel
            && matches!(input.phase, crate::input::TouchPhase::Moved);
        if wheel_smoothing
            && let Some(wheel_animation) = self
                .momentum
                .resolved_wheel_animation(self.current_animation_policy)
        {
            let want_x = can_scroll_x(self) && scroll_x != 0.0;
            let want_y = can_scroll_y(self) && scroll_y != 0.0;
            if want_x || want_y {
                let horiz_off = if want_x { -scroll_x } else { 0.0 };
                let vert_off = if want_y { -scroll_y } else { 0.0 };
                let active = self.momentum.add_wheel_delta(
                    horiz_off,
                    vert_off,
                    self.scroll_offset,
                    ScrollOffset::new(max_x, max_y),
                    wheel_animation,
                );
                if !active {
                    if matches!(self.activity, ScrollActivity::Ballistic) {
                        self.set_activity(ScrollActivity::Idle);
                    }
                    return if banked.owns_sample {
                        EventOutcome::handled()
                    } else {
                        EventOutcome::ignored()
                    };
                }
                self.note_scroll_change(now);
                if self.momentum.is_active() && !matches!(self.activity, ScrollActivity::Ballistic)
                {
                    self.set_activity(ScrollActivity::Ballistic);
                }
                self.refresh_momentum_ticker();
                // Wheel smoothing schedules future offset writes. No content
                // bounds moved in this callback, so there is no immediate
                // spatial translation to attribute.
                return EventOutcome::redraw();
            }
            return if banked.owns_sample {
                EventOutcome::handled()
            } else {
                EventOutcome::ignored()
            };
        }

        // Direct user input owns the offset immediately, even when kinetic
        // physics is disabled. `MomentumState::note_scroll` intentionally
        // no-ops under disabled physics, so interruption cannot live there.
        match input.phase {
            crate::input::TouchPhase::Started => {
                if matches!(self.activity, ScrollActivity::Ballistic) {
                    self.set_activity(ScrollActivity::Idle);
                } else {
                    self.momentum.cancel();
                }
            }
            crate::input::TouchPhase::Moved => {
                let interrupted = self.momentum.interrupt_animated_motion();
                if interrupted && matches!(self.activity, ScrollActivity::Ballistic) {
                    self.set_activity(ScrollActivity::Idle);
                }
            }
            crate::input::TouchPhase::Ended => {}
            crate::input::TouchPhase::Cancelled => {
                self.momentum.cancel();
                if matches!(self.activity, ScrollActivity::Ballistic) {
                    self.set_activity(ScrollActivity::Idle);
                }
            }
        }

        if can_scroll_x(self) && scroll_x != 0.0 {
            let raw = -scroll_x;
            let resisted = if allows_overscroll {
                physics.rubber_band_delta(self.scroll_offset.x, raw, 0.0, max_x)
            } else {
                raw
            };
            self.scroll_offset.x += resisted;
        }
        if can_scroll_y(self) && scroll_y != 0.0 {
            let raw = -scroll_y;
            let resisted = if allows_overscroll {
                physics.rubber_band_delta(self.scroll_offset.y, raw, 0.0, max_y)
            } else {
                raw
            };
            self.scroll_offset.y += resisted;
        }

        if matches!(input.phase, crate::input::TouchPhase::Cancelled) {
            // Cancel is abort recovery, not release. Rubber-band stretch is
            // snapped legal synchronously and never becomes a spring tween.
            self.scroll_offset = self.clamp_scroll_candidate(self.scroll_offset);
        } else if !allows_overscroll {
            self.clamp_scroll_offset();
        }

        // Feed the velocity tracker the motion that actually survived
        // resistance and clamping. Using the pre-clamp request records phantom
        // velocity while pinned at an edge and can start a no-op decay.
        let applied_x = self.scroll_offset.x - previous.x;
        let applied_y = self.scroll_offset.y - previous.y;

        self.momentum.note_scroll(
            applied_x,
            applied_y,
            input.phase,
            input.source,
            self.scroll_offset,
            now,
        );

        if allows_overscroll && matches!(input.phase, crate::input::TouchPhase::Ended) {
            let target = self.clamp_scroll_candidate(self.scroll_offset);
            if target != self.scroll_offset && !self.momentum.is_decaying() {
                if let Some(animation) = physics
                    .spring_back_animation()
                    .resolve(self.current_animation_policy, AnimationChannel::Motion)
                {
                    self.momentum
                        .animate_to(target, self.scroll_offset, animation);
                } else {
                    self.momentum.cancel();
                    self.scroll_offset = target;
                }
            }
        }

        // Sync activity with momentum state: momentum being active
        // now (post-event) means we're either decaying or running a
        // tween — Ballistic. Otherwise stay Idle.
        if self.momentum.is_active() && !matches!(self.activity, ScrollActivity::Ballistic) {
            self.set_activity(ScrollActivity::Ballistic);
        }

        self.refresh_momentum_ticker();

        if self.scroll_offset == previous {
            return if banked.owns_sample {
                EventOutcome::handled()
            } else {
                EventOutcome::ignored()
            };
        }

        self.note_scroll_change(now);
        self.refresh_child_bounds_after_scroll();

        self.translated_content_outcome(Point::new(
            previous_render.x - self.render_scroll_offset.x,
            previous_render.y - self.render_scroll_offset.y,
        ))
    }

    /// Paint invalidation plus an attributed rigid translation rooted at this
    /// scroll view's content child. The content root and every descendant move;
    /// the viewport and its sibling scrollbars remain stationary.
    pub(super) fn translated_content_outcome(&self, delta: Point) -> EventOutcome {
        if delta == Point::ZERO {
            return EventOutcome::redraw();
        }
        EventOutcome::redraw().with_translated_subtree(self.children[0].element_id(), delta)
    }
}
