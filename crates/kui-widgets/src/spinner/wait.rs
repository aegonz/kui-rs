//! When a wait's figure shows, how strong it is and when it changes next:
//! what [`super::Spinner`] and [`super::BusyBar`] share.

use std::sync::OnceLock;
use std::time::Duration;

use kui_core::anim::{LoopSpec, LoopWave, MotionMode, PerceptualQuantum};
use kui_core::phase::PaintCx;
use kui_core::time::FrameInstant;

use crate::look::{Look, Mute};

/// How long a wait shows nothing by default: an answer sooner than this
/// draws nothing at all.
pub(super) const SHOW_AFTER: Duration = Duration::from_millis(300);
/// How long a figure takes to its full strength once it shows.
const FADE_IN: Duration = Duration::from_millis(200);

/// The whole figure's strength where motion is reduced: a slow fade down
/// and back, in steps of a twelfth of its range, so about twelve a second.
const BREATH: LoopSpec = LoopSpec::new(
    LoopWave::Cosine {
        from: 1.0,
        to: 0.45,
    },
    Duration::from_secs(2),
    PerceptualQuantum::Custom(0.55 / 12.0),
);

/// A wait's figure at one Paint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Shown {
    /// The figure's strength, 0 to 1.
    pub(super) strength: f32,
    /// Where its cycle is, below the period asked for; `None` where motion
    /// is reduced: the figure stands still.
    pub(super) at: Option<Duration>,
}

/// How a figure moves.
#[derive(Debug, Clone, Copy)]
pub(super) struct Cycle {
    /// One whole cycle.
    pub(super) period: Duration,
    /// It moves in steps this long, or at every refresh.
    pub(super) step: Option<Duration>,
}

/// The wait a figure stands for, kept in its node's body.
///
/// Its start is learned in Paint, the one phase that reads `active`, and
/// Paint may not write a cell that Paint reads, so it is no cell. It is
/// all a window built afresh would not know.
#[derive(Debug, Default)]
pub(super) struct Wait {
    since: Option<FrameInstant>,
}

impl Wait {
    /// What to draw in this Paint, and the ask for the next one: `None`
    /// while the wait is off, which asks for no Paint, and for its first
    /// `after`, which asks for one, at its end.
    pub(super) fn show(
        &mut self,
        cx: &mut PaintCx<'_>,
        look: Look,
        active: bool,
        after: Duration,
        cycle: Cycle,
    ) -> Option<Shown> {
        if !active {
            self.since = None;
            return None;
        }
        let now = cx.sample_time();
        let since = *self.since.get_or_insert(now);
        let waited = now - since;
        if waited < after {
            cx.repaint_at(since + after);
            return None;
        }
        if cx.motion_mode() != MotionMode::Full || look.muted().contains(Mute::MOTION) {
            let at = phase(now, BREATH.period);
            if let Some(next) = BREATH.next_change_after(at, 1.0) {
                cx.repaint_at(now + next);
            }
            return Some(Shown {
                strength: BREATH.sample_quantized(at, 1.0),
                at: None,
            });
        }
        // Asked for at once (no delay), it is at full strength at once.
        let strength = if after.is_zero() {
            1.0
        } else {
            ((waited - after).as_secs_f32() / FADE_IN.as_secs_f32()).min(1.0)
        };
        let mut at = phase(now, cycle.period);
        match cycle.step {
            Some(step) => {
                let into = Duration::from_nanos(nanos(at) % nanos(step));
                at -= into;
                if strength < 1.0 {
                    cx.repaint_next_frame();
                } else {
                    cx.repaint_at(now + (step - into));
                }
            }
            None => cx.repaint_next_frame(),
        }
        Some(Shown {
            strength,
            at: Some(at),
        })
    }
}

/// Where a cycle of `period` is at `now`, counted from the process's first
/// wait: every figure of a window, and one mounted later, is at the same
/// place. A `now` before that first wait (a test's clock) counts back.
fn phase(now: FrameInstant, period: Duration) -> Duration {
    static FIRST: OnceLock<FrameInstant> = OnceLock::new();
    let first = *FIRST.get_or_init(|| now);
    let period = nanos(period);
    let at = if now >= first {
        nanos(now - first) % period
    } else {
        (period - nanos(first - now) % period) % period
    };
    Duration::from_nanos(at)
}

/// `span` in nanoseconds, at most 584 years of them.
const fn nanos(span: Duration) -> u64 {
    span.as_secs()
        .saturating_mul(1_000_000_000)
        .saturating_add(span.subsec_nanos() as u64)
}
