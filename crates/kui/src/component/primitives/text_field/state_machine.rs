//! Caret-blink + pointer-selection state machines used by `TextFieldElement`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::component::traits::EventInvalidation;
use crate::interaction::{SessionCtx, SessionEndReason, SessionHandler};
use crate::scheduler::{SchedulerBinding, TimerTask};

use super::{CARET_BLINK_FADE, CARET_BLINK_ON, CARET_BLINK_PERIOD, TextFieldElement};

/// State backing the caret-blink wake schedule. Held inside `Arc` so the
/// spawned blink task can capture a `Weak` reference without pinning the
/// element after unmount.
///
/// The state machine has four phases inside a `CARET_BLINK_PERIOD` cycle:
///
/// * Solid — alpha = 1.0, no redraws needed until the fade-out window.
/// * Fading out — alpha ramps 1→0 over `CARET_BLINK_FADE`; wake at frame
///   cadence so the fade renders smoothly.
/// * Off — alpha = 0.0, no redraws needed until the fade-in window.
/// * Fading in — symmetric to fade-out.
///
/// Implemented as a single long-running tokio task driven by
/// `tokio::time::sleep`: each iteration computes the next phase boundary,
/// sleeps for that delay, then pings `SchedulerBinding::schedule_frame`
/// so the renderer redraws with the new alpha. A naive implementation
/// would register a continuous [`Ticker`] for the whole focused
/// lifetime, but that pins the host loop to `frame_interval` cadence
/// regardless of whether alpha is actually changing. The
/// `tokio::time::sleep`-based loop collapses the idle phases back to
/// zero rebuilds.
///
/// Focus toggles (`set_focused`) and typing (`reset`) drop the live
/// task and respawn a fresh one with the new epoch — abort-on-drop
/// gives us cancel-pending-sleep semantics for free.
pub(super) struct CaretBlinkState {
    pub(super) scheduler: Arc<SchedulerBinding>,
    runtime: tokio::runtime::Handle,
    /// AnimationSpec-time epoch the alpha cycle is computed relative to.
    /// Updated by `reset_blink` on focus changes / typing.
    epoch: parking_lot::Mutex<Instant>,
    /// Mirrors `FocusState::is_focused()` so the spawned task can
    /// short-circuit without re-entering the focus binding.
    focused: AtomicBool,
    task: parking_lot::Mutex<Option<TimerTask>>,
}

impl CaretBlinkState {
    pub(super) fn new(
        scheduler: Arc<SchedulerBinding>,
        runtime: tokio::runtime::Handle,
        epoch: Instant,
    ) -> Arc<Self> {
        Arc::new(Self {
            scheduler,
            runtime,
            epoch: parking_lot::Mutex::new(epoch),
            focused: AtomicBool::new(false),
            task: parking_lot::Mutex::new(None),
        })
    }

    pub(super) fn set_focused(self: &Arc<Self>, focused: bool, now: Instant) {
        let was = self.focused.swap(focused, Ordering::AcqRel);
        if was == focused {
            return;
        }
        if focused {
            self.respawn_task(now);
        } else {
            // Drop aborts the in-flight task.
            *self.task.lock() = None;
        }
    }

    pub(super) fn reset(self: &Arc<Self>, now: Instant) {
        *self.epoch.lock() = now;
        if self.focused.load(Ordering::Acquire) {
            self.respawn_task(now);
        }
    }

    /// Drop any in-flight blink task and spawn a fresh one. The new
    /// task loops, sleeping for one phase boundary at a time, pinging
    /// `schedule_frame` after each wake. Exits when the element is
    /// unmounted (the captured `Weak` fails to upgrade) or focus is
    /// lost (the task is dropped from outside).
    ///
    /// `wake` is re-anchored to `Instant::now()` after every sleep so
    /// per-cycle `tokio::time::sleep` slack does not accumulate. The
    /// renderer reads `Instant::now()` at frame entry to compute alpha
    /// (`WindowTask::render_frame` → `set_animation_time`); sampling the
    /// same clock here keeps the wake schedule in lockstep with the
    /// rendered cycle position. An earlier virtual-clock implementation
    /// (`wake += delay`) silently drifted out of phase under load,
    /// producing visible blink jitter and clipped fade windows.
    fn respawn_task(self: &Arc<Self>, now: Instant) {
        let weak = Arc::downgrade(self);
        let task = TimerTask::spawn(&self.runtime, async move {
            let mut wake = now;
            loop {
                let Some(state) = weak.upgrade() else { return };
                if !state.focused.load(Ordering::Acquire) {
                    return;
                }
                let epoch = *state.epoch.lock();
                let frame_interval = state.scheduler.frame_interval();
                let scheduler = Arc::clone(&state.scheduler);
                let delay = next_blink_wake_delay(epoch, wake, frame_interval);
                drop(state);
                tokio::time::sleep(delay).await;
                // Wake the renderer so the next frame shows the new
                // caret alpha.
                scheduler.schedule_frame();
                wake = Instant::now();
            }
        });
        *self.task.lock() = Some(task);
    }
}

/// Choose how long to wait before the next blink-driven frame. During the
/// fade windows return roughly one frame interval (smooth animation);
/// during the solid / off phases return the remaining time to the next
/// fade window (idle until then).
fn next_blink_wake_delay(epoch: Instant, now: Instant, frame_interval: Duration) -> Duration {
    let period_ms = CARET_BLINK_PERIOD.as_millis() as u64;
    let on_ms = CARET_BLINK_ON.as_millis() as u64;
    let fade_ms = CARET_BLINK_FADE.as_millis() as u64;
    let elapsed_ms = now.saturating_duration_since(epoch).as_millis() as u64;
    let cycle = elapsed_ms.checked_rem(period_ms).unwrap_or(0);
    let fade_out_start = on_ms.saturating_sub(fade_ms);
    let fade_in_start = period_ms.saturating_sub(fade_ms).max(on_ms);
    let frame_ms = (frame_interval.as_millis() as u64).max(1);

    let delay_ms = if cycle < fade_out_start {
        // Solid phase — idle until fade-out begins.
        fade_out_start - cycle
    } else if cycle < on_ms {
        // Fading out — wake roughly every frame.
        frame_ms.min(on_ms - cycle).max(1)
    } else if cycle < fade_in_start {
        // Off phase — idle until fade-in begins.
        fade_in_start - cycle
    } else {
        // Fading in — wake roughly every frame.
        frame_ms.min(period_ms - cycle).max(1)
    };
    Duration::from_millis(delay_ms)
}

/// Marker session handler for a text-field selection drag.
///
/// The selection state of interest (`selection_anchor`,
/// `selecting_with_pointer`, `pointer_selection_local_x`, …) all live
/// on [`TextFieldElement`]; this handler is a marker that resolves the
/// live element each event and calls the existing
/// `update_pointer_selection` / `finish_pointer_selection` helpers via
/// [`SessionCtx::holder_mut`]. The session itself outlives any element
/// rebuild — if the field is replaced mid-drag, `holder_mut` returns
/// `None` and the move is a no-op until POINTER_UP ends the session.
#[derive(Debug, Default)]
pub(super) struct SelectionDragHandler;

impl SessionHandler for SelectionDragHandler {
    fn on_move(&mut self, ctx: &mut SessionCtx<'_>) {
        let cursor = ctx.cursor();
        if let Some((tf, bounds)) = ctx.holder_mut::<TextFieldElement>()
            && tf.update_pointer_selection(cursor.x, bounds)
        {
            let width = tf.content_width_for_size(bounds.size);
            tf.ensure_caret_visible(width);
            ctx.invalidate(EventInvalidation::PAINT);
        }
    }

    fn on_end(&mut self, ctx: &mut SessionCtx<'_>, _reason: SessionEndReason) {
        if let Some((tf, _)) = ctx.holder_mut::<TextFieldElement>() {
            tf.finish_pointer_selection();
        }
    }
}
#[cfg(test)]
mod blink_state_tests {
    use super::*;

    fn at(offset_ms: u64) -> Instant {
        Instant::now() + Duration::from_millis(offset_ms)
    }

    fn delay(offset_ms: u64) -> Duration {
        let epoch = at(0);
        next_blink_wake_delay(epoch, epoch + Duration::from_millis(offset_ms), FRAME_16MS)
    }

    const FRAME_16MS: Duration = Duration::from_millis(16);

    #[test]
    fn solid_phase_waits_for_fade_out_start() {
        // At cycle 0ms (just typed), next wake is at fade_out_start = 420ms
        // (CARET_BLINK_ON - CARET_BLINK_FADE = 500 - 80).
        assert_eq!(delay(0), Duration::from_millis(420));
        // Halfway through the solid phase.
        assert_eq!(delay(200), Duration::from_millis(220));
        // Just before fade-out begins.
        assert_eq!(delay(419), Duration::from_millis(1));
    }

    #[test]
    fn fade_out_phase_wakes_per_frame_until_end_of_fade() {
        // Entering fade-out at 420ms — wake at ~one frame interval.
        assert_eq!(delay(420), Duration::from_millis(16));
        // Late in the fade window: clamped to the remaining ms.
        assert_eq!(delay(490), Duration::from_millis(10));
        assert_eq!(delay(499), Duration::from_millis(1));
    }

    #[test]
    fn off_phase_waits_for_fade_in_start() {
        // Immediately after fade-out completes: idle until fade-in (920ms).
        assert_eq!(delay(500), Duration::from_millis(420));
        // Halfway through the off phase.
        assert_eq!(delay(700), Duration::from_millis(220));
        // Just before fade-in starts.
        assert_eq!(delay(919), Duration::from_millis(1));
    }

    #[test]
    fn fade_in_phase_wakes_per_frame_until_cycle_end() {
        assert_eq!(delay(920), Duration::from_millis(16));
        assert_eq!(delay(990), Duration::from_millis(10));
        assert_eq!(delay(999), Duration::from_millis(1));
    }

    #[test]
    fn cycle_wraps_around_period() {
        // Second cycle starts at 1000ms — back to solid phase.
        assert_eq!(delay(1000), Duration::from_millis(420));
        // 1200ms = 200ms into the second cycle.
        assert_eq!(delay(1200), Duration::from_millis(220));
    }

    #[test]
    fn frame_interval_caps_fade_wake_delays() {
        // A 4ms frame interval (e.g. 240 Hz display) tightens the fade
        // wakes accordingly.
        let epoch = at(0);
        let d = next_blink_wake_delay(
            epoch,
            epoch + Duration::from_millis(420),
            Duration::from_millis(4),
        );
        assert_eq!(d, Duration::from_millis(4));
    }

    // The wake-loop in `respawn_task` re-anchors `wake` to `Instant::now()`
    // after every `tokio::time::sleep`, which means a single overshoot may
    // hand `next_blink_wake_delay` a `now` that lands past the originally
    // targeted phase boundary. The following cases pin down that the helper
    // recovers cleanly — it always returns the delay to the *next real*
    // phase boundary from wherever `now` actually lands.
    //
    // A previous virtual-clock implementation (`wake += delay`) did not
    // overshoot but silently drifted out of phase with `Instant::now()`,
    // producing visible blink jitter. These tests document the recovery
    // contract the corrected caller depends on.

    #[test]
    fn overshooting_fade_out_into_off_phase_idles_until_fade_in() {
        // Scheduler aimed to wake mid-fade-out but tokio overslept by 30ms,
        // landing at cycle 530ms (30ms into the off phase). The next wake
        // must idle for the remaining 390ms until fade-in begins at 920ms.
        assert_eq!(delay(530), Duration::from_millis(390));
    }

    #[test]
    fn overshooting_off_phase_into_fade_in_wakes_per_frame() {
        // Scheduler aimed for fade-in start (920ms) but tokio overslept by
        // 15ms, landing 15ms into the fade-in window. The next wake must
        // resume frame-cadence wakes against the remaining fade window.
        assert_eq!(delay(935), Duration::from_millis(16));
    }

    #[test]
    fn overshooting_into_next_cycle_returns_solid_phase_idle() {
        // Scheduler aimed for the period boundary (1000ms) but tokio
        // overslept by 30ms, landing 30ms into the next cycle's solid
        // phase. `rem_euclid` folds the overshoot into the cycle and the
        // next wake idles for 390ms (until fade-out at cycle 420ms).
        assert_eq!(delay(1030), Duration::from_millis(390));
    }

    #[test]
    fn overshooting_multiple_cycles_still_converges_via_rem_euclid() {
        // Pathological overshoot: tokio overslept by ~2.5 cycles. The
        // helper must still return a valid in-phase delay (not negative,
        // not zero, not unbounded). 2530ms = cycle 530ms (off phase) =
        // 390ms idle until fade-in.
        assert_eq!(delay(2530), Duration::from_millis(390));
    }
}
