//! [`ScrollViewElement`] struct definition and [`Element`] trait impl.

use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;

use crate::animation::{AnimationChannel, AnimationPolicy};
use crate::component::ElementNode;
use crate::component::{Element, EventHandler, LayoutCtx, Lifecycle};
use crate::interaction::ElementId;
use crate::layout::{Axis, BoxConstraints, Point, Rect, Size, Transform2D};
use crate::lifecycle::MountContext;
use crate::render::RenderContext;
use crate::scheduler::{FrameRegistration, SchedulerBinding};

use super::super::scroll_physics::MomentumState;
use super::activity::ScrollActivity;
use super::config::{ScrollDirection, ScrollWheelBehavior, ScrollbarVisibility};
use super::offset::ScrollOffset;
use super::scrollbar::ScrollbarShared;
use super::style::ScrollbarStyle;
use crate::animation::AnimatedField;

/// ScrollView element.
pub struct ScrollViewElement {
    /// Stable element id. Required so the dispatcher can resolve press
    /// targets while a session is active.
    pub(super) id: ElementId,
    /// Children. Slot 0 is always the content child. Optional
    /// vertical / horizontal scrollbar children follow in
    /// `vertical_slot` / `horizontal_slot`.
    pub(super) children: Vec<ElementNode>,
    /// Cached LOCAL bounds for each child (relative to scroll view).
    /// `cached_child_bounds[0]` is the content's bounds:
    /// `(-scroll_offset.x, -scroll_offset.y, content_size.w, content_size.h)`.
    /// Scrollbar slots, when present, get the appropriate track strip
    /// bounds.
    pub(super) cached_child_bounds: Vec<Rect>,
    /// Slot index into `children` for the vertical scrollbar, if any.
    pub(super) vertical_slot: Option<usize>,
    /// Slot index into `children` for the horizontal scrollbar, if any.
    pub(super) horizontal_slot: Option<usize>,
    /// Stable identity reused whenever the vertical Auto scrollbar is
    /// removed during an unbounded measure pass and restored by a bounded
    /// restretch pass. A live pointer session resolves its holder by id, so
    /// minting a new id on every pass would invalidate an active thumb drag.
    pub(super) vertical_scrollbar_id: ElementId,
    /// Horizontal counterpart to [`Self::vertical_scrollbar_id`].
    pub(super) horizontal_scrollbar_id: ElementId,
    /// Scroll direction.
    pub(super) direction: ScrollDirection,
    /// Scrollbar rendering policy.
    pub(super) scrollbar_visibility: ScrollbarVisibility,
    /// Wheel/trackpad axis mapping policy.
    pub(super) wheel_behavior: ScrollWheelBehavior,
    /// Residual bank for sub-threshold precise deltas (audit C-076):
    /// slow trackpad scrolls integrate instead of being discarded.
    pub(super) precise_delta_bank: crate::input::PreciseDeltaBank,
    /// Current scroll offset.
    pub(super) scroll_offset: ScrollOffset,
    /// Effective offset used for paint/hit testing. An unbounded sizing pass
    /// preserves `scroll_offset` for a later restretch but renders that axis at
    /// zero so a permanently-unbounded viewport cannot clip leading content.
    pub(super) render_scroll_offset: ScrollOffset,
    /// Content size (may be larger than viewport).
    pub(super) content_size: Size,
    /// Visible (viewport) size.
    pub(super) viewport_size: Size,
    /// Whether the most recent layout supplied finite authority per axis.
    pub(super) last_layout_bounded_width: bool,
    pub(super) last_layout_bounded_height: bool,
    /// Kinetic momentum state machine.
    pub(super) momentum: MomentumState,
    /// Who currently owns `scroll_offset`. See [`ScrollActivity`].
    /// The single transition point is [`Self::set_activity`].
    pub(super) activity: ScrollActivity,
    /// Per-window scheduler binding, captured on mount. Hosts the
    /// momentum and idle-fade registrations and serves as the fallback
    /// time source for public APIs called outside a layout / event pass.
    pub(super) scheduler: Option<Arc<SchedulerBinding>>,
    /// Layout-lane registration targeted at this ScrollView, active
    /// exactly while momentum is in flight. Each firing attributes a
    /// relayout to this node; the closure is a no-op, because momentum
    /// sampling happens in `Element::layout::consume_momentum_updates`
    /// against the binding's `current_frame_time`. The first momentum run
    /// after mount creates it; [`Self::refresh_momentum_ticker`] pauses and
    /// resumes it.
    pub(super) momentum_ticker: Option<FrameRegistration>,
    /// Best-known frame time the element has observed. Updated at the
    /// top of every layout pass and inside event handlers (from the
    /// event timestamp). Public imperative APIs called outside those
    /// paths (`set_scroll_offset`, `scroll_to_top`, …) feed this
    /// timestamp into `MomentumState::cancel`, keeping wall-clock reads
    /// centralized in the host/scheduler boundary.
    pub(super) last_frame_time: Instant,
    /// Velocity-aware scrollbar fade. Pulses to 1.0 on offset change,
    /// fades to 0.0 after [`SCROLLBAR_IDLE_DELAY`] of quiet. The
    /// surrounding idle-delay state machine lives in
    /// [`Self::scrollbar_idle_handle`] — a Layout-lane deadline
    /// registration armed when the bar settles at 1.0 with no hover/drag.
    /// At the deadline it sets `shared.idle_fade_pending` and attributes a
    /// relayout to this ScrollView, whose layout pass starts the fade-out
    /// animator. No per-frame polling.
    pub(super) scrollbar_opacity: AnimatedField<f32>,
    /// Painted-strip thickness. Snaps to `style.thickness_expanded` in
    /// the layout that hovers or drags the bar and eases back to
    /// `style.thickness` when the hold ends. The hit-test slot stays
    /// pinned to `style.thickness_expanded` so hover detection is stable
    /// while the strip eases back.
    pub(super) scrollbar_strip_thickness: AnimatedField<f32>,
    /// Multiplier in `0..=1` applied to the track color's alpha when
    /// painting. Snaps to 1 on hover/drag and eases back to 0 on release.
    /// The rest value of 0 keeps the track entirely invisible until the
    /// user reveals it.
    pub(super) scrollbar_track_alpha: AnimatedField<f32>,
    /// Idle-fade Layout-lane registration, a deadline registration
    /// targeted at this ScrollView. Active while the 700 ms idle window
    /// is counting down (bar settled at 1.0, no hover/drag); it parks on
    /// the shared deadline, then sets `shared.idle_fade_pending` and
    /// attributes a relayout to this node, so the next layout starts the
    /// fade-out animator. After firing it pauses and is kept, and the next
    /// scroll event re-aims it with `resume_at`. `None` when no idle
    /// countdown is armed (the bar is hidden, fading, or currently held
    /// open). Dropping it unregisters it.
    pub(super) scrollbar_idle_handle: Option<FrameRegistration>,
    /// Most recently observed [`AnimationPolicy`] from the environment.
    /// Refreshed at the top of every [`Element::layout`] pass so that
    /// event handlers and tick functions outside layout see a coherent
    /// snapshot (animation policy changes very rarely between frames).
    pub(super) current_animation_policy: AnimationPolicy,
    /// State shared with scrollbar children. Source of truth is the
    /// scroll view; scrollbar drag writes
    /// [`ScrollbarPendingAction`] which the view consumes at the top
    /// of the next layout.
    pub(super) shared: Arc<Mutex<ScrollbarShared>>,
    /// Snapshot of the mount context captured at first mount. Used so
    /// scrollbar children added mid-layout (when overflow turns on)
    /// can run their `on_mount` immediately. `None` until the scroll
    /// view itself is mounted.
    pub(super) mount_ctx: Option<MountContext>,
    /// Resolved scrollbar visual style. Set at build / rebuild from the
    /// active theme merged with the caller's `.scrollbar_style(...)`.
    /// Mirrored into `shared.style` on every layout so scrollbar
    /// children render against current values.
    pub(super) style: ScrollbarStyle,
}

impl Element for ScrollViewElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let now = ctx.animation_time();
        self.last_frame_time = now;
        // Refresh the cached animation policy so event-driven helpers
        // (note_scroll_change, tick_scrollbar_fade, momentum.animate_to)
        // see a coherent snapshot. AnimationSpec policy changes are rare
        // and reading it once per layout pass is plenty granular.
        self.current_animation_policy = ctx.animation_policy();
        self.apply_pending_scrollbar_action(now);
        let momentum_changed = self.consume_momentum_updates(now);

        // Give content unlimited space in the scroll direction, passing the
        // incoming constraint through on the cross axis (was `child_proposal`:
        // scroll axis Unconstrained, cross axis = the parent's proposal). The
        // owner lays the content subtree out and caches it.
        let child_constraints = match self.direction {
            ScrollDirection::Vertical => BoxConstraints::new(
                Size::new(constraints.min.width, 0.0),
                Size::new(constraints.max.width, f32::INFINITY),
            ),
            ScrollDirection::Horizontal => BoxConstraints::new(
                Size::new(0.0, constraints.min.height),
                Size::new(f32::INFINITY, constraints.max.height),
            ),
            ScrollDirection::Both => BoxConstraints::unbounded(),
        };
        self.content_size = ctx.layout_child(&mut self.children[0], child_constraints, true);

        // Viewport size. Cross axis: a bounded axis takes the parent's max;
        // an unbounded one hugs the finite content. Scroll axis: hug the
        // content clamped into the parent's [min, max] — a LOOSE bound (a
        // `.max_height` cap, an overlay's window bound) no longer inflates
        // the viewport past its content, while a TIGHT bound (min == max)
        // fills exactly, and content longer than the bound clamps to max so
        // it remains scrollable.
        let (hug_width, hug_height) = match self.direction {
            ScrollDirection::Vertical => (false, true),
            ScrollDirection::Horizontal => (true, false),
            ScrollDirection::Both => (true, true),
        };
        self.viewport_size = Size::new(
            viewport_axis_size_bc(
                hug_width,
                constraints.has_bounded_width(),
                constraints.min.width,
                constraints.max.width,
                self.content_size.width,
            ),
            viewport_axis_size_bc(
                hug_height,
                constraints.has_bounded_height(),
                constraints.min.height,
                constraints.max.height,
                self.content_size.height,
            ),
        );
        self.last_layout_bounded_width = constraints.has_bounded_width();
        self.last_layout_bounded_height = constraints.has_bounded_height();

        // The scroll axis is bounded when the parent handed down a finite
        // extent on it.
        let scroll_axis_bounded = match self.direction {
            ScrollDirection::Horizontal => constraints.has_bounded_width(),
            ScrollDirection::Vertical => constraints.has_bounded_height(),
            ScrollDirection::Both => {
                constraints.has_bounded_width() || constraints.has_bounded_height()
            }
        };
        if !scroll_axis_bounded {
            // The scroll axis has no authority, but the bounded cross axis
            // still does (for example a vertical scroller measured at a fixed
            // width). Clamp only authoritative axes so stale state from a
            // prior Both/direction configuration cannot render there.
            let pre_clamp = self.scroll_offset;
            self.clamp_scroll_offset();
            if self.momentum.is_active() && self.scroll_offset != pre_clamp {
                self.momentum.cancel();
                self.refresh_momentum_ticker();
            }
            if momentum_changed {
                self.note_scroll_change(now);
            }
            self.tick_scrollbar_fade(now);
            self.sync_shared_state(now);
            // Auto visibility is an overflow decision made independently per
            // axis. Reconciliation retains an existing inert node for each
            // unbounded axis while explicit Hidden/Always policies remain
            // authoritative.
            self.reconcile_scrollbar_children(ctx);
            self.refresh_child_bounds();
            return constraints.constrain(self.viewport_size);
        }

        let pre_clamp = self.scroll_offset;
        let (max_x, max_y) = self.max_scroll();
        let physics = *self.momentum.physics();
        if physics.rubber_band {
            let crossed_edge = (self.last_layout_bounded_width
                && (self.scroll_offset.x < 0.0 || self.scroll_offset.x > max_x))
                || (self.last_layout_bounded_height
                    && (self.scroll_offset.y < 0.0 || self.scroll_offset.y > max_y));
            if crossed_edge && self.momentum.is_decaying() {
                let target = ScrollOffset::new(
                    if self.last_layout_bounded_width {
                        self.scroll_offset.x.clamp(0.0, max_x)
                    } else {
                        self.scroll_offset.x
                    },
                    if self.last_layout_bounded_height {
                        self.scroll_offset.y.clamp(0.0, max_y)
                    } else {
                        self.scroll_offset.y
                    },
                );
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
            let cap = physics.max_overscroll;
            if self.last_layout_bounded_width {
                self.scroll_offset.x = self.scroll_offset.x.clamp(-cap, max_x + cap);
            }
            if self.last_layout_bounded_height {
                self.scroll_offset.y = self.scroll_offset.y.clamp(-cap, max_y + cap);
            }
        } else {
            self.clamp_scroll_offset();
            if self.momentum.is_active() && self.scroll_offset != pre_clamp {
                self.momentum.cancel();
            }
        }

        if momentum_changed {
            self.note_scroll_change(now);
        }
        self.tick_scrollbar_fade(now);
        self.sync_shared_state(now);
        self.reconcile_scrollbar_children(ctx);
        self.refresh_child_bounds();
        constraints.constrain(self.viewport_size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Paint-only fade frames (ADR-032 / audit H9) reach here without
        // a layout pass, so the shared scrollbar mirror still holds the
        // animated values from the LAST layout. Refresh them before the
        // scrollbar children (rendered below) read the mirror.
        self.mirror_animated_scrollbar_visuals();

        let bounds = Rect::new(Point::ZERO, size);

        // Clip to viewport while rendering content with the scroll
        // transform.
        ctx.push_clip(bounds);
        ctx.push_transform(Transform2D::translate(
            -self.render_scroll_offset.x,
            -self.render_scroll_offset.y,
        ));
        self.children[0].render_culled(ctx, self.content_size);
        ctx.pop_transform();
        ctx.pop_clip();

        // Render scrollbar children at their own bounds — no scroll
        // transform, no clip (they overlay the viewport).
        if let Some(slot) = self.vertical_slot {
            let track = self.cached_child_bounds[slot];
            ctx.push_transform(Transform2D::from_translation(track.origin));
            self.children[slot].render_culled(ctx, track.size);
            ctx.pop_transform();
        }
        if let Some(slot) = self.horizontal_slot {
            let track = self.cached_child_bounds[slot];
            ctx.push_transform(Transform2D::from_translation(track.origin));
            self.children[slot].render_culled(ctx, track.size);
            ctx.pop_transform();
        }
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        false
    }

    /// `render` clips children to the viewport (`push_clip(bounds)`
    /// above), so hit testing clamps descendant hit regions the same
    /// way (audit C-013): content scrolled out of the viewport is not
    /// clickable or hoverable at its virtual position. Scrollbar
    /// children render outside the content clip but sit inside the
    /// viewport rect, so the own-bounds clamp never cuts them.
    fn clips_content(&self) -> bool {
        true
    }

    fn rigid_translation_child_index(&self) -> Option<usize> {
        Some(0)
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_accessible(&self) -> Option<&dyn crate::component::Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn crate::component::Accessible> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.cached_child_bounds
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        // The scroll axis hugs its content up to the parent's bound, so it's
        // never a fill source — explicit filling is expressed by wrapping in
        // a `.fill_height()`/`.fill_width()` Frame, whose restretch pass
        // re-proposes a tight extent the viewport then fills exactly. The
        // perpendicular (cross) axis is transparent: surface the content's
        // own intent so an inner `.fill_width()` (vertical scroll) or
        // `.fill_height()` (horizontal scroll) reaches the outer stack.
        let scroll_axis = match self.direction {
            ScrollDirection::Vertical => Some(Axis::Vertical),
            ScrollDirection::Horizontal => Some(Axis::Horizontal),
            ScrollDirection::Both => None,
        };
        if scroll_axis == Some(axis) {
            false
        } else {
            self.children[0].wants_fill(axis)
        }
    }

    fn ceilings_axis(&self, axis: Axis) -> bool {
        // The scroll axis honors a tight constraint exactly (the viewport
        // fills it), so it is NOT a ceiling — Frame restretch and stack
        // tight passes may rely on that. Under a loose bound it hugs its
        // content, which non-ceiling elements are allowed to do. The cross
        // axis is transparent to the content's ceiling property.
        let scroll_axis = match self.direction {
            ScrollDirection::Vertical => Some(Axis::Vertical),
            ScrollDirection::Horizontal => Some(Axis::Horizontal),
            ScrollDirection::Both => None,
        };
        if scroll_axis == Some(axis) {
            false
        } else {
            self.children[0].ceilings_axis(axis)
        }
    }
}

impl ScrollViewElement {
    /// Refresh LOCAL `cached_child_bounds` for the content child and any
    /// scrollbar children. The content subtree is already laid out by
    /// `ctx.layout_child` during the
    /// single layout pass, so this only positions children in local space
    /// (render + hit-test read these via `cached_child_bounds()`; the
    /// `-scroll_offset` translate is applied at render time).
    fn refresh_child_bounds(&mut self) {
        self.refresh_render_scroll_offset();
        // Content's local bounds: shifted up/left by the scroll offset, sized
        // to the full content extent.
        let content_local = Rect::from_xywh(
            -self.render_scroll_offset.x,
            -self.render_scroll_offset.y,
            self.content_size.width,
            self.content_size.height,
        );
        self.cached_child_bounds[0] = content_local;

        // Hit-test hot-zone is always the expanded thickness so the hover
        // detection area stays stable while the strip eases back after a
        // hover. The painted strip snaps wide and eases back within this
        // slot; press handling ignores clicks in the gap between strip and
        // slot edge (see [`ScrollbarElement::strip_rect`]).
        let hot_thickness = self.style.thickness_expanded;
        if let Some(slot) = self.vertical_slot {
            self.cached_child_bounds[slot] = Rect::from_xywh(
                self.viewport_size.width - hot_thickness,
                0.0,
                hot_thickness,
                self.viewport_size.height,
            );
        }
        if let Some(slot) = self.horizontal_slot {
            self.cached_child_bounds[slot] = Rect::from_xywh(
                0.0,
                self.viewport_size.height - hot_thickness,
                self.viewport_size.width,
                hot_thickness,
            );
        }
    }
}

/// Viewport extent on one axis.
///
/// Cross axis (`hug == false`): a bounded axis takes the parent's max extent;
/// an unbounded axis hugs the finite content size.
///
/// Scroll axis (`hug == true`): a bounded axis hugs the content clamped into
/// `[min, max]` — a loose bound (`.max_height` cap, overlay window bound)
/// sizes to the content, a tight bound (min == max) fills it exactly, and
/// content longer than the bound clamps to `max` and remains scrollable.
/// Unbounded behaves like the cross axis (content hug).
#[inline]
fn viewport_axis_size_bc(
    hug: bool,
    bounded: bool,
    min_extent: f32,
    max_extent: f32,
    content_size: f32,
) -> f32 {
    if bounded {
        if hug {
            content_size.clamp(min_extent.max(0.0), max_extent.max(0.0))
        } else {
            max_extent.max(0.0)
        }
    } else if content_size.is_finite() {
        content_size.max(0.0)
    } else {
        0.0
    }
}
