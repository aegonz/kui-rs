//! Caret-blink and pointer-selection state machines used by `TextFieldElement`.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::component::traits::EventInvalidation;
use crate::frame::{Activity, ControlFlow, Lane};
use crate::interaction::{ElementId, SessionCtx, SessionEndReason, SessionHandler};
use crate::scheduler::{FrameRegistration, SchedulerBinding};

use super::{CARET_BLINK_ON, TextFieldElement};

/// The caret blink (ADR-047 O1): a hard 500 ms toggle, with no fades.
///
/// It is one Ambient Paint registration on the text field. Each firing
/// repaints the field at a toggle, then parks until the next toggle. Because
/// it is Ambient, the activity policy pauses it outside the key window. Focus
/// changes pause and resume it, and typing re-anchors its epoch.
pub(super) struct CaretBlinkState {
    pub(super) scheduler: Arc<SchedulerBinding>,
    epoch: Arc<Mutex<Instant>>,
    focused: AtomicBool,
    registration: FrameRegistration,
}

impl CaretBlinkState {
    pub(super) fn new(
        scheduler: &Arc<SchedulerBinding>,
        field: ElementId,
        epoch: Instant,
    ) -> Arc<Self> {
        let shared_epoch = Arc::new(Mutex::new(epoch));
        let closure_epoch = Arc::clone(&shared_epoch);
        let registration = scheduler
            .on_frame(Lane::Paint, Activity::Ambient, Some(field), move |info| {
                // The toggle after the frame's start: one inside the slot has
                // already fired this frame.
                ControlFlow::WaitUntil(next_caret_toggle(*closure_epoch.lock(), info.now))
            })
            .endless();
        registration.pause();
        Arc::new(Self {
            scheduler: Arc::clone(scheduler),
            epoch: shared_epoch,
            focused: AtomicBool::new(false),
            registration,
        })
    }

    pub(super) fn set_focused(&self, focused: bool, now: Instant) {
        if self.focused.swap(focused, Ordering::AcqRel) == focused {
            return;
        }
        if focused {
            self.registration
                .resume_at(next_caret_toggle(*self.epoch.lock(), now));
        } else {
            self.registration.pause();
        }
    }

    pub(super) fn reset(&self, now: Instant) {
        *self.epoch.lock() = now;
        if self.focused.load(Ordering::Acquire) {
            self.registration.resume_at(next_caret_toggle(now, now));
        }
    }

    /// Whether the activity policy holds the blink (a background window):
    /// the caret then shows its rest state, drawn solid.
    pub(super) fn is_resting(&self) -> bool {
        self.registration.is_resting()
    }
}

/// The first caret toggle strictly after `now`. The caret shows for the first
/// `CARET_BLINK_ON` of each period and hides for the second (ADR-047 O1).
pub(super) fn next_caret_toggle(epoch: Instant, now: Instant) -> Instant {
    let half = CARET_BLINK_ON.as_millis() as u64;
    let elapsed = now.saturating_duration_since(epoch).as_millis() as u64;
    epoch + Duration::from_millis((elapsed / half + 1) * half)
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
mod caret_tests {
    use super::*;
    use crate::frame::{ActivityState, FOREGROUND, FrameKind};
    use crate::scheduler::frame_info_at;

    #[test]
    fn the_next_toggle_is_the_next_500ms_boundary() {
        let epoch = Instant::now();
        let at = |ms: u64| epoch + Duration::from_millis(ms);
        assert_eq!(next_caret_toggle(epoch, at(0)), at(500));
        assert_eq!(next_caret_toggle(epoch, at(499)), at(500));
        assert_eq!(next_caret_toggle(epoch, at(500)), at(1000));
        assert_eq!(next_caret_toggle(epoch, at(2530)), at(3000));
    }

    /// F-1: a toggle inside a slot fires in the frame that starts at it, and
    /// the caret then parks on the toggle after that frame's start. Parked
    /// on the first toggle after V(k), which is the one that just fired, it
    /// would fire again in the next slot and repaint for nothing.
    #[test]
    fn a_toggle_inside_a_slot_fires_once_and_parks_on_the_next() {
        let h = crate::test_redraw::test_redraw_harness();
        let field = ElementId::new();
        let t0 = h.scheduler.current_frame_time();
        let caret = CaretBlinkState::new(&h.scheduler, field, t0);
        caret.set_focused(true, t0);
        let toggle = t0 + Duration::from_millis(500);
        let fired = h
            .scheduler
            .fire_mid_slot(toggle - Duration::from_millis(3), toggle);
        assert_eq!(
            fired.paint_targets,
            vec![field],
            "the frame that starts at the toggle repaints the caret"
        );
        assert_eq!(
            h.scheduler.next_wake(),
            Some(toggle + Duration::from_millis(500)),
            "the caret parks on the next toggle"
        );
    }

    /// ADR-047 O1 and V1-D17: the caret repaints its field once per 500 ms
    /// toggle, only while focused, and only in the key window.
    #[test]
    fn the_caret_repaints_at_each_toggle_only_in_the_key_window() {
        let h = crate::test_redraw::test_redraw_harness();
        let field = ElementId::new();
        let t0 = h.scheduler.current_frame_time();
        let caret = CaretBlinkState::new(&h.scheduler, field, t0);
        assert!(
            h.scheduler
                .fire_at(t0 + Duration::from_millis(500))
                .is_empty(),
            "an unfocused caret never fires"
        );
        caret.set_focused(true, t0);
        assert!(
            h.scheduler
                .fire_at(t0 + Duration::from_millis(100))
                .paint_targets
                .is_empty(),
            "nothing fires between toggles"
        );
        let fired = h.scheduler.fire_at(t0 + Duration::from_millis(500));
        assert_eq!(fired.paint_targets, vec![field]);
        assert_eq!(h.scheduler.next_wake(), Some(t0 + Duration::from_secs(1)));
        let background = ActivityState {
            key: false,
            ..FOREGROUND
        };
        let fire_background = |ms: u64| {
            h.scheduler.fire(
                &frame_info_at(
                    0,
                    t0 + Duration::from_millis(ms),
                    Duration::from_micros(8_333),
                    FrameKind::Animation,
                ),
                &background,
            )
        };
        assert_eq!(
            fire_background(1000).paint_targets,
            vec![field],
            "entering the pause repaints the caret once, drawn solid (rest state)"
        );
        assert!(caret.is_resting());
        assert!(
            fire_background(1500).paint_targets.is_empty(),
            "the Ambient caret pauses outside the key window"
        );
        assert_eq!(h.scheduler.next_wake(), None);
    }
}
