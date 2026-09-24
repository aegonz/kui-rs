//! Modal barrier element.
//!
//! An overlay with `BarrierBehavior::Modal` inserts a sibling
//! `BarrierElement` immediately below its content in [`OverlayLayerElement`].
//! The barrier is full-window sized so the unified spatial index finds it as
//! the topmost interactive target outside the route's content bounds.
//!
//! Responsibilities:
//!
//! - Paints the dimmed backdrop (when configured with one).
//! - Owns the `press_started` / `dismiss_requested` state machine.
//! - Returns `CursorStyle::Default` so click-on-backdrop produces the
//!   expected cursor without router-side blocking-overlay handling.
//! - Returns `EventOutcome::handled()` for positional events so the user view
//!   below never sees the click. Non-positional events (focus,
//!   accessibility) ignore the barrier entirely.
//!
//! ## Fade animation
//!
//! The backdrop alpha is driven by an [`AnimationController`] whose
//! progress `0 → 1` lerps an [`Arc<Tween<f32>>`] from the current alpha
//! to the exit target. The controller is render-only (no layout pass
//! per frame) and its [`Ticker`](crate::scheduler::Ticker) self-stops
//! once the simulation settles.
//!
//! On [`Lifecycle::on_mount`] the controller is constructed against the
//! window's [`SchedulerBinding`] and the produced
//! typed [`Animation`](crate::animation::Animation) subscribes via
//! [`MountContext::observe`] on `Lane::Paint`, so value changes mark the
//! element paint-only (the alpha is consumed solely in `render()`).
//! Initial alpha is `1.0`. [`Self::begin_exit`] retargets
//! the tween to `0.0` over the caller-supplied [`Transaction`]'s
//! complete opacity spec; `exit_complete()` is `true` once the controller
//! settles so [`OverlayLayerElement`] can
//! prune the entry.

use std::sync::Arc;
use std::time::Instant;

use crate::animation::{
    Animation, AnimationChannel, AnimationController, ListenerHandle, Transaction, Tween,
};
use crate::component::context::LayoutCtx;
use crate::component::layout::transition_transaction;
use crate::component::{
    DirtyFlags, Element, EventContext, EventHandler, EventOutcome, Focusable, InputEvent,
    Lifecycle, PointerGestureEvent, PointerSignalEvent,
};
use crate::input::CursorStyle;
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{BoxConstraints, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::render::RenderContext;
use crate::style::Color;

/// Phase of the barrier's lifecycle. The backdrop is rendered at full alpha
/// in [`Active`] (the content's own `animated_opacity` covers the entry
/// curve) and animates out in [`Exiting`] alongside the modal content's
/// removal transition so the scrim and the dialog dissolve together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BarrierPhase {
    Active,
    Exiting,
}

/// Element that absorbs pointer events outside the modal content and paints
/// the modal backdrop.
pub struct BarrierElement {
    id: ElementId,
    backdrop_color: Option<Color>,
    /// Tracks whether the most recent left-button press landed on the
    /// barrier. A subsequent release on the barrier flips
    /// `dismiss_requested` to `true`; a release elsewhere clears the flag
    /// without dismissing.
    press_started: bool,
    /// Set to `true` when a complete press+release sequence happened on
    /// the barrier. Drained by the host integration layer to issue the
    /// declarative dismiss callback.
    dismiss_requested: bool,
    /// Whether backdrop clicks should request dismiss. Copied from the
    /// route's runtime show options while preserving interaction state.
    dismiss_on_backdrop: bool,
    /// Whether `Esc` should request dismiss. Mirrors
    /// `OverlayShowOptions::dismiss_on_escape`. The router consults this
    /// on `Esc` press before flipping `dismiss_requested`; modals that
    /// own keyboard shortcuts (e.g. an IME compose) opt out via the
    /// declarative `Modal::dismiss_on_escape(false)`.
    dismiss_on_escape: bool,
    /// Lifecycle phase. Drives the alpha multiplier so the scrim fades
    /// with the content's removal transition rather than snapping off.
    phase: BarrierPhase,
    /// Mutable tween whose endpoints store the visual alpha values.
    /// `lerp(controller.value())` is the displayed alpha. Shared with
    /// [`Self::fade_animation`] so retargets are visible to the
    /// animation immediately.
    fade_tween: Arc<Tween<f32>>,
    /// Controller driving the tween's progress. Constructed in
    /// [`Self::on_mount`] once the scheduler is available.
    fade_controller: Option<AnimationController>,
    /// Typed animation produced by `fade_tween.animate(controller.animation())`.
    /// Reading [`Animation::value`] returns the current alpha;
    /// subscriptions installed by [`MountContext::observe`] on `Lane::Paint`
    /// mark the element paint-only on value changes.
    fade_animation: Option<Arc<dyn Animation<f32>>>,
    /// Listener handle from [`MountContext::observe`] on `Lane::Paint`.
    /// Dropped in [`Self::on_unmount`] to unsubscribe the dirty-mark
    /// callback.
    fade_subscription: Option<ListenerHandle>,
    #[cfg(test)]
    lifecycle_probe: Option<BarrierLifecycleProbe>,
    dirty: DirtyFlags,
}

#[cfg(test)]
#[derive(Clone)]
struct BarrierLifecycleProbe {
    mounts: Arc<std::sync::atomic::AtomicUsize>,
    unmounts: Arc<std::sync::atomic::AtomicUsize>,
}

#[cfg(test)]
thread_local! {
    static BARRIER_LIFECYCLE_PROBE: std::cell::RefCell<Option<BarrierLifecycleProbe>> =
        const { std::cell::RefCell::new(None) };
}

/// Installs per-thread lifecycle counters for barriers constructed by a unit
/// test. The guard prevents instrumentation from leaking into another test
/// when the worker thread is reused.
#[cfg(test)]
pub(crate) fn install_barrier_lifecycle_probe(
    mounts: Arc<std::sync::atomic::AtomicUsize>,
    unmounts: Arc<std::sync::atomic::AtomicUsize>,
) -> BarrierLifecycleProbeGuard {
    BARRIER_LIFECYCLE_PROBE.with(|slot| {
        let prior = slot.replace(Some(BarrierLifecycleProbe { mounts, unmounts }));
        assert!(prior.is_none(), "barrier lifecycle probe already installed");
    });
    BarrierLifecycleProbeGuard
}

#[cfg(test)]
pub(crate) struct BarrierLifecycleProbeGuard;

#[cfg(test)]
impl Drop for BarrierLifecycleProbeGuard {
    fn drop(&mut self) {
        BARRIER_LIFECYCLE_PROBE.with(|slot| {
            slot.borrow_mut().take();
        });
    }
}

impl BarrierElement {
    /// Construct a barrier with the given backdrop color (or `None` for
    /// barriers that block clicks but draw no scrim). Defaults to
    /// dismissing on Esc; use [`with_dismiss_on_escape`](Self::with_dismiss_on_escape)
    /// to opt out per modal.
    #[allow(dead_code)]
    pub fn new(backdrop_color: Option<Color>, dismiss_on_backdrop: bool) -> Self {
        Self::with_dismiss_on_escape(backdrop_color, dismiss_on_backdrop, true)
    }

    /// Construct a barrier with explicit Esc-dismiss policy.
    #[allow(dead_code)]
    pub fn with_dismiss_on_escape(
        backdrop_color: Option<Color>,
        dismiss_on_backdrop: bool,
        dismiss_on_escape: bool,
    ) -> Self {
        Self {
            id: ElementId::new(),
            backdrop_color,
            press_started: false,
            dismiss_requested: false,
            dismiss_on_backdrop,
            dismiss_on_escape,
            phase: BarrierPhase::Active,
            fade_tween: Arc::new(Tween::new(1.0, 1.0)),
            fade_controller: None,
            fade_animation: None,
            fade_subscription: None,
            #[cfg(test)]
            lifecycle_probe: BARRIER_LIFECYCLE_PROBE.with(|slot| slot.borrow().clone()),
            dirty: DirtyFlags::default(),
        }
    }

    /// Current alpha. Returns `1.0` before [`Self::on_mount`] runs.
    #[inline]
    fn fade_value(&self) -> f32 {
        self.fade_animation
            .as_ref()
            .map_or_else(|| self.fade_tween.end(), |anim| anim.value())
    }

    /// Begin the exit transition. The same `transaction` passed to the
    /// content element's `begin_removal_transition` should be passed here so
    /// the scrim and content fade on the same timing.
    ///
    /// `_now` keeps the layer's exit bookkeeping on one frame timestamp; the
    /// push-based controller does not sample it directly.
    #[allow(dead_code)] // Driven by `OverlayLayerElement::dismiss_with_transaction`.
    pub fn begin_exit(&mut self, transaction: Transaction, _now: Instant) {
        self.phase = BarrierPhase::Exiting;
        let tx = transition_transaction(transaction);
        let animation = tx.effective_animation(AnimationChannel::Opacity);
        let current = self.fade_value();
        self.fade_tween.retarget(current, 0.0);
        match (&self.fade_controller, animation) {
            (Some(controller), Some(animation)) => {
                controller.set_value(0.0);
                controller.animate_to(1.0, animation);
            }
            (Some(controller), None) => controller.set_value(1.0),
            (None, _) => {}
        }
        self.dirty.mark_rebuild();
    }

    /// `true` once the exit transition has settled at zero alpha.
    ///
    /// `_now` is the layer's frame timestamp. Completion itself is
    /// push-updated by the controller, so no time sampling is needed here.
    #[allow(dead_code)] // Polled by `OverlayLayerElement::prune_completed_removals`.
    pub fn exit_complete(&self, _now: Instant) -> bool {
        self.phase == BarrierPhase::Exiting
            && self
                .fade_controller
                .as_ref()
                .is_none_or(|controller| !controller.is_animating())
    }

    /// Drain the dismiss-requested flag. Returns `true` when a complete
    /// press+release sequence was observed on the barrier and the
    /// `dismiss_on_backdrop` option is enabled.
    #[allow(dead_code)] // Drained by the declarative integration.
    pub fn take_dismiss_requested(&mut self) -> bool {
        std::mem::take(&mut self.dismiss_requested)
    }

    /// Read the dismiss-requested flag without clearing it.
    #[allow(dead_code)] // Used by tests and the integration layer.
    pub fn dismiss_requested(&self) -> bool {
        self.dismiss_requested
    }

    /// Cancel any in-flight press tracking. Called by the router when a
    /// pointer event resolves to the modal *content* (not the barrier);
    /// without this, a press on the backdrop followed by a drag-into-
    /// content release leaves the press flag set and a later release on
    /// the barrier would be misread as a dismiss.
    #[allow(dead_code)]
    pub fn cancel_press(&mut self) {
        self.press_started = false;
    }

    /// Read the configured backdrop colour. Used by the layer's
    /// `sync_barrier` when applying new configuration to an existing
    /// barrier without disturbing press/exit runtime state.
    #[inline]
    #[allow(dead_code)]
    pub fn backdrop_color(&self) -> Option<Color> {
        self.backdrop_color
    }

    /// Update the configured backdrop color (e.g. theme change). Marks the
    /// barrier dirty so the next render walk repaints.
    #[allow(dead_code)]
    pub fn set_backdrop_color(&mut self, color: Option<Color>) {
        if self.backdrop_color != color {
            self.backdrop_color = color;
            self.dirty.mark_rebuild();
        }
    }

    /// Read the dismiss-on-backdrop policy.
    #[inline]
    #[allow(dead_code)]
    pub fn dismiss_on_backdrop(&self) -> bool {
        self.dismiss_on_backdrop
    }

    /// Update the dismiss-on-backdrop policy (e.g. modal kind change).
    #[allow(dead_code)]
    pub fn set_dismiss_on_backdrop(&mut self, dismiss: bool) {
        self.dismiss_on_backdrop = dismiss;
    }

    /// Read the dismiss-on-escape policy. Used by the router before
    /// programmatically flipping `dismiss_requested` so opted-out modals
    /// don't dismiss on Esc.
    #[inline]
    #[allow(dead_code)]
    pub fn dismiss_on_escape(&self) -> bool {
        self.dismiss_on_escape
    }

    /// Update the dismiss-on-escape policy (e.g. modal kind change).
    #[allow(dead_code)]
    pub fn set_dismiss_on_escape(&mut self, dismiss: bool) {
        self.dismiss_on_escape = dismiss;
    }

    /// Programmatically flip `dismiss_requested` so the next
    /// `process_overlay_dismiss_requests` pass dismisses this overlay.
    /// Used by the router for Esc-to-dismiss; backdrop clicks set the
    /// flag through `on_event` instead.
    #[allow(dead_code)]
    pub fn request_dismiss(&mut self) {
        self.dismiss_requested = true;
    }
}

impl Element for BarrierElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Full-window fill: take the bounded extent on each axis (zero on
        // unbounded axes), then clamp to the incoming constraints.
        let desired = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        if let Some(color) = self.backdrop_color {
            // Skip the draw call entirely once fully faded out; saves a
            // subpixel-stepped rect that wouldn't paint anyway.
            let alpha = self.fade_value();
            if alpha <= 0.0 {
                return;
            }
            let faded = if alpha >= 1.0 {
                color
            } else {
                color.with_alpha_factor(alpha)
            };
            let bounds = Rect::new(crate::layout::Point::ZERO, size);
            ctx.draw_rect(bounds, &crate::render::BoxStyle::new().fill(faded));
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        Some(CursorStyle::Default)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn participates_in_pointer_signals(&self) -> bool {
        true
    }

    fn occludes_pointer_signals(&self) -> bool {
        true
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl Focusable for BarrierElement {
    fn focus_behavior(&self) -> FocusBehavior {
        // The barrier scopes Tab traversal: focus targets above the
        // barrier in the unified spatial-index walk are excluded so
        // keyboard focus stays trapped inside the modal subtree.
        FocusBehavior::ScopeRoot
    }
}

impl Lifecycle for BarrierElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        #[cfg(test)]
        if let Some(probe) = &self.lifecycle_probe {
            probe
                .mounts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let scheduler = Arc::clone(ctx.scheduler());
        // `Lane::Paint`: backdrop alpha is consumed only during paint, so
        // its controller never requests geometry work.
        let controller = AnimationController::new(
            &scheduler,
            crate::frame::Lane::Paint,
            crate::frame::Activity::Essential,
        );
        let animation: Arc<dyn Animation<f32>> =
            Arc::clone(&self.fade_tween).animate(controller.animation());
        // Paint-only subscription (ADR-032 / audit H9): the alpha is
        // consumed solely in `render()`, so a fade tick repaints from the
        // retained primitive cache — never recompose/reconcile/layout.
        self.fade_subscription = ctx.observe(&animation, crate::frame::Lane::Paint);
        self.fade_controller = Some(controller);
        self.fade_animation = Some(animation);
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        #[cfg(test)]
        if let Some(probe) = &self.lifecycle_probe {
            probe
                .unmounts
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        // Dropping the controller stops its ticker; dropping the
        // subscription unregisters the dirty-mark listener.
        self.fade_subscription = None;
        self.fade_animation = None;
        self.fade_controller = None;
    }
}

impl EventHandler for BarrierElement {
    fn on_pointer_signal(&mut self, _event: &PointerSignalEvent, _bounds: Rect) -> EventOutcome {
        // Absorb wheel/trackpad scroll over the backdrop so it never
        // reaches content behind the modal.
        EventOutcome::handled()
    }

    fn on_pointer_gesture(&mut self, _event: &PointerGestureEvent, _bounds: Rect) -> EventOutcome {
        // Absorb stateful trackpad pan/zoom over the backdrop.
        EventOutcome::handled()
    }

    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, _bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseButton {
                button: crate::input::MouseButton::Left,
                pressed: true,
                ..
            } => {
                self.press_started = true;
                EventOutcome::handled()
            }
            InputEvent::MouseButton {
                button: crate::input::MouseButton::Left,
                pressed: false,
                ..
            } => {
                if self.press_started && self.dismiss_on_backdrop {
                    self.dismiss_requested = true;
                }
                self.press_started = false;
                EventOutcome::handled()
            }
            InputEvent::MouseMoved { .. }
            | InputEvent::PointerEntered { .. }
            | InputEvent::MouseLeft { .. }
            | InputEvent::MouseButton { .. } => EventOutcome::handled(),
            // Non-positional events (keyboard, focus) never target the
            // barrier — they go to the modal's focused content element.
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::animation::AnimationSpec;
    use crate::component::EventTimestamp;
    use crate::input::MouseButton;

    fn left_press() -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x: 0.0,
            y: 0.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    fn left_release() -> InputEvent {
        InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: false,
            x: 0.0,
            y: 0.0,
            modifiers: crate::input::Modifiers::default(),
            timestamp: EventTimestamp::now(),
        }
    }

    #[test]
    fn press_release_on_barrier_requests_dismiss_when_enabled() {
        let mut barrier = BarrierElement::new(None, true);
        assert_eq!(
            barrier.on_event(&left_press(), &EventContext::test_default(), Rect::ZERO),
            EventOutcome::handled()
        );
        assert!(!barrier.dismiss_requested());
        assert_eq!(
            barrier.on_event(&left_release(), &EventContext::test_default(), Rect::ZERO),
            EventOutcome::handled()
        );
        assert!(barrier.dismiss_requested());
    }

    #[test]
    fn press_release_does_not_request_dismiss_when_disabled() {
        let mut barrier = BarrierElement::new(None, false);
        barrier.on_event(&left_press(), &EventContext::test_default(), Rect::ZERO);
        barrier.on_event(&left_release(), &EventContext::test_default(), Rect::ZERO);
        assert!(!barrier.dismiss_requested());
    }

    #[test]
    fn release_without_preceding_press_does_not_request_dismiss() {
        // Press started inside modal content (not the barrier), then the
        // pointer slid out and released on the backdrop. The barrier
        // never saw the press, so it must not treat the release as a
        // dismiss.
        let mut barrier = BarrierElement::new(None, true);
        barrier.on_event(&left_release(), &EventContext::test_default(), Rect::ZERO);
        assert!(!barrier.dismiss_requested());
    }

    #[test]
    fn take_dismiss_requested_drains_the_flag() {
        let mut barrier = BarrierElement::new(None, true);
        barrier.on_event(&left_press(), &EventContext::test_default(), Rect::ZERO);
        barrier.on_event(&left_release(), &EventContext::test_default(), Rect::ZERO);
        assert!(barrier.take_dismiss_requested());
        assert!(!barrier.dismiss_requested());
    }

    #[test]
    fn cursor_style_at_returns_default() {
        let barrier = BarrierElement::new(None, true);
        assert_eq!(
            barrier.cursor_style_at(Point::ZERO, Rect::ZERO),
            Some(CursorStyle::Default)
        );
    }

    #[test]
    fn positional_events_are_handled_to_block_user_view() {
        let mut barrier = BarrierElement::new(None, false);
        let move_event = InputEvent::MouseMoved {
            x: 10.0,
            y: 10.0,
            timestamp: EventTimestamp::now(),
        };
        assert_eq!(
            barrier.on_event(&move_event, &EventContext::test_default(), Rect::ZERO),
            EventOutcome::handled()
        );
    }

    #[test]
    fn fresh_barrier_renders_at_full_alpha_and_is_not_exiting() {
        let barrier = BarrierElement::new(Some(Color::rgba(0, 0, 0, 0x99)), true);
        let now = Instant::now();
        assert!((barrier.fade_value() - 1.0).abs() < f32::EPSILON);
        assert!(!barrier.exit_complete(now));
    }

    #[test]
    fn begin_exit_marks_phase_and_retargets_tween_endpoints() {
        // The fade is push-based so its actual `0 → 1` progression is
        // tested end-to-end through the kui-test harness (overlay
        // pruning regression tests). Here we only verify that
        // `begin_exit` retargets the tween from the current alpha to
        // zero and flips the phase — i.e. the local wiring is correct.
        let mut barrier = BarrierElement::new(Some(Color::rgba(0, 0, 0, 0x99)), true);
        let now = Instant::now();
        barrier.begin_exit(Transaction::default(), now);

        assert_eq!(barrier.phase, BarrierPhase::Exiting);
        assert!((barrier.fade_tween.begin() - 1.0).abs() < f32::EPSILON);
        assert!(barrier.fade_tween.end().abs() < f32::EPSILON);
    }

    #[tokio::test]
    async fn barrier_resolves_as_opacity_not_motion() {
        use std::time::Duration;

        use crate::animation::{AnimationClock, AnimationPolicy, FakeAnimationClock};
        use crate::lifecycle::MountContext;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (redraw_tx, _redraw_rx) = tokio::sync::mpsc::channel(8);
        let scheduler = SchedulerBinding::new(clock, redraw_tx);
        let mut mount_ctx = MountContext::new(tokio::runtime::Handle::current(), scheduler.clone());
        let mut barrier = BarrierElement::new(Some(Color::rgba(0, 0, 0, 0x99)), true);
        barrier.on_mount(&mut mount_ctx);
        barrier.begin_exit(
            Transaction::animated(AnimationSpec::linear(Duration::from_millis(300)))
                .with_policy(AnimationPolicy::ReducedMotion),
            t0,
        );

        assert!(
            barrier
                .fade_controller
                .as_ref()
                .is_some_and(AnimationController::is_animating),
            "reduced-motion opacity receives a courtesy fade instead of a motion snap"
        );
        scheduler.handle_begin_frame(t0);
        scheduler.handle_post_frame_callbacks();
        scheduler.handle_begin_frame(t0 + Duration::from_millis(50));
        scheduler.handle_post_frame_callbacks();
        assert!(
            barrier.fade_value() > 0.0 && barrier.fade_value() < 1.0,
            "courtesy opacity fade must be in flight at its midpoint"
        );
    }

    /// Audit H9: the scrim fade is a render-only animation (`Lane::Paint`;
    /// the alpha is consumed solely in `render()`), so every fade
    /// tick must mark the barrier **paint-only**, never rebuild-dirty.
    /// Routing the tick through the rebuild dirty set runs recompose +
    /// reconcile + layout per frame of a 150-300 ms fade — ~15-35 full
    /// recomposes per modal open/close for a value layout never reads.
    #[tokio::test]
    async fn fade_tick_marks_paint_only_not_rebuild() {
        use std::time::Duration;

        use crate::animation::{AnimationClock, FakeAnimationClock};
        use crate::lifecycle::MountContext;
        use crate::reactive::DirtyRegistry;
        use crate::scheduler::SchedulerBinding;

        let t0 = Instant::now();
        let clock = Arc::new(FakeAnimationClock::new(t0)) as Arc<dyn AnimationClock>;
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let scheduler = SchedulerBinding::new(clock, tx);
        let registry = Arc::new(DirtyRegistry::with_redraw_signal(scheduler.redraw_signal()));
        let runtime = tokio::runtime::Handle::current();
        let mut mount_ctx =
            MountContext::new(runtime, scheduler.clone()).with_dirty_registry(registry.clone());

        let mut barrier = BarrierElement::new(Some(Color::rgba(0, 0, 0, 0x99)), true);
        let element_id = barrier.id;
        mount_ctx.set_current_element_id(Some(element_id));
        barrier.on_mount(&mut mount_ctx);

        // Kick off the exit fade, then drain the rebuild mark `begin_exit`
        // itself sets (one rebuild at fade START is by design — the per-tick
        // marks are what must stay off the rebuild path).
        barrier.begin_exit(
            Transaction::default()
                .with_animation(Some(AnimationSpec::linear(Duration::from_millis(300)))),
            t0,
        );
        let _ = registry.drain_all();

        // Anchor frame (lazy epoch: the fade ticker reports elapsed 0 on its
        // first fire), then advance so the value-change listener fires.
        scheduler.handle_begin_frame(t0);
        scheduler.handle_post_frame_callbacks();
        scheduler.handle_begin_frame(t0 + Duration::from_millis(150));
        scheduler.handle_post_frame_callbacks();

        // The alpha actually moved — the fade is live and wants a repaint.
        assert!(
            barrier.fade_value() < 1.0 - 1e-3,
            "exit fade must have advanced off its 1.0 start"
        );

        // ...but a render-only tick must NOT land in the rebuild dirty set
        // (which would trip `evaluate_dirty_triggers` into a full recompose).
        assert!(
            !registry.is_dirty(element_id),
            "render-only fade tick must not mark the barrier rebuild-dirty"
        );
        // It must land on the paint-only path instead.
        let paint = registry.drain_paint_only();
        assert!(
            paint.contains(&element_id),
            "render-only fade tick must mark the barrier paint-only"
        );
    }
}
