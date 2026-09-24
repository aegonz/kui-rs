//! Scrollbar child reconciliation, fade-tick driver, and idle-fade
//! deadline registration.
//!
//! `reconcile_scrollbar_children` runs from layout to add/remove
//! [`ScrollbarElement`] children to match the current direction +
//! visibility policy. `tick_scrollbar_fade` runs from layout to drive
//! per-frame opacity / strip-thickness / track-alpha animations.
//! `arm_scrollbar_idle_fade` registers the 700 ms idle deadline that
//! triggers a fade-out after the pointer stops touching the bar.

use std::sync::Arc;
use std::time::Instant;

use crate::animation::{AnimationChannel, AnimationSpec};
use crate::component::{ElementNode, LayoutCtx};
use crate::frame::{Activity, ControlFlow, Lane};
use crate::layout::Rect;
use crate::reconciler::Reconciler;
use crate::scheduler::FrameRegistration;

use super::config::ScrollbarVisibility;
use super::element::ScrollViewElement;
use super::helpers::{horizontal_scrollbar_visible, vertical_scrollbar_visible};
use super::scrollbar::{ScrollbarElement, ScrollbarOrientation};
use super::{
    SCROLLBAR_EXPAND_IN, SCROLLBAR_EXPAND_OUT, SCROLLBAR_FADE_IN, SCROLLBAR_FADE_OUT,
    SCROLLBAR_IDLE_DELAY,
};

impl ScrollViewElement {
    /// Ensure scrollbar children exist (or are removed) to match the
    /// current direction / overflow / visibility policy. Called from
    /// `layout()` after `viewport_size` and `content_size` are known.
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

        // Remove first so slot indices don't drift before re-adding.
        if !want_vertical && let Some(slot) = self.vertical_slot.take() {
            self.remove_scrollbar_at(slot, &lifecycle_ctx);
        }
        if !want_horizontal && let Some(slot) = self.horizontal_slot.take() {
            self.remove_scrollbar_at(slot, &lifecycle_ctx);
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
        let slot = self.children.len();
        self.children.push(node);
        self.cached_child_bounds.push(Rect::ZERO);
        slot
    }

    fn remove_scrollbar_at(
        &mut self,
        slot: usize,
        lifecycle_ctx: &crate::lifecycle::LifecycleContext,
    ) {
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
        // still react to hover with the strip-expand + track-fade-in
        // animations, matching native macOS overlay scrollbars set to
        // "Always" in System Settings.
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
                // Hovering / dragging — drop any pending idle fire and
                // animate toward 1.0 if we're not already there.
                self.scrollbar_idle_handle = None;
                self.shared.lock().idle_fade_deadline = None;
                let target = *self.scrollbar_opacity.target();
                if (target - 1.0).abs() > f32::EPSILON {
                    self.scrollbar_opacity.set_target(
                        1.0,
                        AnimationSpec::ease_out(SCROLLBAR_FADE_IN)
                            .resolve(policy, AnimationChannel::Opacity),
                    );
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
        // delay — the strip should pop wider the moment the user
        // points at the bar.
        let (target_thickness, target_track_alpha, expand_dur) = if hold_open {
            (self.style.thickness_expanded, 1.0_f32, SCROLLBAR_EXPAND_IN)
        } else {
            (self.style.thickness, 0.0_f32, SCROLLBAR_EXPAND_OUT)
        };
        if (*self.scrollbar_strip_thickness.target() - target_thickness).abs() > f32::EPSILON {
            self.scrollbar_strip_thickness.set_target(
                target_thickness,
                AnimationSpec::ease_out(expand_dur).resolve(policy, AnimationChannel::Layout),
            );
        }
        if (*self.scrollbar_track_alpha.target() - target_track_alpha).abs() > f32::EPSILON {
            self.scrollbar_track_alpha.set_target(
                target_track_alpha,
                AnimationSpec::ease_out(expand_dur).resolve(policy, AnimationChannel::Opacity),
            );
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
                    Some(deadline) if deadline > info.begin => ControlFlow::WaitUntil(deadline),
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
