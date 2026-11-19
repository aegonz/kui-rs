//! How far a windowed run's presented times can be trusted as glass times.
//!
//! Two checks over the primary window's records:
//! - [`PresentedCoverage`]: frames presented in a streak need their
//!   drawable's exact time; frames presented alone (an idle window's
//!   occasional frame, the first frames after it opens) are counted but
//!   not held to it, and a run that presented nothing is still a run.
//! - [`OffGrid`]: the share of exact presented times more than
//!   [`OFF_GRID_NS`] from the display's refresh grid. A presented time off
//!   the grid is either presentation between refreshes or a time that is
//!   not the photon time; either way a median of such times is not a glass
//!   time, and the report says so.

use anyhow::{Result, ensure};
use kui_frame::timings::{FrameOutcome, FrameTimings, PresentedSource};
use serde::{Deserialize, Serialize};

/// Presented frames at the interval's start never held to the exact-time
/// rule: the first frames after a window opens may present before the
/// layer reports times.
pub const OPENING_FRAMES_EXEMPT: u64 = 3;

/// The share of streak frames that may lack an exact time, in percent.
pub const MAX_MISSING_STREAK_PERCENT: u64 = 1;

/// Streak frames that may always lack an exact time, however short the run.
pub const MIN_MISSING_STREAK_ALLOWANCE: u64 = 3;

/// Two presented frames at most this many link slots apart are one
/// streak: 33 ms at 120 Hz, so a window presenting at 60 or 30 a second is
/// still in a streak, and an idle window's occasional frame is not.
pub const STREAK_MAX_SLOT_GAP: u64 = 4;

/// A presented time more than this from the refresh grid is off it.
pub const OFF_GRID_NS: u64 = 500_000;

/// Above this share of off-grid frames, per thousand, a run says its
/// presented-time medians are not glass times.
pub const OFF_GRID_NOTE_PERMILLE: u64 = 100;

/// Presented frames by whether they came in a streak, and how many of each
/// carry their drawable's exact presented time.
///
/// A frame is in a streak when the presented frame before it or after it
/// is at most [`STREAK_MAX_SLOT_GAP`] link slots away.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentedCoverage {
    /// Presented frames over the interval.
    pub presented: u64,
    /// The first [`OPENING_FRAMES_EXEMPT`] of them, held to no rule.
    pub opening: u64,
    /// The others presented in a streak.
    pub streak: u64,
    /// Streak frames with an exact presented time.
    pub streak_exact: u64,
    /// The others presented alone.
    pub isolated: u64,
    /// Isolated frames with an exact presented time.
    pub isolated_exact: u64,
}

impl PresentedCoverage {
    /// Classify the presented frames of `records`, in commit order.
    pub fn from_records(records: &[FrameTimings]) -> Self {
        let presented: Vec<&FrameTimings> = records
            .iter()
            .filter(|record| record.outcome == FrameOutcome::Submitted)
            .collect();
        let mut coverage = Self {
            presented: presented.len() as u64,
            ..Self::default()
        };
        let near = |a: &FrameTimings, b: &FrameTimings| {
            b.slot_index.saturating_sub(a.slot_index) <= STREAK_MAX_SLOT_GAP
        };
        for (index, record) in presented.iter().enumerate() {
            let exact =
                u64::from(record.presented_source == PresentedSource::DrawablePresentedTime);
            if (index as u64) < OPENING_FRAMES_EXEMPT {
                coverage.opening += 1;
                continue;
            }
            let after_previous = index
                .checked_sub(1)
                .is_some_and(|previous| near(presented[previous], record));
            let before_next = presented
                .get(index + 1)
                .is_some_and(|next| near(record, next));
            if after_previous || before_next {
                coverage.streak += 1;
                coverage.streak_exact += exact;
            } else {
                coverage.isolated += 1;
                coverage.isolated_exact += exact;
            }
        }
        coverage
    }

    /// Streak frames that may lack an exact time: 1 %, never fewer than 3.
    pub fn allowed_missing(&self) -> u64 {
        (self.streak * MAX_MISSING_STREAK_PERCENT / 100).max(MIN_MISSING_STREAK_ALLOWANCE)
    }

    /// The counts add up, and no more streak frames lack an exact time than
    /// [`Self::allowed_missing`]: a layer that reported nothing (a broken
    /// tap) fails any run with a streak longer than the allowance.
    pub fn validate(&self, document: &str) -> Result<()> {
        ensure!(
            self.opening + self.streak + self.isolated == self.presented
                && self.streak_exact <= self.streak
                && self.isolated_exact <= self.isolated
                && self.opening <= OPENING_FRAMES_EXEMPT,
            "{document}: presented_coverage does not add up: {self:?}"
        );
        let missing = self.streak - self.streak_exact;
        ensure!(
            missing <= self.allowed_missing(),
            "{document}: {missing} of {} frames presented in a streak lack an exact presented \
             time, over the {} allowed",
            self.streak,
            self.allowed_missing()
        );
        Ok(())
    }
}

/// Exact presented times by their distance from the display's refresh
/// grid: the frame's target refresh plus whole native periods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OffGrid {
    /// Presented frames with an exact time, a target refresh and a period.
    pub exact_frames: u64,
    /// Those more than [`OFF_GRID_NS`] from the grid.
    pub off_grid_frames: u64,
    /// `off_grid_frames` per thousand `exact_frames`; 0 with none.
    pub permille: u64,
}

impl OffGrid {
    /// Measure the presented frames of `records`.
    pub fn from_records(records: &[FrameTimings]) -> Self {
        let mut grid = Self::default();
        for record in records {
            let exact = record.outcome == FrameOutcome::Submitted
                && record.presented_source == PresentedSource::DrawablePresentedTime;
            let period = record.native_period_ns;
            if !exact || period == 0 || record.link_target == 0 || record.presented_ns == 0 {
                continue;
            }
            grid.exact_frames += 1;
            if grid_distance_ns(record.presented_ns, record.link_target, period) > OFF_GRID_NS {
                grid.off_grid_frames += 1;
            }
        }
        grid.permille = (grid.off_grid_frames * 1_000)
            .checked_div(grid.exact_frames)
            .unwrap_or(0);
        grid
    }

    /// The warning a run prints when more than [`OFF_GRID_NOTE_PERMILLE`]
    /// of its exact presented times are off the refresh grid.
    pub fn note(&self) -> Option<String> {
        (self.permille > OFF_GRID_NOTE_PERMILLE).then(|| {
            format!(
                "{} of {} presented times ({} per thousand) are more than {} µs off the \
                 refresh grid: their medians are not glass times",
                self.off_grid_frames,
                self.exact_frames,
                self.permille,
                OFF_GRID_NS / 1_000
            )
        })
    }

    /// The counts and the share agree.
    pub fn validate(&self, document: &str) -> Result<()> {
        ensure!(
            self.off_grid_frames <= self.exact_frames
                && self.permille
                    == (self.off_grid_frames * 1_000)
                        .checked_div(self.exact_frames)
                        .unwrap_or(0),
            "{document}: off_grid does not add up: {self:?}"
        );
        Ok(())
    }
}

/// The distance from `presented` to the nearest point of the grid through
/// `target` with step `period`, either side of it.
fn grid_distance_ns(presented: u64, target: u64, period: u64) -> u64 {
    let offset = if presented >= target {
        (presented - target) % period
    } else {
        period - (target - presented) % period
    };
    offset.min(period - offset)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: u64 = 8_333_333;

    fn presented(slot: u64, exact: bool) -> FrameTimings {
        let mut record = FrameTimings::new(slot);
        record.slot_index = slot;
        record.outcome = FrameOutcome::Submitted;
        record.presented_source = if exact {
            PresentedSource::DrawablePresentedTime
        } else {
            PresentedSource::PresentCallLowerBound
        };
        record
    }

    fn on_grid(slot: u64, offset_ns: i64) -> FrameTimings {
        let mut record = presented(slot, true);
        record.link_target = 1_000_000_000 + slot * PERIOD;
        record.native_period_ns = PERIOD;
        record.presented_ns = (record.link_target as i64 + offset_ns) as u64;
        record
    }

    #[test]
    fn a_run_that_presented_nothing_is_still_a_run() {
        let coverage = PresentedCoverage::from_records(&[]);
        assert_eq!(coverage, PresentedCoverage::default());
        coverage
            .validate("t")
            .expect("nothing presented, nothing missing");
    }

    #[test]
    fn isolated_frames_and_the_opening_frames_are_held_to_no_rule() {
        // Three opening frames without times, then frames 100 slots apart.
        let records = [
            presented(1, false),
            presented(2, false),
            presented(3, false),
            presented(100, false),
            presented(200, false),
            presented(300, true),
        ];
        let coverage = PresentedCoverage::from_records(&records);
        assert_eq!(
            (
                coverage.opening,
                coverage.streak,
                coverage.isolated,
                coverage.isolated_exact
            ),
            (3, 0, 3, 1)
        );
        coverage
            .validate("t")
            .expect("idle_to_active writes a report");
    }

    #[test]
    fn a_streak_needs_its_exact_times() {
        let mut records: Vec<FrameTimings> = (1..=403).map(|slot| presented(slot, true)).collect();
        // A refresh skipped at slot 200 is no break in the streak.
        records.retain(|record| record.slot_index != 200);
        for record in records.iter_mut().skip(10).take(4) {
            record.presented_source = PresentedSource::DrawableMissing;
        }
        let coverage = PresentedCoverage::from_records(&records);
        assert_eq!((coverage.streak, coverage.streak_exact), (399, 395));
        assert_eq!(coverage.allowed_missing(), 3, "1 % of 399 is under 3");
        let error = coverage.validate("t").unwrap_err();
        assert!(error.to_string().contains("4 of 399"), "{error}");
        records[10].presented_source = PresentedSource::DrawablePresentedTime;
        PresentedCoverage::from_records(&records)
            .validate("t")
            .expect("three missing are allowed");
        // A short run: 1 % of 50 is under one frame, and three may still miss.
        let mut short: Vec<FrameTimings> = (1..=53).map(|slot| presented(slot, true)).collect();
        for record in short.iter_mut().skip(20).take(3) {
            record.presented_source = PresentedSource::DrawableMissing;
        }
        let coverage = PresentedCoverage::from_records(&short);
        assert_eq!((coverage.streak, coverage.allowed_missing()), (50, 3));
        coverage
            .validate("t")
            .expect("three of a short streak may miss");
        // A window presenting every other refresh is still in a streak.
        let half_rate: Vec<FrameTimings> = (1..=50).map(|n| presented(n * 2, false)).collect();
        let coverage = PresentedCoverage::from_records(&half_rate);
        assert_eq!(coverage.streak, 47);
        assert!(coverage.validate("t").is_err(), "half rate is no escape");
        // Four slots apart is a streak; five is not.
        let streak_of = |gap: u64| {
            let frames: Vec<FrameTimings> = (1..=10).map(|n| presented(n * gap, true)).collect();
            PresentedCoverage::from_records(&frames).streak
        };
        assert_eq!(
            (streak_of(4), streak_of(5)),
            (7, 0),
            "33 ms at 120 Hz, not 42"
        );
        let broken: Vec<FrameTimings> = (1..=50).map(|slot| presented(slot, false)).collect();
        assert!(
            PresentedCoverage::from_records(&broken)
                .validate("t")
                .is_err(),
            "a broken tap does not look valid"
        );
    }

    #[test]
    fn a_long_run_may_miss_one_percent_of_its_streak() {
        let mut records: Vec<FrameTimings> =
            (1..=1_003).map(|slot| presented(slot, true)).collect();
        for record in records.iter_mut().skip(100).take(10) {
            record.presented_source = PresentedSource::DrawableMissing;
        }
        let coverage = PresentedCoverage::from_records(&records);
        assert_eq!(coverage.allowed_missing(), 10);
        coverage.validate("t").expect("10 of 1,000");
        records[200].presented_source = PresentedSource::DrawableMissing;
        assert!(
            PresentedCoverage::from_records(&records)
                .validate("t")
                .is_err()
        );
    }

    #[test]
    fn presented_times_off_the_refresh_grid_are_counted() {
        let records = [
            on_grid(1, 0),
            on_grid(2, 400_000),
            on_grid(3, -400_000),
            // A refresh late is still on the grid.
            on_grid(4, PERIOD as i64 + 100),
            // Latency 2's 1.78 ms before the refresh.
            on_grid(5, -1_780_000),
            on_grid(6, 600_000),
            // A frame without an exact time is not measured.
            {
                let mut lower = on_grid(7, 3_000_000);
                lower.presented_source = PresentedSource::PresentCallLowerBound;
                lower
            },
        ];
        let grid = OffGrid::from_records(&records);
        assert_eq!(
            (grid.exact_frames, grid.off_grid_frames, grid.permille),
            (6, 2, 333)
        );
        grid.validate("t").expect("consistent");
        let note = grid.note().expect("a third off the grid is flagged");
        assert!(
            note.contains("2 of 6") && note.contains("not glass times"),
            "{note}"
        );
        let on = OffGrid::from_records(&records[..1]);
        assert_eq!(on.note(), None, "on the grid says nothing");
        let empty = OffGrid::from_records(&[]);
        assert_eq!(empty.permille, 0);
        empty.validate("t").expect("nothing measured");
        let wrong = OffGrid {
            permille: 10,
            ..grid
        };
        assert!(wrong.validate("t").is_err());
    }

    #[test]
    fn the_grid_distance_is_to_the_nearest_refresh_either_side() {
        assert_eq!(grid_distance_ns(1_000, 1_000, PERIOD), 0);
        assert_eq!(grid_distance_ns(1_000 + PERIOD - 10, 1_000, PERIOD), 10);
        assert_eq!(grid_distance_ns(1_000 + 2 * PERIOD + 10, 1_000, PERIOD), 10);
        assert_eq!(grid_distance_ns(PERIOD * 3 - 20, PERIOD * 3, PERIOD), 20);
        assert_eq!(
            grid_distance_ns(PERIOD * 3 - PERIOD / 2, PERIOD * 3, PERIOD),
            PERIOD / 2
        );
    }
}
