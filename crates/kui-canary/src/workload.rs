//! What the B scenes count, and how the counts become readings.
//!
//! The dense chart, the feeds and the replay group add to one
//! [`WorkloadCounters`] per scene, from any thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_perf_schema::{Distribution, Metric, NotCapturedReason};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::t1::distribution;

/// Running totals of one scene's workload, shared by its charts and sources.
#[derive(Debug, Default)]
pub struct WorkloadCounters {
    /// Primitives the dense charts emitted.
    pub chart_primitives: AtomicU64,
    /// Text runs among them.
    pub text_runs: AtomicU64,
    /// ChartModel-sized clones made.
    pub model_clones: AtomicU64,
    /// Heap bytes those clones copied.
    pub clone_bytes: AtomicU64,
    /// Prints that found a slot in a 64-slot channel.
    pub prints_published: AtomicU64,
    /// Prints a full channel refused.
    pub prints_dropped: AtomicU64,
    /// 500-bar snapshot replacements published.
    pub snapshots_published: AtomicU64,
    /// Pointer and gesture events the charts handled.
    pub input_events: AtomicU64,
    /// Heap bytes cloned while handling them.
    pub input_clone_bytes: AtomicU64,
    /// Bars playback created (B3, B4).
    pub new_bars: AtomicU64,
    /// Publications a chart applied.
    pub publications: AtomicU64,
    /// Updates a chart applied in the same sample as another (coalesced).
    pub publications_coalesced: AtomicU64,
    /// Frames in which the scrub track checked the group (B3, B4).
    pub group_frames: AtomicU64,
    /// Those in which every chart showed the track's publication.
    pub group_consistent_frames: AtomicU64,
    /// Backfill pages and acquisition results that landed (B2, B4).
    pub landings: AtomicU64,
}

/// Add `by` to `counter`.
pub fn bump(counter: &AtomicU64, by: u64) {
    counter.fetch_add(by, Ordering::Relaxed);
}

/// Read `counter`.
pub fn read(counter: &AtomicU64) -> u64 {
    counter.load(Ordering::Relaxed)
}

/// A snapshot of [`WorkloadCounters`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadTotals {
    /// See [`WorkloadCounters::chart_primitives`].
    pub chart_primitives: u64,
    /// See [`WorkloadCounters::text_runs`].
    pub text_runs: u64,
    /// See [`WorkloadCounters::model_clones`].
    pub model_clones: u64,
    /// See [`WorkloadCounters::clone_bytes`].
    pub clone_bytes: u64,
    /// See [`WorkloadCounters::prints_published`].
    pub prints_published: u64,
    /// See [`WorkloadCounters::prints_dropped`].
    pub prints_dropped: u64,
    /// See [`WorkloadCounters::snapshots_published`].
    pub snapshots_published: u64,
    /// See [`WorkloadCounters::input_events`].
    pub input_events: u64,
    /// See [`WorkloadCounters::input_clone_bytes`].
    pub input_clone_bytes: u64,
    /// See [`WorkloadCounters::new_bars`].
    pub new_bars: u64,
    /// See [`WorkloadCounters::publications`].
    pub publications: u64,
    /// See [`WorkloadCounters::publications_coalesced`].
    pub publications_coalesced: u64,
    /// See [`WorkloadCounters::group_frames`].
    pub group_frames: u64,
    /// See [`WorkloadCounters::group_consistent_frames`].
    pub group_consistent_frames: u64,
    /// See [`WorkloadCounters::landings`].
    pub landings: u64,
}

impl WorkloadTotals {
    /// The counts since `base`.
    pub const fn since(&self, base: &Self) -> Self {
        Self {
            chart_primitives: self.chart_primitives.saturating_sub(base.chart_primitives),
            text_runs: self.text_runs.saturating_sub(base.text_runs),
            model_clones: self.model_clones.saturating_sub(base.model_clones),
            clone_bytes: self.clone_bytes.saturating_sub(base.clone_bytes),
            prints_published: self.prints_published.saturating_sub(base.prints_published),
            prints_dropped: self.prints_dropped.saturating_sub(base.prints_dropped),
            snapshots_published: self
                .snapshots_published
                .saturating_sub(base.snapshots_published),
            input_events: self.input_events.saturating_sub(base.input_events),
            input_clone_bytes: self
                .input_clone_bytes
                .saturating_sub(base.input_clone_bytes),
            new_bars: self.new_bars.saturating_sub(base.new_bars),
            publications: self.publications.saturating_sub(base.publications),
            publications_coalesced: self
                .publications_coalesced
                .saturating_sub(base.publications_coalesced),
            group_frames: self.group_frames.saturating_sub(base.group_frames),
            group_consistent_frames: self
                .group_consistent_frames
                .saturating_sub(base.group_consistent_frames),
            landings: self.landings.saturating_sub(base.landings),
        }
    }
}

impl WorkloadCounters {
    /// The totals now.
    pub fn totals(&self) -> WorkloadTotals {
        WorkloadTotals {
            chart_primitives: read(&self.chart_primitives),
            text_runs: read(&self.text_runs),
            model_clones: read(&self.model_clones),
            clone_bytes: read(&self.clone_bytes),
            prints_published: read(&self.prints_published),
            prints_dropped: read(&self.prints_dropped),
            snapshots_published: read(&self.snapshots_published),
            input_events: read(&self.input_events),
            input_clone_bytes: read(&self.input_clone_bytes),
            new_bars: read(&self.new_bars),
            publications: read(&self.publications),
            publications_coalesced: read(&self.publications_coalesced),
            group_frames: read(&self.group_frames),
            group_consistent_frames: read(&self.group_consistent_frames),
            landings: read(&self.landings),
        }
    }
}

/// A B scene's workload readings (`WL:414`, `:423-424`, `:438-439`, `:452`, `:461-462`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkloadReadings {
    /// Charts in the scene.
    pub charts: u64,
    /// Counts over the measured frames (T1) or the scene's life (T3).
    pub totals: WorkloadTotals,
    /// Primitives the charts emitted per frame.
    pub primitives_per_frame: Metric<Distribution>,
    /// Text runs among them.
    pub text_runs_per_frame: Metric<Distribution>,
    /// Model bytes cloned per frame, paints and input together.
    pub clone_bytes_per_frame: Metric<Distribution>,
    /// Input events the charts handled per frame (coalescing shows as more than one).
    pub events_per_frame: Metric<Distribution>,
    /// Bytes cloned per input event, over frames with events.
    pub clone_bytes_per_event: Metric<Distribution>,
    /// Bars playback created per frame.
    pub new_bars_per_frame: Metric<Distribution>,
    /// Updates applied in the same sample as another, per frame.
    pub publications_coalesced_per_frame: Metric<Distribution>,
}

#[derive(Clone, Default)]
struct Series {
    primitives: Vec<u64>,
    text_runs: Vec<u64>,
    clone_bytes: Vec<u64>,
    events: Vec<u64>,
    bytes_per_event: Vec<u64>,
    new_bars: Vec<u64>,
    coalesced: Vec<u64>,
}

impl Series {
    fn reserve(&mut self, frames: usize) {
        for values in [
            &mut self.primitives,
            &mut self.text_runs,
            &mut self.clone_bytes,
            &mut self.events,
            &mut self.bytes_per_event,
            &mut self.new_bars,
            &mut self.coalesced,
        ] {
            values.clear();
            values.reserve(frames);
        }
    }

    fn push(&mut self, delta: &WorkloadTotals) {
        self.primitives.push(delta.chart_primitives);
        self.text_runs.push(delta.text_runs);
        self.clone_bytes.push(delta.clone_bytes);
        self.events.push(delta.input_events);
        if let Some(per_event) = delta.input_clone_bytes.checked_div(delta.input_events) {
            self.bytes_per_event.push(per_event);
        }
        self.new_bars.push(delta.new_bars);
        self.coalesced.push(delta.publications_coalesced);
    }
}

struct ProbeState {
    /// `after_warmup` ran: the run has measured frames.
    armed: bool,
    /// The totals when the first measured frame began.
    start: Option<WorkloadTotals>,
    /// The totals when the latest measured frame began.
    last: Option<WorkloadTotals>,
    series: Series,
}

/// Per-frame workload readings from the `Scene` hooks of a T1 run:
/// `after_warmup` arms it, the first `before_frame` starts it, each later
/// one closes the previous frame, and `readings` closes the last.
pub struct WorkloadProbe {
    charts: u64,
    frames: usize,
    counters: Arc<WorkloadCounters>,
    state: Mutex<ProbeState>,
}

impl WorkloadProbe {
    /// A probe of `charts` charts, its series reserved for `frames` frames.
    pub fn new(charts: u64, counters: Arc<WorkloadCounters>, frames: u64) -> Self {
        let frames = usize::try_from(frames).unwrap_or(usize::MAX);
        let mut series = Series::default();
        series.reserve(frames);
        Self {
            charts,
            frames,
            counters,
            state: Mutex::new(ProbeState {
                armed: false,
                start: None,
                last: None,
                series,
            }),
        }
    }

    /// The counters the scene's charts and sources add to.
    pub const fn counters(&self) -> &Arc<WorkloadCounters> {
        &self.counters
    }

    /// Call from `Scene::after_warmup`. Warm-up work is not counted, nor is
    /// the settle and render the driver runs after this hook: the totals
    /// start with the first measured frame, as the series do.
    pub fn after_warmup(&self) {
        let mut state = self.state.lock();
        state.armed = true;
        state.start = None;
        state.last = None;
        state.series.reserve(self.frames);
    }

    /// Call from `Scene::drive_input`: the frame before this one is complete.
    pub fn before_frame(&self) {
        let now = self.counters.totals();
        let mut state = self.state.lock();
        if !state.armed {
            return;
        }
        if state.start.is_none() {
            state.start = Some(now);
        }
        if let Some(last) = state.last.replace(now) {
            state.series.push(&now.since(&last));
        }
    }

    /// The readings, the last frame included.
    pub fn readings(&self) -> WorkloadReadings {
        let now = self.counters.totals();
        let state = self.state.lock();
        if !state.armed {
            let unread = Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement);
            return WorkloadReadings {
                charts: self.charts,
                totals: now,
                primitives_per_frame: unread.clone(),
                text_runs_per_frame: unread.clone(),
                clone_bytes_per_frame: unread.clone(),
                events_per_frame: unread.clone(),
                clone_bytes_per_event: unread.clone(),
                new_bars_per_frame: unread.clone(),
                publications_coalesced_per_frame: unread,
            };
        }
        let mut series = state.series.clone();
        if let Some(last) = state.last {
            series.push(&now.since(&last));
        }
        WorkloadReadings {
            charts: self.charts,
            totals: state
                .start
                .map_or_else(WorkloadTotals::default, |start| now.since(&start)),
            primitives_per_frame: distribution(&series.primitives),
            text_runs_per_frame: distribution(&series.text_runs),
            clone_bytes_per_frame: distribution(&series.clone_bytes),
            events_per_frame: distribution(&series.events),
            clone_bytes_per_event: distribution(&series.bytes_per_event),
            new_bars_per_frame: distribution(&series.new_bars),
            publications_coalesced_per_frame: distribution(&series.coalesced),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_probe_records_one_sample_per_frame_after_warm_up() {
        let counters = Arc::new(WorkloadCounters::default());
        let probe = WorkloadProbe::new(6, Arc::clone(&counters), 3);
        bump(&counters.chart_primitives, 99);
        probe.after_warmup();
        for frame in 0..3_u64 {
            probe.before_frame();
            bump(&counters.chart_primitives, 100 * (frame + 1));
            bump(&counters.input_events, 2);
            bump(&counters.input_clone_bytes, 4_000);
        }
        let readings = probe.readings();
        assert_eq!(readings.charts, 6);
        assert_eq!(
            readings.totals.chart_primitives, 600,
            "warm-up work is not counted"
        );
        let primitives = readings
            .primitives_per_frame
            .measured()
            .copied()
            .expect("three frames");
        assert_eq!(
            (primitives.samples, primitives.p50, primitives.max),
            (3, 200, 300)
        );
        assert_eq!(
            readings.clone_bytes_per_event.measured().map(|d| d.p50),
            Some(2_000)
        );
    }

    #[test]
    fn the_settle_after_warm_up_is_not_counted() {
        let counters = Arc::new(WorkloadCounters::default());
        let probe = WorkloadProbe::new(1, Arc::clone(&counters), 2);
        probe.after_warmup();
        // The offscreen driver settles and renders once more after
        // `Scene::after_warmup`, before its first measured frame.
        bump(&counters.model_clones, 12);
        for _ in 0..2 {
            probe.before_frame();
            bump(&counters.model_clones, 2);
        }
        let readings = probe.readings();
        assert_eq!(
            readings.totals.model_clones, 4,
            "the totals cover the measured frames, as the series do"
        );
    }

    #[test]
    fn without_warm_up_the_readings_are_totals_only() {
        let counters = Arc::new(WorkloadCounters::default());
        bump(&counters.group_frames, 5);
        let readings = WorkloadProbe::new(4, counters, 0).readings();
        assert_eq!(readings.totals.group_frames, 5);
        assert_eq!(
            readings.primitives_per_frame,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement)
        );
    }

    #[test]
    fn counters_add_from_any_thread() {
        let counters = Arc::new(WorkloadCounters::default());
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let counters = Arc::clone(&counters);
                std::thread::spawn(move || {
                    for _ in 0..1_000 {
                        bump(&counters.chart_primitives, 1);
                    }
                })
            })
            .collect();
        for worker in workers {
            worker.join().expect("worker");
        }
        assert_eq!(read(&counters.chart_primitives), 4_000);
    }
}
