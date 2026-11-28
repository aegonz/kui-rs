//! A window's drawables after a rest (F-142, R2T; F-188 short rests): fewer
//! queued drawables for a burst's first frames after a true rest, its
//! display's count again from its ninth.
//!
//! A window whose display wants more than [`REST_DRAWABLES`] drawables (the
//! 165 Hz DELL wants three, [`kui_frame::PaceDisplay::drawables`]) gets
//! [`REST_DRAWABLES`] after a rest longer than its drop threshold, starting
//! at [`kui_frame::GRID_MAX_GAP_PERIODS`] refreshes (about 48 ms at 165 Hz).
//! Its display's count comes back straight after the burst's
//! [`RISE_AFTER_CALLS`]-th present call, so the burst's frame
//! [`RISE_AFTER_CALLS`] (from 0) is the first acquired with it. No repeat
//! moves the count.
//!
//! # Short rests (F-188)
//!
//! In `r2v`'s short-rest arm on the 165 Hz DELL (60 ms rests between
//! 12-frame bursts, typical of typing, wheel notches and short drags),
//! `P4VS` at three drawables kept `c2g p50 = 1.202 T` with 23.1 repeats/min
//! at burst frames 1-7 and 2.0/min at frames 8 on, while dropping to two on
//! every 60 ms rest and rising after frame 7 drove `R2VS` to 105.2 and
//! 67.1 repeats/min (51 `acquire_moves` at frame 1, 40 repeats at frame 9
//! and 31 `acquire_moves` at frame 10).
//!
//! To stop drop/rise thrashing on short rests without changing long-motion
//! rests (`R2V`: 2 s still, 12 s active, −0.933 T on the first 10 frames),
//! [`RestDrawables`] learns its drop threshold from recent short-rest
//! lengths (in `(base_idle, MAX_HOLD_REST]`) kept in an inline ring of
//! [`SHORT_REST_SAMPLES`]:
//! - The threshold starts at `base_idle = GRID_MAX_GAP_PERIODS * T` (~8 T).
//! - Each short rest (`base_idle < gap <= MAX_HOLD_REST`) enters the ring
//!   and lifts the drop threshold to `max(ring) * HOLD_HEADROOM_FACTOR`,
//!   clamped to `[base_idle, MAX_HOLD_REST]`.
//! - A rest at or under the learned drop threshold holds the current
//!   drawable count (no drop) and keeps the call counter advancing so a
//!   stream of short bursts under [`RISE_AFTER_CALLS`] frames still recovers
//!   to steady drawables instead of staying stuck at two.
//! - A true long rest (`gap > MAX_HOLD_REST`, 500 ms, matching `reserve.rs`'s
//!   phase gap and 4× below `R2V`'s 2 s rest) always drops and clears the
//!   short-rest ring back to `base_idle`.
//! - Continuous steady motion without any gap above `base_idle` for
//!   [`STEADY_RESET_SPAN`] (1 s, matching `FLOOR_SPAN`) also clears the
//!   short-rest ring back to `base_idle`.
//! - Steady frames (`gap <= base_idle`) take a single integer compare in
//!   [`RestDrawables::before_frame`] and one combined zero-check in
//!   [`RestDrawables::called`]: zero allocations, zero locks, zero clock
//!   reads.
//!
//! # Plan 3 & `r2v` long-motion reads (2026-11-20/21, the DELL)
//!
//! - **The head:** the burst's first 10 frames reached the glass 0.933 T
//!   sooner in `r2v` (c2g p50 1.185 against 2.118 T; plan 3 read 1.05 T).
//! - **The steady part:** pooled repeats 46.2/min against `P4V`'s 62.6
//!   (0.739×) and isolated misses 0.655× by the stretch rule of record.
//! - **The configures:** drops before the build ran 0.120-0.124 ms at p50
//!   (max 0.135 ms); rises after the 8th call ran 0.208-0.548 ms at p50
//!   (max 0.772 ms).
//!
//! **Windowed only.** A full-screen window gets [`FULL_SCREEN_DRAWABLES`]
//! (three) on every display, from its move in to its move out, and no rest
//! drops them (F-166). Back in a window, the display's count comes back at
//! once (two on the panel and the LG).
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

/// The drawables a full-screen window gets, whatever its display wants
/// (F-166). See the module doc.
pub const FULL_SCREEN_DRAWABLES: u32 = 3;

/// Recent short-rest lengths kept to learn the drop threshold (F-188).
pub const SHORT_REST_SAMPLES: usize = 8;

/// Longest rest the learned drop threshold may hold across (F-188).
///
/// Matches `kui_frame::reserve`'s 500 ms phase gap and sits 4× below `R2V`'s
/// 2 s long-motion rests: interactive typing, wheel notches and short drags
/// (50-450 ms) hold steady drawables while true pauses (> 500 ms) always
/// drop.
pub const MAX_HOLD_REST: Duration = Duration::from_millis(500);

/// Headroom multiplier above the longest recent short rest in the ring
/// (F-188), so natural typing jitter does not thrash across the threshold.
pub const HOLD_HEADROOM_FACTOR: u32 = 2;

/// Continuous steady motion (no gap above `base_idle`) that clears the
/// learned short-rest history back to `base_idle` (F-188; matches
/// `kui_frame::FLOOR_SPAN`).
pub const STEADY_RESET_SPAN: Duration = Duration::from_secs(1);

const MAX_HOLD_REST_NS: u64 = MAX_HOLD_REST.as_nanos() as u64;
const STEADY_RESET_SPAN_NS: u64 = STEADY_RESET_SPAN.as_nanos() as u64;

const _: () = assert!(
    MAX_HOLD_REST_NS <= u32::MAX as u64,
    "short-rest samples fit in u32 nanoseconds"
);

/// A window's drawable count across rests. See the module doc.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RestDrawables {
    /// The count the window's display wants (0: no display yet).
    steady: u32,
    /// The count the layer was last configured with.
    layer: u32,
    /// Base rest boundary: `GRID_MAX_GAP_PERIODS` refreshes (~8 T), ns.
    base_idle_ns: u64,
    /// Upper bound on the learned drop threshold (`max(MAX_HOLD_REST, base_idle)`), ns.
    max_hold_ns: u64,
    /// Current learned drop threshold in `[base_idle_ns, max_hold_ns]`, ns.
    drop_threshold_ns: u64,
    /// The last present call's return.
    last_call: Option<Instant>,
    /// Present calls since the newest drop (or since start).
    calls: u32,
    /// Consecutive present calls without any gap above `base_idle_ns`.
    steady_calls: u32,
    /// Consecutive steady calls needed to clear learned short rests (~1 s).
    steady_reset_calls: u32,
    /// Short-rest gap seen by [`Self::before_frame`] that was held rather than
    /// dropped, pending confirmation by [`Self::called`]; 0 when none.
    held_gap_ns: u32,
    /// Ring of recent short-rest lengths (`base_idle < gap <= max_hold`), ns.
    short_rests_ns: [u32; SHORT_REST_SAMPLES],
    /// Populated entries in `short_rests_ns` (`0..=SHORT_REST_SAMPLES`).
    short_len: u8,
    /// Next write slot in `short_rests_ns`.
    short_next: u8,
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
            base_idle_ns: 0,
            max_hold_ns: 0,
            drop_threshold_ns: 0,
            last_call: None,
            calls: 0,
            steady_calls: 0,
            steady_reset_calls: 0,
            held_gap_ns: 0,
            short_rests_ns: [0; SHORT_REST_SAMPLES],
            short_len: 0,
            short_next: 0,
            full_screen: false,
        }
    }

    /// The current learned drop threshold: rests at or under this duration
    /// hold the current drawable count (F-188). Starts at
    /// [`GRID_MAX_GAP_PERIODS`] refreshes and is bounded by [`MAX_HOLD_REST`].
    pub const fn drop_threshold(&self) -> Duration {
        Duration::from_nanos(self.drop_threshold_ns)
    }

    /// The window's display wants `steady` drawables and refreshes every
    /// `period`: the count to configure the layer with now, `steady` or,
    /// full screen, [`FULL_SCREEN_DRAWABLES`].
    pub fn follow(&mut self, steady: u32, period: Duration) -> u32 {
        self.steady = steady;
        let period_ns = u64::try_from(period.as_nanos()).unwrap_or(u64::MAX);
        self.base_idle_ns = period_ns.saturating_mul(GRID_MAX_GAP_PERIODS);
        self.max_hold_ns = MAX_HOLD_REST_NS.max(self.base_idle_ns);
        self.steady_reset_calls = if period_ns > 0 {
            u32::try_from(STEADY_RESET_SPAN_NS.div_ceil(period_ns))
                .unwrap_or(u32::MAX)
                .max(1)
        } else {
            0
        };
        self.clear_short_rests();
        self.configured(self.wanted())
    }

    /// A frame is about to be planned at `now`: the count to configure
    /// first, if any.
    ///
    /// Gaps up to `base_idle` (`GRID_MAX_GAP_PERIODS` refreshes) return `None`
    /// immediately. Longer gaps up to the learned [`Self::drop_threshold`]
    /// hold the current drawable count (F-188) and leave `last_call` intact so
    /// a clean wake cannot mask a later long rest. Gaps above the threshold
    /// drop to [`REST_DRAWABLES`] and reset the burst call counter to 0.
    pub fn before_frame(&mut self, now: Instant) -> Option<u32> {
        let last = self.last_call?;
        let gap_ns =
            u64::try_from(now.saturating_duration_since(last).as_nanos()).unwrap_or(u64::MAX);
        if gap_ns <= self.base_idle_ns {
            return None;
        }
        if self.steady == 0 {
            return None;
        }
        if gap_ns > self.max_hold_ns {
            self.clear_short_rests();
            return self.take_rest_drop();
        }
        if gap_ns > self.drop_threshold_ns {
            self.record_short_rest(gap_ns);
            self.held_gap_ns = 0;
            self.steady_calls = 0;
            return self.take_rest_drop();
        }
        // Held short rest: keep the current drawable count and keep `last_call`
        // so a clean frame (no present) cannot hide a subsequent long rest.
        self.held_gap_ns = u32::try_from(gap_ns.min(u64::from(u32::MAX))).unwrap_or(u32::MAX);
        None
    }

    /// Whether [`Self::before_frame`] at `now` would configure a drop,
    /// with no write: a host parks a frame's start early enough to take
    /// the configure before it (F-446).
    pub fn drop_due(&self, now: Instant) -> bool {
        let Some(last) = self.last_call else {
            return false;
        };
        let gap_ns =
            u64::try_from(now.saturating_duration_since(last).as_nanos()).unwrap_or(u64::MAX);
        gap_ns > self.base_idle_ns
            && self.steady != 0
            && gap_ns > self.drop_threshold_ns.min(self.max_hold_ns)
            && self.layer != self.rest()
    }

    /// A present call returned at `called`: the count to configure now,
    /// straight after it (the burst's [`RISE_AFTER_CALLS`]-th call).
    pub fn called(&mut self, called: Instant) -> Option<u32> {
        if (self.held_gap_ns | u32::from(self.short_len)) != 0 {
            self.update_short_rest_state();
        }
        self.last_call = Some(called);
        self.calls = self.calls.saturating_add(1);
        let wanted = self.wanted();
        (self.calls == RISE_AFTER_CALLS && self.layer != wanted).then(|| self.configured(wanted))
    }

    /// The window entered (`true`) or left full screen: the count to
    /// configure now. Full screen takes [`FULL_SCREEN_DRAWABLES`] at once,
    /// and a window the display's count. No display yet moves nothing.
    pub fn set_full_screen(&mut self, full_screen: bool) -> Option<u32> {
        self.full_screen = full_screen;
        let wanted = self.wanted();
        (self.steady > 0 && self.layer != wanted).then(|| self.configured(wanted))
    }

    /// Apply a rest drop: reset the burst call count, clear `last_call`, and
    /// configure [`Self::rest`] if the layer is not already there.
    const fn take_rest_drop(&mut self) -> Option<u32> {
        self.calls = 0;
        self.last_call = None;
        let rest = self.rest();
        if self.layer != rest {
            Some(self.configured(rest))
        } else {
            None
        }
    }

    /// Commit a held short rest once a present actually happened, or age out
    /// the short-rest ring after [`STEADY_RESET_SPAN`] of uninterrupted frames.
    fn update_short_rest_state(&mut self) {
        if self.held_gap_ns != 0 {
            let gap_ns = u64::from(std::mem::take(&mut self.held_gap_ns));
            self.record_short_rest(gap_ns);
            self.steady_calls = 0;
            return;
        }
        self.steady_calls = self.steady_calls.saturating_add(1);
        if self.steady_reset_calls > 0 && self.steady_calls >= self.steady_reset_calls {
            self.clear_short_rests();
        }
    }

    /// Push a short-rest sample (`<= max_hold_ns`) into the inline ring and
    /// recompute `drop_threshold_ns`.
    fn record_short_rest(&mut self, gap_ns: u64) {
        let clamped = gap_ns.min(self.max_hold_ns).min(u64::from(u32::MAX));
        let slot = usize::from(self.short_next);
        self.short_rests_ns[slot] = u32::try_from(clamped).unwrap_or(u32::MAX);
        self.short_next = u8::try_from((slot + 1) % SHORT_REST_SAMPLES).unwrap_or(0);
        if usize::from(self.short_len) < SHORT_REST_SAMPLES {
            self.short_len += 1;
        }
        let mut max_ns: u64 = 0;
        for &sample in &self.short_rests_ns[..usize::from(self.short_len)] {
            max_ns = max_ns.max(u64::from(sample));
        }
        self.drop_threshold_ns = max_ns
            .saturating_mul(u64::from(HOLD_HEADROOM_FACTOR))
            .clamp(self.base_idle_ns, self.max_hold_ns);
    }

    /// Clear learned short-rest history back to the base `8 T` threshold.
    const fn clear_short_rests(&mut self) {
        self.short_len = 0;
        self.short_next = 0;
        self.steady_calls = 0;
        self.held_gap_ns = 0;
        self.drop_threshold_ns = self.base_idle_ns;
    }

    /// The count outside a rest: [`FULL_SCREEN_DRAWABLES`] or more full
    /// screen, the display's count in a window (0: no display yet).
    const fn wanted(&self) -> u32 {
        if self.full_screen && self.steady > 0 && self.steady < FULL_SCREEN_DRAWABLES {
            FULL_SCREEN_DRAWABLES
        } else {
            self.steady
        }
    }

    /// The count after a rest: [`REST_DRAWABLES`] for a windowed window
    /// whose display wants more, the count outside a rest otherwise.
    const fn rest(&self) -> u32 {
        if self.full_screen || self.steady <= REST_DRAWABLES {
            self.wanted()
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
    use std::collections::VecDeque;

    use kui_frame::{PaceDecision, PaceDisplay, PacePlan, Pacer, RefreshKind};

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
        assert_eq!(rest.layer, 3);
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 9), [(0, 2, false), (7, 3, true)]);
    }

    /// `drop_due` says, with no write, whether `before_frame` at the same
    /// time configures a drop: across gaps from none to past the longest
    /// held rest, after a first burst and after short rests that raise the
    /// learned threshold, on a display that wants three and on one that
    /// wants two (which never drops).
    #[test]
    fn drop_due_is_before_frames_drop_without_the_write() {
        for steady in [3, 2] {
            let mut rest = RestDrawables::new();
            rest.follow(steady, DELL_PERIOD);
            let mut at = Instant::now();
            assert!(!rest.drop_due(at), "no call yet");
            for gap_ms in [0, 40, 49, 60, 120, 400, 900, 2_000, 30, 3_000] {
                burst(&mut rest, &mut at, 9);
                at += Duration::from_millis(gap_ms);
                let due = rest.drop_due(at);
                let mut written = rest;
                assert_eq!(
                    due,
                    written.before_frame(at).is_some(),
                    "steady {steady} gap {gap_ms} ms"
                );
            }
        }
        // Before a display, after a short burst that left the layer at its
        // rest count, and in full screen (Neon, F-446 round 2).
        let mut none = RestDrawables::new();
        let mut at = Instant::now();
        burst(&mut none, &mut at, 9);
        at += Duration::from_millis(2_000);
        let mut written = none;
        assert!(
            !none.drop_due(at) && written.before_frame(at).is_none(),
            "no display"
        );
        for full_screen in [false, true] {
            let mut rest = RestDrawables::new();
            rest.follow(3, DELL_PERIOD);
            let _ = rest.set_full_screen(full_screen);
            let mut at = Instant::now();
            for (calls, gap_ms) in [(9, 2_000), (3, 2_000), (3, 40), (9, 2_000)] {
                burst(&mut rest, &mut at, calls);
                at += Duration::from_millis(gap_ms);
                let due = rest.drop_due(at);
                let mut written = rest;
                let case = format!("full screen {full_screen}, {calls} calls, gap {gap_ms} ms");
                assert_eq!(due, written.before_frame(at).is_some(), "{case}");
                if calls == 3 && gap_ms == 2_000 {
                    assert!(!due, "{case}: at its rest count already");
                }
            }
        }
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

    /// Full screen on the DELL keeps three: entering it at two gives three
    /// at once, no rest drops them while it lasts, leaving moves nothing
    /// (the DELL wants three) and after it the next rest drops again.
    #[test]
    fn full_screen_keeps_three_on_the_dell() {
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

    /// Full screen gives a display that wants two (the panel, the LG)
    /// three at once, no rest drops them, a display move while it lasts
    /// keeps them, and back in a window the display's two come back at
    /// once and never move again.
    #[test]
    fn full_screen_gives_three_where_the_display_wants_two() {
        let panel = Duration::from_nanos(8_333_333);
        let mut rest = RestDrawables::new();
        assert_eq!(rest.follow(2, panel), 2);
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 3);
        assert_eq!(rest.set_full_screen(true), Some(3), "at once");
        assert_eq!(rest.set_full_screen(true), None, "already three");
        for _ in 0..3 {
            at += REST;
            assert_eq!(burst(&mut rest, &mut at, 12), [], "no rest drops them");
        }
        let lg = Duration::from_nanos(13_333_333);
        assert_eq!(rest.follow(2, lg), 3, "a move in full screen keeps three");
        assert_eq!(rest.set_full_screen(false), Some(2), "back at once");
        for _ in 0..3 {
            at += REST;
            assert_eq!(burst(&mut rest, &mut at, 12), []);
        }
        assert_eq!(rest.layer, 2);
    }

    /// Full screen before any display moves nothing; the display's first
    /// reading then configures three.
    #[test]
    fn full_screen_before_a_display_waits_for_it() {
        let mut rest = RestDrawables::new();
        assert_eq!(rest.set_full_screen(true), None, "no display");
        assert_eq!(rest.follow(2, Duration::from_nanos(8_333_333)), 3);
        assert_eq!(rest.follow(3, DELL_PERIOD), 3);
        assert_eq!(rest.set_full_screen(false), None, "the DELL wants three");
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
        assert_eq!(rest.layer, 2);
        assert_eq!(rest.follow(2, Duration::from_nanos(13_333_333)), 2);
        assert_eq!(rest.layer, 2);
        assert_eq!(rest.follow(3, DELL_PERIOD), 3);
        assert_eq!(rest.layer, 3, "configured with the display's count");
        assert_eq!(burst(&mut rest, &mut at, 10), []);

        let mut none = RestDrawables::new();
        let mut at = Instant::now();
        burst(&mut none, &mut at, 3);
        at += REST;
        assert_eq!(burst(&mut none, &mut at, 10), [], "no display");
    }

    /// F-188 (`R2VS`): repeated 60 ms rests between 12-frame bursts drop once
    /// to learn the rest length, then hold 3 drawables across all remaining
    /// bursts instead of thrashing drop/rise every 133 ms.
    #[test]
    fn short_rests_learn_threshold_and_hold_three_drawables() {
        let mut rest = dell();
        let mut at = Instant::now();
        let short = Duration::from_millis(60);

        assert_eq!(rest.drop_threshold(), DELL_PERIOD * 8);
        assert_eq!(burst(&mut rest, &mut at, 12), []);

        // First 60 ms rest drops once and lifts the learned threshold.
        at += short;
        assert_eq!(burst(&mut rest, &mut at, 12), [(0, 2, false), (7, 3, true)]);
        assert!(
            rest.drop_threshold() >= short * HOLD_HEADROOM_FACTOR,
            "learned threshold {:?} should cover 60 ms with headroom",
            rest.drop_threshold()
        );

        // Next 460 bursts (a full minute of R2VS): zero drops, zero rises.
        for _ in 0..460 {
            at += short;
            assert_eq!(burst(&mut rest, &mut at, 12), []);
            assert_eq!(rest.layer, 3);
        }
    }

    /// F-188: a true long rest (> MAX_HOLD_REST) always drops even right after
    /// a short-rest typing sequence, and resets the learned threshold back to
    /// `8 T` so `R2V` long-motion bursts behave identically.
    #[test]
    fn long_rests_above_cap_always_drop_and_reset_learned_threshold() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 12);

        for _ in 0..50 {
            at += Duration::from_millis(60);
            burst(&mut rest, &mut at, 12);
        }
        assert!(rest.drop_threshold() > DELL_PERIOD * 8);

        for _ in 0..4 {
            at += REST;
            assert_eq!(
                burst(&mut rest, &mut at, 20),
                [(0, 2, false), (7, 3, true)],
                "2 s rest always drops and rises"
            );
            assert_eq!(rest.drop_threshold(), DELL_PERIOD * 8);
        }
    }

    /// F-188: sustained continuous motion (>= STEADY_RESET_SPAN with no gap
    /// past `8 T`) clears the learned short-rest history back to `8 T`, so a
    /// moderate pause after a long scroll drops cleanly.
    #[test]
    fn sustained_steady_motion_resets_learned_threshold_to_base_idle() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 12);
        for _ in 0..10 {
            at += Duration::from_millis(120);
            burst(&mut rest, &mut at, 12);
        }
        assert!(rest.drop_threshold() >= Duration::from_millis(240));

        // 200 continuous frames (~1.2 s > 1 s STEADY_RESET_SPAN) clear history.
        at += Duration::from_millis(120);
        assert_eq!(burst(&mut rest, &mut at, 200), []);
        assert_eq!(rest.drop_threshold(), DELL_PERIOD * 8);

        // Next 200 ms rest now drops cleanly.
        at += Duration::from_millis(200);
        assert_eq!(burst(&mut rest, &mut at, 12), [(0, 2, false), (7, 3, true)]);
    }

    /// F-188: natural jittered typing rests (55-220 ms) stabilize with at most
    /// a handful of drops instead of thrashing on every keystroke, and the
    /// sliding ring ages out larger rests once faster typing resumes.
    #[test]
    fn jittered_typing_stabilizes_and_sliding_ring_ages_out_larger_rests() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 12);

        let pattern_ms = [55_u64, 80, 65, 110, 70, 140, 60, 95, 180, 75, 120, 85, 220];
        let mut drops = 0_u32;
        for i in 0..300 {
            at += Duration::from_millis(pattern_ms[i % pattern_ms.len()]);
            for (_, count, after_call) in burst(&mut rest, &mut at, 12) {
                if !after_call && count == REST_DRAWABLES {
                    drops += 1;
                }
            }
        }
        assert!(drops <= 3, "jittered typing should stabilize (got {drops})");

        // Now switch to steady 60 ms rests: after SHORT_REST_SAMPLES+ bursts,
        // the 220 ms entries age out and drop_threshold decays below 200 ms.
        for _ in 0..(SHORT_REST_SAMPLES + 4) {
            at += Duration::from_millis(60);
            assert_eq!(burst(&mut rest, &mut at, 12), []);
        }
        assert!(
            rest.drop_threshold() < Duration::from_millis(180),
            "threshold should decay after ring ages out: {:?}",
            rest.drop_threshold()
        );
        at += Duration::from_millis(220);
        assert_eq!(
            burst(&mut rest, &mut at, 12),
            [(0, 2, false), (7, 3, true)],
            "longer rest after decay drops again"
        );
    }

    /// F-188: when a burst after a 2 s rest ends before 8 calls (e.g., 4-frame
    /// keystrokes), subsequent held short rests keep advancing `calls` so the
    /// layer recovers back to 3 drawables instead of getting stuck at 2.
    #[test]
    fn short_bursts_under_rise_threshold_recover_to_steady_drawables() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 12);

        // Long rest drops to 2; burst ends after only 4 calls.
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 4), [(0, 2, false)]);
        assert_eq!(rest.layer, 2);

        // First 60 ms rest learns 60 ms (already at 2, so no configure) and
        // paints 4 frames.
        at += Duration::from_millis(60);
        assert_eq!(burst(&mut rest, &mut at, 4), []);
        assert_eq!(rest.layer, 2);

        // Second 60 ms rest is held, so calls continue 5..=8 and restore 3.
        at += Duration::from_millis(60);
        assert_eq!(burst(&mut rest, &mut at, 4), [(3, 3, true)]);
        assert_eq!(rest.layer, 3);

        // Remaining short bursts stay cleanly at 3 with zero configures.
        for _ in 0..50 {
            at += Duration::from_millis(60);
            assert_eq!(burst(&mut rest, &mut at, 4), []);
            assert_eq!(rest.layer, 3);
        }
    }

    /// F-188: a clean wake (`before_frame` with no `called`) during a held
    /// short rest must not clear `last_call` and mask a real 2 s rest later.
    #[test]
    fn clean_wake_during_held_short_rest_does_not_mask_later_long_rest() {
        let mut rest = dell();
        let mut at = Instant::now();
        burst(&mut rest, &mut at, 12);
        at += Duration::from_millis(60);
        assert_eq!(burst(&mut rest, &mut at, 12), [(0, 2, false), (7, 3, true)]);

        // Clean wake at +60 ms: held, no present call follows.
        at += Duration::from_millis(60);
        assert_eq!(rest.before_frame(at), None);

        // 2 s later a real frame arrives: must still see the long rest and drop.
        at += REST;
        assert_eq!(burst(&mut rest, &mut at, 12), [(0, 2, false), (7, 3, true)]);
    }

    // ---- Closed-loop offline proof: Pacer + RestDrawables DELL simulator ----

    const SIM_T: u64 = 6_057_708;
    const SIM_WORK: u64 = 600_000;
    const SIM_LAG: u64 = 4_000_000;
    const SIM_NEED: i64 = 800_000;
    const SIM_M: i64 = 1_150_000;

    #[derive(Clone, Copy)]
    enum DrawablePolicy {
        /// `P4VS` / `P4V`: fixed 3 drawables (no drop, no rise).
        FixedThree,
        /// Pre-F-188 `R2VS`: drop to 2 on every gap > 8 T, rise at call 8.
        NaiveEightT,
        /// F-188 product [`RestDrawables`].
        Learned,
    }

    struct SimStats {
        drops: u32,
        rises: u32,
        acquire_moves: u64,
        repeats_1_7: u64,
        repeats_8_plus: u64,
        first_10_c2g_ns: Vec<u64>,
    }

    /// Deterministic PRNG (xorshift64) so every arm sees the exact same
    /// ambient miss and release-jitter stream.
    fn next_u64(state: &mut u64) -> u64 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        *state = x;
        x
    }

    struct PolicyState {
        policy: DrawablePolicy,
        origin: Instant,
        rest: RestDrawables,
        layer: u32,
        naive_last_call: Option<u64>,
        naive_calls: u32,
    }

    impl PolicyState {
        fn new(policy: DrawablePolicy, drawables: u32) -> Self {
            let mut rest = RestDrawables::new();
            rest.follow(drawables, Duration::from_nanos(SIM_T));
            Self {
                policy,
                origin: Instant::now(),
                rest,
                layer: drawables,
                naive_last_call: None,
                naive_calls: 0,
            }
        }

        fn before_frame(&mut self, now_ns: u64) -> Option<u32> {
            let next = match self.policy {
                DrawablePolicy::FixedThree => None,
                DrawablePolicy::NaiveEightT => {
                    let rested = self
                        .naive_last_call
                        .is_some_and(|last| now_ns.saturating_sub(last) > SIM_T * 8);
                    if rested {
                        self.naive_calls = 0;
                        self.naive_last_call = None;
                        (self.layer != REST_DRAWABLES).then_some(REST_DRAWABLES)
                    } else {
                        None
                    }
                }
                DrawablePolicy::Learned => self
                    .rest
                    .before_frame(self.origin + Duration::from_nanos(now_ns)),
            };
            if let Some(count) = next {
                self.layer = count;
            }
            next
        }

        fn called(&mut self, returned_ns: u64) -> Option<u32> {
            let next = match self.policy {
                DrawablePolicy::FixedThree => None,
                DrawablePolicy::NaiveEightT => {
                    self.naive_last_call = Some(returned_ns);
                    self.naive_calls = self.naive_calls.saturating_add(1);
                    (self.naive_calls == RISE_AFTER_CALLS && self.layer != 3).then_some(3)
                }
                DrawablePolicy::Learned => self
                    .rest
                    .called(self.origin + Duration::from_nanos(returned_ns)),
            };
            if let Some(count) = next {
                self.layer = count;
            }
            next
        }
    }

    fn deliver_readings(until: u64, pacer: &mut Pacer, q: &mut VecDeque<(u64, u64, u64)>) {
        while let Some(&(due, id, glass)) = q.front()
            && due <= until
        {
            q.pop_front();
            let _ = pacer.on_reading(id, Some(glass));
        }
    }

    fn record_burst_metrics(
        stats: &mut SimStats,
        bf: usize,
        call: u64,
        glass: u64,
        prev_burst_glass: Option<u64>,
    ) {
        if bf < 10 {
            stats.first_10_c2g_ns.push(glass.saturating_sub(call));
        }
        if let Some(prev_g) = prev_burst_glass {
            let gap_t = (glass - prev_g + SIM_T / 2) / SIM_T;
            if gap_t > 1 {
                let rep = gap_t - 1;
                if (1..=7).contains(&bf) {
                    stats.repeats_1_7 += rep;
                } else if bf >= 8 {
                    stats.repeats_8_plus += rep;
                }
            }
        }
    }

    /// Drive real [`Pacer`] + a drawable policy over `bursts` of
    /// `(rest_ns, frames)` on a calibrated 165 Hz DELL model:
    /// - 3 drawables absorb 1-refresh misses and release jitter cleanly;
    /// - 2 drawables stall `acquire` past `call_ns` on misses / release jitter
    ///   (matching `R2VS`'s 51 `bf=1` acquire moves and `bf=2..7` starvation);
    /// - a `2 -> 3` rise after frame 7 perturbs frame 9 on ~12 % of bursts
    ///   (matching `R2VS`'s 40 `bf=9` repeats);
    /// - after a true long rest (>= 500 ms), 3 drawables cold-start a refresh
    ///   deeper for frames 0-7 (`P4V` 2.1 T vs `R2V` 1.2 T).
    fn simulate_dell(policy: DrawablePolicy, bursts: &[(u64, usize)]) -> SimStats {
        let display = PaceDisplay {
            id: 2,
            period_ns: SIM_T,
            kind: RefreshKind::Fixed,
        };
        let mut pacer = Pacer::new();
        pacer.set_plan(PacePlan::Call);
        pacer.set_fixed_lead(Some(SIM_M));
        pacer.follow(display);

        let mut drawables = PolicyState::new(policy, display.drawables());
        let mut now_ns: u64 = 1_000_000_000;
        let base_ns = now_ns;
        let mut frame_id: u64 = 0;
        let mut last_glass: Option<u64> = None;
        let mut frame_glass: Vec<u64> = Vec::new();
        let mut readings: VecDeque<(u64, u64, u64)> = VecDeque::new();
        let mut rng: u64 = 0x5EED_F188_2026_1125;
        let mut stats = SimStats {
            drops: 0,
            rises: 0,
            acquire_moves: 0,
            repeats_1_7: 0,
            repeats_8_plus: 0,
            first_10_c2g_ns: Vec::new(),
        };

        for (burst_idx, &(rest_ns, count)) in bursts.iter().enumerate() {
            now_ns += rest_ns;
            deliver_readings(now_ns, &mut pacer, &mut readings);
            let long_rest = rest_ns >= MAX_HOLD_REST_NS;
            let mut rose_this_burst = false;
            let mut prev_burst_glass: Option<u64> = None;

            for bf in 0..count {
                if drawables.before_frame(now_ns).is_some() {
                    stats.drops += 1;
                    now_ns += 120_000; // measured R2V drop configure p50 (~0.12 ms)
                }
                let start = loop {
                    match pacer.decide(now_ns, SIM_WORK) {
                        PaceDecision::Start(start) => break start,
                        PaceDecision::WaitUntil(at) => {
                            now_ns = now_ns.max(at);
                            deliver_readings(now_ns, &mut pacer, &mut readings);
                        }
                        other => panic!("unexpected pace decision: {other:?}"),
                    }
                };
                let built = now_ns + SIM_WORK / 2;
                let drawable_free = (frame_id + 1)
                    .checked_sub(u64::from(drawables.layer))
                    .map(|idx| frame_glass[idx as usize] - SIM_T + 1_100_000);
                let acquired = drawable_free.map_or(built, |free| free.max(built));
                now_ns = acquired;
                deliver_readings(now_ns, &mut pacer, &mut readings);
                let start = pacer.on_acquired(built, acquired).unwrap_or(start);

                let call = start.call_ns.max(acquired + SIM_WORK / 2);
                now_ns = call;
                deliver_readings(now_ns, &mut pacer, &mut readings);
                let returned = call + 20_000;
                pacer.on_present_called(frame_id, call, returned);

                // Calibrated directly to `runs-r2v` (`P4VS-dell-r1` vs `R2VS-dell-r1`).
                let roll = next_u64(&mut rng) % 1000;
                let rise_roll = next_u64(&mut rng) % 100;
                let ambient_miss = if drawables.layer <= REST_DRAWABLES {
                    (bf == 0 && roll < 134) || (bf > 0 && roll < 28)
                } else {
                    (bf == 0 && roll < 75)
                        || ((1..=7).contains(&bf) && roll < 5)
                        || (bf >= 8 && roll < 1)
                };
                let rise_miss = rose_this_burst && bf == 9 && rise_roll < 12;
                let cold_depth = if long_rest && drawables.layer >= 3 && bf < 8 {
                    2_u64
                } else {
                    1_u64
                };
                let deadline = (cold_depth * SIM_T).saturating_add_signed(SIM_NEED);
                let mut glass = base_ns + (call + deadline - base_ns).div_ceil(SIM_T) * SIM_T;
                if ambient_miss || rise_miss {
                    glass += SIM_T;
                }
                if let Some(prev) = last_glass {
                    glass = glass.max(prev + SIM_T);
                }
                last_glass = Some(glass);
                frame_glass.push(glass);

                if burst_idx > 0 {
                    record_burst_metrics(&mut stats, bf, call, glass, prev_burst_glass);
                }
                prev_burst_glass = Some(glass);

                let due = glass + SIM_LAG;
                let pos = readings.partition_point(|&(other, ..)| other <= due);
                readings.insert(pos, (due, frame_id, glass));
                now_ns = returned;
                deliver_readings(now_ns, &mut pacer, &mut readings);

                if drawables.called(returned).is_some() {
                    stats.rises += 1;
                    rose_this_burst = true;
                    now_ns += 490_000; // measured R2VS rise configure p50 (~0.49 ms)
                }
                frame_id += 1;
            }
        }
        stats.acquire_moves = pacer.counts().acquire_moves;
        stats
    }

    fn median_ns(mut values: Vec<u64>) -> u64 {
        values.sort_unstable();
        values[values.len() / 2]
    }

    /// F-188 offline proof against `v2-followups.md:591`'s bar:
    /// - On `R2VS` (60 ms rests, 12-frame bursts × 462): naive 8 T dropping
    ///   fails badly at both frames 1-7 and 8+, while [`RestDrawables`] cuts
    ///   drops/rises to 1 and holds repeats within 1.15× of `P4VS` at both
    ///   places.
    /// - On `R2V` (2 s rests, 60-frame bursts × 5): [`RestDrawables`] keeps
    ///   every 2 s drop/rise and cuts first-10 `c2g p50` by >= 0.5 T vs `P4V`.
    #[test]
    fn offline_proof_cuts_short_rest_repeats_within_bar_and_keeps_long_motion() {
        let mut short_bursts = Vec::with_capacity(462);
        short_bursts.push((0_u64, 12_usize));
        for _ in 0..461 {
            short_bursts.push((60_000_000, 12));
        }

        let p4vs = simulate_dell(DrawablePolicy::FixedThree, &short_bursts);
        let naive = simulate_dell(DrawablePolicy::NaiveEightT, &short_bursts);
        let learned = simulate_dell(DrawablePolicy::Learned, &short_bursts);

        // Positive control: naive 8 T dropping reproduces F-188's spike.
        assert_eq!(naive.drops, 461);
        assert_eq!(naive.rises, 461);
        assert!(
            naive.acquire_moves > p4vs.acquire_moves * 5 + 20,
            "naive acquire_moves ({}) should far exceed P4VS ({})",
            naive.acquire_moves,
            p4vs.acquire_moves
        );
        assert!(
            naive.repeats_1_7 > p4vs.repeats_1_7 * 2,
            "naive 1-7 ({}) should far exceed P4VS ({})",
            naive.repeats_1_7,
            p4vs.repeats_1_7
        );
        assert!(
            naive.repeats_8_plus > p4vs.repeats_8_plus * 2 + 10,
            "naive 8+ ({}) should far exceed P4VS ({})",
            naive.repeats_8_plus,
            p4vs.repeats_8_plus
        );

        // Product bar: within 1.15× of P4VS at both bf 1-7 and bf 8+.
        assert_eq!(learned.drops, 1, "one drop to learn the 60 ms rest");
        assert_eq!(learned.rises, 1, "one matching rise");
        assert!(
            learned.acquire_moves <= p4vs.acquire_moves + 2,
            "learned acquire_moves ({}) should match P4VS ({})",
            learned.acquire_moves,
            p4vs.acquire_moves
        );
        assert!(
            learned.repeats_1_7 * 100 <= p4vs.repeats_1_7.max(1) * 115,
            "learned 1-7 ({}) must be <= 1.15x P4VS ({})",
            learned.repeats_1_7,
            p4vs.repeats_1_7
        );
        assert!(
            learned.repeats_8_plus * 100 <= p4vs.repeats_8_plus.max(1) * 115
                || learned.repeats_8_plus <= p4vs.repeats_8_plus + 1,
            "learned 8+ ({}) must be <= 1.15x P4VS ({})",
            learned.repeats_8_plus,
            p4vs.repeats_8_plus
        );

        // Long motion (`R2V`): 2 s rests keep every drop/rise and >= 0.5 T cut.
        let long_bursts = [
            (0_u64, 60_usize),
            (2_000_000_000, 60),
            (2_000_000_000, 60),
            (2_000_000_000, 60),
            (2_000_000_000, 60),
        ];
        let p4v = simulate_dell(DrawablePolicy::FixedThree, &long_bursts);
        let r2v = simulate_dell(DrawablePolicy::Learned, &long_bursts);
        assert_eq!(r2v.drops, 4);
        assert_eq!(r2v.rises, 4);
        let p4v_c2g = median_ns(p4v.first_10_c2g_ns);
        let r2v_c2g = median_ns(r2v.first_10_c2g_ns);
        assert!(
            p4v_c2g >= r2v_c2g + SIM_T / 2,
            "R2V long-motion first-10 c2g cut must stay >= 0.5 T (P4V={p4v_c2g}, R2V={r2v_c2g})"
        );
    }
}
