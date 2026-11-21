//! A window's drawables after a rest (F-142, R2T): fewer queued drawables
//! for a burst's first frames, its display's count again from its ninth.
//!
//! A window whose display wants more than [`REST_DRAWABLES`] drawables (the
//! 165 Hz DELL wants three, [`kui_frame::PaceDisplay::drawables`]) gets
//! [`REST_DRAWABLES`] after a rest: no present call for
//! [`kui_frame::GRID_MAX_GAP_PERIODS`] refreshes. Its display's count comes
//! back straight after the burst's [`RISE_AFTER_CALLS`]-th present call, so
//! the burst's frame [`RISE_AFTER_CALLS`] (from 0) is the first acquired
//! with it. No repeat moves the count.
//!
//! Plan 3 (2026-11-20, the DELL, first light's own arm against the base,
//! with F-155's move off) measured:
//! - **The head:** the burst's first 10 frames reached the glass 1.05
//!   refreshes sooner (c2g p50 1.755 against 2.802 T).
//! - **The steady part:** it held the base's repeats once ambient compositor
//!   stretches were set apart by the rule of record. That rule sets apart
//!   episodes of 3 or more repeats under 0.1 s apart, starting more than 1 s
//!   after burst frame 8, with normal frames, in both arms: 83 against 92
//!   repeats. The full reads are in the PR and `pace4/plan3-attribution.md`.
//! - **The configures:** every rise came after the 8th call, its configure
//!   0.078 ms at p50 and 0.872 ms at most. The arm's drop sat inside the
//!   acquire, after the first frame's work was submitted, and took 3.3 ms at
//!   p50 (6.3 ms at most). Here it comes before anything is built, which
//!   no window has measured yet.
//!
//! **Windowed only.** A full-screen window keeps its display's count: on
//! the direct-to-display path the display holds one drawable on the glass
//! and one queued, so with two every acquire waits for the next flip
//! (F-166: the DELL ran at 53 % of its rate, every frame waiting about 3 ms).
//!
//! The loop drops the count before it plans the burst's first frame, so the
//! configure's time is not in that frame's acquire wait, which kui-frame's
//! pacing rule 7 reads to tell a held drawable from a build that overran.

use std::time::{Duration, Instant};

use kui_frame::GRID_MAX_GAP_PERIODS;

/// The drawables a window gets after a rest.
pub const REST_DRAWABLES: u32 = 2;

/// The burst's present calls after which its display's count comes back.
pub const RISE_AFTER_CALLS: u32 = 8;

/// A window's drawable count across rests. See the module doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestDrawables {
    /// The count the window's display wants (0: no display yet).
    steady: u32,
    /// The count the layer was last configured with.
    layer: u32,
    /// No present call for this long is a rest.
    idle: Duration,
    /// The last present call's return.
    last_call: Option<Instant>,
    /// Present calls since the newest rest.
    calls: u32,
    /// The window is full screen.
    full_screen: bool,
}

impl Default for RestDrawables {
    fn default() -> Self {
        Self::new()
    }
}

impl RestDrawables {
    /// No display yet: nothing moves.
    pub const fn new() -> Self {
        Self {
            steady: 0,
            layer: 0,
            idle: Duration::ZERO,
            last_call: None,
            calls: 0,
            full_screen: false,
        }
    }

    /// The window's display wants `steady` drawables and refreshes every
    /// `period`; the layer was configured with `steady`.
    pub fn follow(&mut self, steady: u32, period: Duration) {
        self.steady = steady;
        self.layer = steady;
        self.idle = period.saturating_mul(u32::try_from(GRID_MAX_GAP_PERIODS).unwrap_or(u32::MAX));
    }

    /// A frame is about to be planned at `now`: the count to configure
    /// first, if any. After a rest the burst counts its calls from 0.
    pub fn before_frame(&mut self, now: Instant) -> Option<u32> {
        let rested = self
            .last_call
            .is_some_and(|call| now.saturating_duration_since(call) > self.idle);
        if !rested {
            return None;
        }
        self.calls = 0;
        self.last_call = None;
        let rest = self.rest();
        (self.layer != rest).then(|| self.configured(rest))
    }

    /// A present call returned at `called`: the count to configure now,
    /// straight after it (the burst's [`RISE_AFTER_CALLS`]-th call).
    pub fn called(&mut self, called: Instant) -> Option<u32> {
        self.last_call = Some(called);
        self.calls = self.calls.saturating_add(1);
        (self.calls == RISE_AFTER_CALLS && self.layer != self.steady)
            .then(|| self.configured(self.steady))
    }

    /// The window entered (`true`) or left full screen: the count to
    /// configure now. Full screen takes the display's count at once.
    pub fn set_full_screen(&mut self, full_screen: bool) -> Option<u32> {
        self.full_screen = full_screen;
        (full_screen && self.layer != self.steady).then(|| self.configured(self.steady))
    }

    /// The count the layer was last configured with.
    pub const fn layer(&self) -> u32 {
        self.layer
    }

    /// The count after a rest: [`REST_DRAWABLES`] for a windowed window
    /// whose display wants more, the display's count otherwise.
    const fn rest(&self) -> u32 {
        if self.full_screen || self.steady <= REST_DRAWABLES {
            self.steady
        } else {
            REST_DRAWABLES
        }
    }

    const fn configured(&mut self, count: u32) -> u32 {
        self.layer = count;
        count
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DELL_PERIOD: Duration = Duration::from_nanos(6_060_606);
    const REST: Duration = Duration::from_secs(2);

    fn dell() -> RestDrawables {
        let mut rest = RestDrawables::new();
        rest.follow(3, DELL_PERIOD);
        rest
    }

    /// `n` frames a refresh apart from `at`: what each frame's plan and
    /// call configured, as (frame, count, after its call).
    fn burst(rest: &mut RestDrawables, at: &mut Instant, n: u32) -> Vec<(u32, u32, bool)> {
        let mut moves = Vec::new();
        for frame in 0..n {
            if let Some(count) = rest.before_frame(*at) {
                moves.push((frame, count, false));
            }
            if let Some(count) = rest.called(*at) {
                moves.push((frame, count, true));
            }
            *at += DELL_PERIOD;
        }
        moves
    }

    /// The first burst keeps the display's count (no rest before it); a
    /// rest gives the next burst two, and three come back straight after
    /// its 8th call (frame 7 from 0), so frame 8 is the first with them.
    #[test]
    fn a_rest_drops_to_two_and_the_eighth_call_brings_three_back() {
        let mut rest = dell();
        let mut at = Instant::now();
        assert_eq!(burst(&mut rest, &mut at, 20), [], "no rest before it");
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 20), [(0, 2, false), (7, 3, true)]);
        assert_eq!(rest.layer(), 3);
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 9), [(0, 2, false), (7, 3, true)]);
    }

    /// A gap up to the grid's longest is no rest; one past it is.
    #[test]
    fn a_rest_is_a_gap_past_the_grids_longest() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 3);
        let idle = DELL_PERIOD * 8;
        // The next frame comes `idle` after the last call.
        at += idle - DELL_PERIOD;
        assert_eq!(burst(&mut rest, &mut at, 1), [], "8 refreshes: no rest");
        at += idle;
        assert_eq!(burst(&mut rest, &mut at, 1), [(0, 2, false)], "past 8");
    }

    /// A burst that ends before its 8th call keeps two; the next rest
    /// configures nothing (already two) and the next burst counts its
    /// calls from 0 again.
    #[test]
    fn a_short_burst_keeps_two_and_the_next_burst_counts_from_zero() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 3);
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 5), [(0, 2, false)]);
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 10), [(7, 3, true)]);
    }

    /// A display that wants two (the LG, the panel) never moves.
    #[test]
    fn a_display_that_wants_two_never_moves() {
        let mut rest = RestDrawables::new();
        rest.follow(2, Duration::from_nanos(13_333_333));
        let mut at = Instant::now();
        for _ in 0..3 {
            assert_eq!(burst(&mut rest, &mut at, 12), []);
            at += REST;
        }
    }

    /// Full screen keeps the display's count: entering it at two gives
    /// three at once, no rest drops it while it lasts, and after it the
    /// next rest drops again.
    #[test]
    fn full_screen_keeps_the_displays_count() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 3);
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 4), [(0, 2, false)]);
        assert_eq!(rest.set_full_screen(true), Some(3), "at once");
        assert_eq!(
            burst(&mut rest, &mut at, 10),
            [],
            "its 8th call: already three"
        );
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 10), [], "a rest in full screen");
        assert_eq!(rest.set_full_screen(false), None, "leaving moves nothing");
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 10), [(0, 2, false), (7, 3, true)]);
    }

    /// A display move takes the new display's count and drops nothing by
    /// itself; no display at all moves nothing.
    #[test]
    fn a_display_move_takes_its_count() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 3);
        at += REST;
        burst(&mut rest, &mut at, 4);
        assert_eq!(rest.layer(), 2);
        rest.follow(2, Duration::from_nanos(13_333_333));
        assert_eq!(rest.layer(), 2);
        rest.follow(3, DELL_PERIOD);
        assert_eq!(rest.layer(), 3, "configured with the display's count");
        assert_eq!(burst(&mut rest, &mut at, 10), []);

        let mut none = RestDrawables::new();
        let mut at = Instant::now();
        burst(&mut none, &mut at, 3);
        at += REST;
        assert_eq!(burst(&mut none, &mut at, 10), [], "no display");
    }
}
