//! Scrollbar child reconciliation, fade-tick driver, and idle-fade
//! deadline registration.
//!
//! `reconcile_scrollbar_children` runs from layout to add/remove
//! [`ScrollbarElement`] children to match the current direction +
//! visibility policy, and releases the hover / drag hold of a bar it
//! removes. `tick_scrollbar_fade` runs from layout to drive
//! per-frame opacity / strip-thickness / track-alpha animations.
//! `arm_scrollbar_idle_fade` registers the 700 ms idle deadline that
//! triggers a fade-out after the pointer stops touching the bar.

use std::sync::Arc;
use std::time::Instant;

use crate::animation::{AnimationChannel, AnimationSpec};
use crate::component::{ElementNode, LayoutCtx};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::layout::{Axis, Rect};
use crate::reconciler::Reconciler;
use crate::scheduler::FrameRegistration;

use super::activity::ScrollActivity;
use super::config::{ScrollbarVisibility, scrollbar_rest_opacity};
use super::element::ScrollViewElement;
use super::helpers::{horizontal_scrollbar_visible, vertical_scrollbar_visible};
use super::scrollbar::{ScrollbarElement, ScrollbarOrientation};
use super::{SCROLLBAR_EXPAND_OUT, SCROLLBAR_FADE_OUT, SCROLLBAR_IDLE_DELAY};

impl ScrollViewElement {
    /// Ensure scrollbar children exist (or are removed) to match the
    /// current direction / overflow / visibility policy. Called from
    /// `layout()` after `viewport_size` and `content_size` are known.
    /// Releases a removed bar's hover and drag hold; with no bar left it
    /// parks the scrollbar visuals at rest, and with a bar left it ticks
    /// the fade again so the survivor collapses as after a `MouseLeft`.
    pub(super) fn reconcile_scrollbar_children(&mut self, ctx: &mut LayoutCtx) {
        let auto = matches!(self.scrollbar_visibility, ScrollbarVisibility::Auto);
        // Overflow is authoritative per axis. A partially-unbounded two-axis
        // sizing probe must retain the existing inert Auto node on only that
        // unbounded axis while still reconciling the bounded peer.
        let want_vertical = if auto && !self.last_layout_bounded_height {
            self.vertical_slot.is_some()
        } else {
            vertical_scrollbar_visible(self)
        };
        let want_horizontal = if auto && !self.last_layout_bounded_width {
            self.horizontal_slot.is_some()
        } else {
            horizontal_scrollbar_visible(self)
        };
        let lifecycle_ctx = ctx.lifecycle_context();
        let had_bar = self.vertical_slot.is_some() || self.horizontal_slot.is_some();
        let mut released_hold = false;

        // Remove first so slot indices don't drift before re-adding.
        if !want_vertical && let Some(slot) = self.vertical_slot.take() {
            released_hold |= self.remove_scrollbar_at(slot, Axis::Vertical, &lifecycle_ctx);
        }
        if !want_horizontal && let Some(slot) = self.horizontal_slot.take() {
            released_hold |= self.remove_scrollbar_at(slot, Axis::Horizontal, &lifecycle_ctx);
        }
        if had_bar && self.vertical_slot.is_none() && self.horizontal_slot.is_none() {
            // No bar is left to paint the scrollbar visuals. Park them at
            // rest now instead of running a collapse, idle fade and fade-out
            // that draw nothing, so a bar mounted later starts unlit and
            // collapsed, as a fresh build does.
            self.rest_scrollbar_visuals();
        } else if released_hold {
            // The removed bar held the remaining one open. Tick again so it
            // collapses and arms its idle fade, as a `MouseLeft` would.
            self.tick_scrollbar_fade(ctx.animation_time());
        }
        if want_vertical && self.vertical_slot.is_none() {
            self.vertical_slot = Some(self.add_scrollbar(ScrollbarOrientation::Vertical, ctx));
        }
        if want_horizontal && self.horizontal_slot.is_none() {
            self.horizontal_slot = Some(self.add_scrollbar(ScrollbarOrientation::Horizontal, ctx));
        }
    }

    fn add_scrollbar(&mut self, orientation: ScrollbarOrientation, _ctx: &mut LayoutCtx) -> usize {
        let id = match orientation {
            ScrollbarOrientation::Vertical => self.vertical_scrollbar_id,
            ScrollbarOrientation::Horizontal => self.horizontal_scrollbar_id,
        };
        let element = ScrollbarElement::with_id(orientation, Arc::clone(&self.shared), id);
        let mut node = ElementNode::new(element);
        if let Some(mount_ctx) = self.mount_ctx.as_mut() {
            Reconciler::mount_tree(node.as_mut(), mount_ctx);
        }
        // Removal released this axis's drag, but a sizing pass can remove
        // the bar and a later pass of the same layout restore it before the
        // host checks the session's holder. While the activity still holds
        // the drag, the restored bar (same id) takes it back so the session
        // survives. Hover is deliberately not taken back: the built-in
        // containers make the same overflow decision in every pass (they
        // probe a scroll axis unbounded, which keeps an existing Auto bar,
        // or keep its bound between passes), so a remove and restore within
        // one layout needs a custom container. Under a still pointer such a
        // container would see the hovered bar collapse until the next
        // pointer move, since the router sends no fresh enter until then.
        if let ScrollActivity::ScrollbarDrag { axis } = self.activity
            && axis == orientation.axis()
        {
            self.shared.lock().drag_axis = Some(axis);
        }
        let slot = self.children.len();
        self.children.push(node);
        self.cached_child_bounds.push(Rect::ZERO);
        slot
    }

    /// Unmount the scrollbar child in `slot`, the bar for `axis`. Returns
    /// whether that bar was holding the scrollbars open (hovered or
    /// dragged).
    fn remove_scrollbar_at(
        &mut self,
        slot: usize,
        axis: Axis,
        lifecycle_ctx: &crate::lifecycle::LifecycleContext,
    ) -> bool {
        let mut node = self.children.remove(slot);
        self.cached_child_bounds.remove(slot);
        // `ScrollbarElement` is a stateless leaf today, but tear it down
        // through the single blessed entry point so it cannot silently
        // start leaking if it ever grows `use_state` / observable
        // subscriptions.
        Reconciler::unmount_tree_with_cleanup(
            node.as_mut(),
            lifecycle_ctx.state_storage(),
            lifecycle_ctx.runtime(),
        );
        // Shift other slot indices down if they were after `slot`.
        if let Some(other) = self.vertical_slot.as_mut()
            && *other > slot
        {
            *other -= 1;
        }
        if let Some(other) = self.horizontal_slot.as_mut()
            && *other > slot
        {
            *other -= 1;
        }
        // A removed bar never gets its `MouseLeft`, so release its hover
        // here; otherwise the next bar for this axis mounts held open. A
        // drag is released anyway: the host ends the session whose holder
        // is gone, and its `EndDrag` idles the activity at the next layout,
        // before that layout can mount a bar. Clearing `drag_axis` here only
        // keeps `shared` consistent inside the removal frame, so a surviving
        // bar collapses in that frame; `add_scrollbar` hands the drag back
        // to a bar restored in the same layout.
        let mut shared = self.shared.lock();
        let hovered = shared.hover_axis == Some(axis);
        let dragged = shared.drag_axis == Some(axis);
        if hovered {
            shared.hover_axis = None;
        }
        if dragged {
            shared.drag_axis = None;
        }
        hovered || dragged
    }

    /// Park the scrollbar visuals where a fresh build starts them: rest
    /// opacity, rest strip thickness, no track, nothing animating and no
    /// idle fade armed. Only called with no bar mounted, so nothing on screen
    /// changes and the fields settle without marking this view for another
    /// frame.
    fn rest_scrollbar_visuals(&mut self) {
        self.scrollbar_opacity
            .settle_unnotified(scrollbar_rest_opacity(self.scrollbar_visibility));
        self.scrollbar_strip_thickness
            .settle_unnotified(self.style.thickness);
        self.scrollbar_track_alpha.settle_unnotified(0.0);
        self.scrollbar_idle_handle = None;
        {
            let mut shared = self.shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
        }
        self.mirror_animated_scrollbar_visuals();
    }

    /// Per-layout scrollbar-fade tick. Drives opacity, strip
    /// thickness, and track alpha from the current hover/drag state
    /// and consumes the `idle_fade_pending` flag set by the idle-fade
    /// registration. No per-frame polling — the idle fade is a deadline
    /// registration that fires once per idle window.
    pub(super) fn tick_scrollbar_fade(&mut self, now: Instant) {
        if matches!(self.scrollbar_visibility, ScrollbarVisibility::Hidden) {
            self.scrollbar_idle_handle = None;
            // Race: idle handle may have fired between layout passes;
            // drop the pending flag too.
            let mut shared = self.shared.lock();
            shared.idle_fade_pending = false;
            shared.idle_fade_deadline = None;
            return;
        }
        // Always-visible scrollbars skip the opacity idle-fade but
        // still react to hover: the strip snaps wide and the track
        // lights in the hovering layout, and both ease back once the
        // pointer leaves, matching native macOS overlay scrollbars set
        // to "Always" in System Settings.
        let opacity_skip = matches!(self.scrollbar_visibility, ScrollbarVisibility::Always);
        // Hover / drag holds the bar lit at 1.0 and cancels any pending
        // fade-out, matching macOS overlay-scrollbar semantics. The
        // bar only starts fading after the pointer leaves the track
        // and no drag is active.
        let (hover_active, drag_active, idle_fade_pending) = {
            let mut shared = self.shared.lock();
            let pending = std::mem::take(&mut shared.idle_fade_pending);
            (
                shared.hover_axis.is_some(),
                shared.drag_axis.is_some(),
                pending,
            )
        };
        let hold_open = hover_active || drag_active;
        let policy = self.current_animation_policy;

        // Drive opacity — Always-visible mode keeps opacity pinned at
        // its initial value (1.0) and skips the idle-fade timer.
        if !opacity_skip {
            if hold_open {
                // Hovering / dragging — drop any pending idle fire and show
                // the bar at once. The layout that sees the hover belongs to
                // the frame that shows it, so an eased fade-in would leave
                // that frame drawing the bar hidden. This layout repaints
                // the scroll view, so the snap settles the field without
                // notifying its listener: a mark made here, after the
                // frame's rebuild, would only draw this frame again next.
                self.scrollbar_idle_handle = None;
                self.shared.lock().idle_fade_deadline = None;
                let target = *self.scrollbar_opacity.target();
                if (target - 1.0).abs() > f32::EPSILON || self.scrollbar_opacity.is_animating() {
                    self.scrollbar_opacity.settle_unnotified(1.0);
                }
            } else if idle_fade_pending {
                // The 700 ms idle deadline fired — start the fade-out
                // animator now. The animator's own registration runs the
                // 250 ms fade and stops when it completes.
                self.scrollbar_idle_handle = None;
                if *self.scrollbar_opacity.target() > 0.0 {
                    self.scrollbar_opacity.set_target(
                        0.0,
                        AnimationSpec::ease_out(SCROLLBAR_FADE_OUT)
                            .resolve(policy, AnimationChannel::Opacity),
                    );
                }
            } else if self.scrollbar_idle_handle.is_none() && *self.scrollbar_opacity.target() > 0.0
            {
                // Hover/drag just released (or opacity was raised without an
                // armed deadline): establish one deadline. Paint-only scrolls
                // arm directly from `note_scroll_change`, so they no longer
                // depend on a coincidental layout pass reaching this fallback.
                let deadline = now + SCROLLBAR_IDLE_DELAY;
                self.shared.lock().idle_fade_deadline = Some(deadline);
                self.scrollbar_idle_handle = self.arm_scrollbar_idle_fade(deadline);
            }
        }

        // Drive strip thickness + track alpha together. Both react
        // immediately to hover state without waiting for the idle
        // delay — the strip pops wider and the track lights in the
        // frame where the user points at the bar, and both ease back
        // once the pointer leaves it.
        let (target_thickness, target_track_alpha) = if hold_open {
            (self.style.thickness_expanded, 1.0_f32)
        } else {
            (self.style.thickness, 0.0_f32)
        };
        let strip_moves =
            (*self.scrollbar_strip_thickness.target() - target_thickness).abs() > f32::EPSILON;
        let track_moves =
            (*self.scrollbar_track_alpha.target() - target_track_alpha).abs() > f32::EPSILON;
        if hold_open {
            // Settled unnotified, as the opacity above: this layout
            // repaints the scroll view.
            if strip_moves {
                self.scrollbar_strip_thickness
                    .settle_unnotified(target_thickness);
            }
            if track_moves {
                self.scrollbar_track_alpha
                    .settle_unnotified(target_track_alpha);
            }
        } else {
            if strip_moves {
                self.scrollbar_strip_thickness.set_target(
                    target_thickness,
                    AnimationSpec::ease_out(SCROLLBAR_EXPAND_OUT)
                        .resolve(policy, AnimationChannel::Layout),
                );
            }
            if track_moves {
                self.scrollbar_track_alpha.set_target(
                    target_track_alpha,
                    AnimationSpec::ease_out(SCROLLBAR_EXPAND_OUT)
                        .resolve(policy, AnimationChannel::Opacity),
                );
            }
        }
    }

    /// Arm the 700 ms idle fade as a deadline registration: Layout lane,
    /// targeted at this ScrollView. That makes it an attributed relayout,
    /// never the full-tree pass (PERF-07). At the shared deadline it raises
    /// `shared.idle_fade_pending`, and the targeted relayout's
    /// `tick_scrollbar_fade` starts the fade-out. A scroll burst moves the
    /// shared deadline and re-aims this registration with `resume_at`.
    pub(super) fn arm_scrollbar_idle_fade(&self, deadline: Instant) -> Option<FrameRegistration> {
        let scheduler = self.scheduler.as_ref()?;
        let shared = Arc::clone(&self.shared);
        let registration = scheduler.on_frame(
            Lane::Layout,
            Activity::Essential,
            Some(self.id),
            move |info| {
                let mut state = shared.lock();
                match state.idle_fade_deadline {
                    None => ControlFlow::Break,
                    Some(deadline) if deadline > info.now => ControlFlow::WaitUntil(deadline),
                    Some(_) => {
                        state.idle_fade_deadline = None;
                        state.idle_fade_pending = true;
                        ControlFlow::Break
                    }
                }
            },
        );
        registration.resume_at(deadline);
        Some(registration)
    }

    /// Resolve the current scrollbar opacity. Mirrors what the
    /// scrollbar children read from shared state on render.
    pub(super) fn scrollbar_opacity_now(&self) -> f32 {
        match self.scrollbar_visibility {
            ScrollbarVisibility::Always => 1.0,
            ScrollbarVisibility::Auto => self.scrollbar_opacity.value().clamp(0.0, 1.0),
            ScrollbarVisibility::Hidden => 0.0,
        }
    }
}
