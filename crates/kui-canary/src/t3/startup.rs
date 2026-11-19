//! The primary window's first frame: when the host asked the window to
//! show, when the system reported it visible, and when its first
//! frame was presented.
//!
//! The show and visible stamps are the window's own
//! (`kui::metrics::WindowTimings::shown_at` / `visible_at`); the first frame
//! is the lowest-numbered presented record in the window's ring, read once
//! after the warm-up. The ring holds the window's first record only until
//! it wraps, so a run whose ring wrapped first says so instead.

use anyhow::{Result, ensure};
use kui_frame::timings::{FrameOutcome, FrameStage, FrameTimings, PresentedSource};
use serde::{Deserialize, Serialize};

/// The first presented frame of a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FirstFrame {
    /// Its frame id.
    pub frame_id: u64,
    /// App thread: the producing iteration's loop-top clock read.
    pub produce_start_ns: Option<u64>,
    /// App thread: handed to the drawing thread's mailbox.
    pub published_ns: Option<u64>,
    /// Drawing thread: the drawable was acquired.
    pub acquired_ns: Option<u64>,
    /// `Queue::present` returned.
    pub present_called_ns: u64,
    /// The drawable's presented time, when it reported one.
    pub presented_ns: Option<u64>,
}

impl FirstFrame {
    /// The lowest-numbered presented frame among `records`.
    pub fn of(records: &[FrameTimings]) -> Option<Self> {
        let first = records
            .iter()
            .filter(|record| record.outcome == FrameOutcome::Submitted)
            .min_by_key(|record| record.frame_id)?;
        Some(Self {
            frame_id: first.frame_id,
            produce_start_ns: first.stamp(FrameStage::ProduceStart),
            published_ns: first.stamp(FrameStage::Published),
            acquired_ns: first.stamp(FrameStage::Acquired),
            present_called_ns: first.stamp(FrameStage::PresentCalled)?,
            presented_ns: (first.presented_source == PresentedSource::DrawablePresentedTime
                && first.presented_ns != 0)
                .then_some(first.presented_ns),
        })
    }
}

/// The primary window's show, visible report and first frame, on the frame
/// log's clock (ns since the process timing epoch), and the spans between
/// them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupSection {
    /// The host asked the window to show.
    pub shown_ns: Option<u64>,
    /// The system first reported the window visible.
    pub visible_ns: Option<u64>,
    /// The window's first presented frame; `None` if it was not read.
    pub first_frame: Option<FirstFrame>,
    /// The ring had overwritten records when it was read, so its oldest
    /// presented record need not be the first frame: `first_frame` is then
    /// `None`.
    pub ring_wrapped: bool,
    /// Show to the visible report.
    pub shown_to_visible_ns: Option<i64>,
    /// The visible report to the first present call's return.
    pub visible_to_first_present_call_ns: Option<i64>,
    /// Show to the first present call's return.
    pub shown_to_first_present_call_ns: Option<i64>,
}

/// `to - from`, signed.
fn span(from: Option<u64>, to: Option<u64>) -> Option<i64> {
    let (from, to) = (i64::try_from(from?).ok()?, i64::try_from(to?).ok()?);
    Some(to - from)
}

impl StartupSection {
    /// The section of the window's stamps and its ring's `records`, read
    /// with the ring having overwritten records or not.
    pub fn new(
        shown_ns: Option<u64>,
        visible_ns: Option<u64>,
        records: &[FrameTimings],
        ring_wrapped: bool,
    ) -> Self {
        let first_frame = if ring_wrapped {
            None
        } else {
            FirstFrame::of(records)
        };
        let present_called = first_frame.map(|frame| frame.present_called_ns);
        Self {
            shown_ns,
            visible_ns,
            first_frame,
            ring_wrapped,
            shown_to_visible_ns: span(shown_ns, visible_ns),
            visible_to_first_present_call_ns: span(visible_ns, present_called),
            shown_to_first_present_call_ns: span(shown_ns, present_called),
        }
    }

    /// The spans are the stamps' differences.
    pub fn validate(&self, document: &str) -> Result<()> {
        let present_called = self.first_frame.map(|frame| frame.present_called_ns);
        ensure!(
            !(self.ring_wrapped && self.first_frame.is_some())
                && self.shown_to_visible_ns == span(self.shown_ns, self.visible_ns)
                && self.visible_to_first_present_call_ns == span(self.visible_ns, present_called)
                && self.shown_to_first_present_call_ns == span(self.shown_ns, present_called),
            "{document}: startup does not add up: {self:?}"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use kui_frame::timings::{DrawableReading, stamp_ns};

    use super::*;

    fn presented(frame_id: u64, present_called: Instant) -> FrameTimings {
        let mut record = FrameTimings::new(frame_id);
        record.outcome = FrameOutcome::Submitted;
        record.set_stamp(FrameStage::PresentCalled, present_called);
        record
    }

    #[test]
    fn the_first_frame_is_the_lowest_presented_id_and_the_spans_follow() {
        let base = Instant::now();
        let ms = Duration::from_millis;
        let mut first = presented(2, base + ms(30));
        first.set_stamp(FrameStage::ProduceStart, base + ms(2));
        first.set_stamp(FrameStage::Acquired, base + ms(26));
        first.apply_drawable_reading(DrawableReading::Presented(stamp_ns(base + ms(38))));
        let mut held = FrameTimings::new(1);
        held.outcome = FrameOutcome::Overwritten;
        // Commit order differs from frame order.
        let records = [presented(3, base + ms(40)), held, first];
        let section = StartupSection::new(
            Some(stamp_ns(base)),
            Some(stamp_ns(base + ms(20))),
            &records,
            false,
        );
        section.validate("test").expect("valid");
        let frame = section.first_frame.expect("read");
        assert_eq!(frame.frame_id, 2);
        assert_eq!(
            (
                frame.produce_start_ns,
                frame.published_ns,
                frame.acquired_ns
            ),
            (
                Some(stamp_ns(base + ms(2))),
                None,
                Some(stamp_ns(base + ms(26)))
            )
        );
        assert_eq!(frame.presented_ns, Some(stamp_ns(base + ms(38))));
        assert_eq!(section.shown_to_visible_ns, Some(20_000_000));
        assert_eq!(section.visible_to_first_present_call_ns, Some(10_000_000));
        assert_eq!(section.shown_to_first_present_call_ns, Some(30_000_000));
    }

    #[test]
    fn a_wrapped_ring_or_a_missing_stamp_reads_none() {
        let base = Instant::now();
        let records = [presented(5, base)];
        let wrapped = StartupSection::new(Some(stamp_ns(base)), None, &records, true);
        wrapped.validate("test").expect("valid");
        assert_eq!(wrapped.first_frame, None);
        assert_eq!(
            (
                wrapped.shown_to_visible_ns,
                wrapped.shown_to_first_present_call_ns
            ),
            (None, None)
        );
        let mut wrong = StartupSection::new(Some(stamp_ns(base)), None, &records, false);
        wrong.validate("test").expect("valid");
        assert_eq!(
            wrong.first_frame.map(|frame| frame.presented_ns),
            Some(None)
        );
        wrong.ring_wrapped = true;
        assert!(wrong.validate("test").is_err());
    }
}
