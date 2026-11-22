//! The late latch's per-frame join: a frame's UI, render
//! and GPU costs, matched by frame id, so the estimator never sums one
//! frame's u with another frame's r or g.
//!
//! The three arrive at different times. A frame's u is known when its
//! publish returns; its r comes with the render thread's presented feedback
//! for it ([`crate::Presented::render_cost`]), which the loop takes on its
//! next iteration; its GPU time comes one to four frames later, with a later
//! frame's present. The window task, and the headless loop that mirrors it,
//! keep the frames still waiting in a [`StageCostJoin`], a fixed array of
//! [`JOIN_PENDING`] entries keyed by `frame_id % JOIN_PENDING`, and feed the
//! scheduler one `SchedulerEvent::StageCosts` per frame once all three are
//! in. Until a frame completes, the estimator keeps the samples of the frames
//! that did.
//!
//! The sum counts every instant of a frame's chain once. r runs from the
//! render start to the present call's return. The GPU time the host's GPU-end
//! ring measures runs from the submit's return, which comes before the present
//! call, so it overlaps r by the present call ([`RenderCost::present_call`]).
//! The GPU term is therefore the GPU's end minus the present call's return:
//! the measured time less that overlap, at most one period.
//!
//! Feedback arrives in frame order and the wake slot keeps only the newest of
//! each, so a frame older than one whose feedback has arrived, and still
//! waiting for that kind of feedback, will never get it. It is dropped and
//! counted ([`StageCostJoin::abandoned`]). So is a frame the render thread
//! never presented (it skipped an identical composite or an occluded
//! window, or a newer frame displaced it) when a newer frame takes its
//! entry. A presented frame whose entry a newer frame takes while it waits
//! for its GPU time is counted apart ([`StageCostJoin::lapped`]): the array
//! was too small for how far the GPU lags, so that count stays 0 at a steady
//! frame rate. No method allocates, locks or reads a clock.

use std::time::Duration;

/// Frames the join holds while they wait for their render and GPU costs.
///
/// GPU times lag one to four frames (the GPU-end ring holds four), so eight
/// leave room for a frame whose render feedback is late as well.
pub const JOIN_PENDING: usize = 8;

/// What the render thread reports for a presented frame: its render cost
/// and the present call inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RenderCost {
    /// r: the check plus the render start to the present call's return,
    /// the acquire wait left out.
    pub render: Duration,
    /// The submit's return to the present call's return, on the clock the
    /// GPU time is measured on. The GPU time starts at the submit's return,
    /// so it overlaps `render` by this span.
    pub present_call: Duration,
}

/// Where a frame's GPU term comes from, decided when its render cost
/// arrives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuTerm {
    /// Its own measured GPU time, which arrives later.
    Measured,
    /// A fixed cost, since none will be measured for it: the unmeasured
    /// constant, or the GPU budget while the GPU is behind.
    Fixed(Duration),
}

/// One frame's three stage costs, as the estimator sums them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JoinedCosts {
    /// The frame they belong to.
    pub frame_id: u64,
    /// u: the step's start to its first reading after the publish returned.
    pub ui: Duration,
    /// r ([`RenderCost::render`]).
    pub render: Duration,
    /// g: the GPU's end after the present call's return (the measured time
    /// less [`RenderCost::present_call`], at most one period), or the fixed
    /// cost [`GpuTerm::Fixed`] named.
    pub gpu: Duration,
}

impl JoinedCosts {
    /// u + r + g, the sample the estimator records.
    pub fn serial(&self) -> Duration {
        self.ui + self.render + self.gpu
    }
}

/// One published frame waiting for its costs.
#[derive(Clone, Copy, Debug)]
struct Pending {
    frame_id: u64,
    ui: Duration,
    render: Option<RenderCost>,
    term: Option<GpuTerm>,
    /// The measured GPU time from the submit's return, and the cap.
    measured: Option<(Duration, Duration)>,
}

impl Pending {
    const fn new(frame_id: u64, ui: Duration) -> Self {
        Self {
            frame_id,
            ui,
            render: None,
            term: None,
            measured: None,
        }
    }

    fn complete(&self) -> Option<JoinedCosts> {
        let render = self.render?;
        let gpu = match self.term? {
            GpuTerm::Fixed(cost) => cost,
            GpuTerm::Measured => {
                let (from_submit, cap) = self.measured?;
                from_submit.saturating_sub(render.present_call).min(cap)
            }
        };
        Some(JoinedCosts {
            frame_id: self.frame_id,
            ui: self.ui,
            render: render.render,
            gpu,
        })
    }

    /// It waits for a measured GPU time that has not arrived.
    fn waits_for_gpu(&self) -> bool {
        self.term == Some(GpuTerm::Measured) && self.measured.is_none()
    }
}

/// The pending frames, keyed by `frame_id % JOIN_PENDING`. See the module
/// docs.
#[derive(Clone, Debug)]
pub struct StageCostJoin {
    pending: [Option<Pending>; JOIN_PENDING],
    /// The newest frame a measured GPU time arrived for.
    newest_gpu: Option<u64>,
    lapped: u64,
    abandoned: u64,
}

impl Default for StageCostJoin {
    fn default() -> Self {
        Self::new()
    }
}

impl StageCostJoin {
    /// No frame pending.
    pub const fn new() -> Self {
        Self {
            pending: [None; JOIN_PENDING],
            newest_gpu: None,
            lapped: 0,
            abandoned: 0,
        }
    }

    /// Frame `frame_id` was published and its step cost `ui`. It takes its
    /// entry. A frame still waiting there is dropped: counted as lapped if
    /// it was presented and waits for its GPU time, as abandoned otherwise
    /// (it was never presented, so no feedback will come).
    pub fn note_ui(&mut self, frame_id: u64, ui: Duration) {
        let entry = &mut self.pending[Self::index(frame_id)];
        match *entry {
            Some(waiting) if waiting.frame_id != frame_id && waiting.waits_for_gpu() => {
                self.lapped += 1;
            }
            Some(waiting) if waiting.frame_id != frame_id => self.abandoned += 1,
            _ => {}
        }
        *entry = Some(Pending::new(frame_id, ui));
    }

    /// The render thread presented frame `frame_id` with `render` (`None`:
    /// it measured no render cost, so the frame never completes), and its
    /// GPU term comes from `term`. Returns the frame's costs if that
    /// completed it.
    ///
    /// Every older frame still waiting for its render cost is dropped: the
    /// render thread presents in frame order and the slot keeps the newest
    /// feedback, so theirs will never come.
    pub fn note_render(
        &mut self,
        frame_id: u64,
        render: Option<RenderCost>,
        term: GpuTerm,
    ) -> Option<JoinedCosts> {
        self.abandon_older(frame_id, |waiting| waiting.render.is_none());
        let index = Self::index(frame_id);
        let mut entry = self.pending[index].filter(|waiting| waiting.frame_id == frame_id)?;
        let lost_gpu = term == GpuTerm::Measured
            && entry.measured.is_none()
            && self.newest_gpu.is_some_and(|newest| newest > frame_id);
        let Some(render) = render.filter(|_| !lost_gpu) else {
            self.pending[index] = None;
            self.abandoned += 1;
            return None;
        };
        entry.render = Some(render);
        entry.term = Some(term);
        self.settle(index, entry)
    }

    /// The GPU's time for frame `frame_id`, measured from its submit's
    /// return, and the cap on its term (the native period). Returns the
    /// frame's costs if that completed it.
    ///
    /// Every older frame still waiting for a measured GPU time is dropped:
    /// the slot keeps the newest and the ring reports frames in order, so
    /// theirs will never come.
    pub fn note_gpu(
        &mut self,
        frame_id: u64,
        from_submit: Duration,
        cap: Duration,
    ) -> Option<JoinedCosts> {
        self.newest_gpu = Some(
            self.newest_gpu
                .map_or(frame_id, |newest| newest.max(frame_id)),
        );
        self.abandon_older(frame_id, Pending::waits_for_gpu);
        let index = Self::index(frame_id);
        let mut entry = self.pending[index].filter(|waiting| waiting.frame_id == frame_id)?;
        entry.measured = Some((from_submit, cap));
        self.settle(index, entry)
    }

    /// Presented frames dropped because a newer frame took their entry while
    /// they waited for their GPU time: the array was too small for how far
    /// the GPU lags. 0 at a steady frame rate.
    pub const fn lapped(&self) -> u64 {
        self.lapped
    }

    /// Frames dropped because their render cost or GPU time will never
    /// arrive. That includes every published frame the render thread did
    /// not present (a skip or a displaced frame), so it is read beside the
    /// skipped presents, not expected to be 0.
    pub const fn abandoned(&self) -> u64 {
        self.abandoned
    }

    /// Frames waiting.
    pub fn pending(&self) -> usize {
        self.pending.iter().flatten().count()
    }

    const fn index(frame_id: u64) -> usize {
        (frame_id % JOIN_PENDING as u64) as usize
    }

    /// Store `entry` at `index`, or clear it and return its costs if it is
    /// complete.
    fn settle(&mut self, index: usize, entry: Pending) -> Option<JoinedCosts> {
        let joined = entry.complete();
        self.pending[index] = joined.is_none().then_some(entry);
        joined
    }

    fn abandon_older(&mut self, frame_id: u64, waits: impl Fn(&Pending) -> bool) {
        for entry in &mut self.pending {
            if entry.is_some_and(|waiting| waiting.frame_id < frame_id && waits(&waiting)) {
                *entry = None;
                self.abandoned += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{GpuTerm, JOIN_PENDING, JoinedCosts, RenderCost, StageCostJoin};

    const PERIOD: Duration = Duration::from_nanos(8_333_333);

    const fn us(micros: u64) -> Duration {
        Duration::from_micros(micros)
    }

    const fn cost(render: u64, present_call: u64) -> RenderCost {
        RenderCost {
            render: us(render),
            present_call: us(present_call),
        }
    }

    /// The overlap is counted once: r ends at the present call's return,
    /// the measured GPU time starts at the submit's return, 400 µs earlier.
    /// The chain is u 300 + r 1,200 + GPU after the present call
    /// (1,000 − 400) = 2,100 µs. Summed as recorded it would be 2,500 µs,
    /// and every frame would start 400 µs early.
    #[test]
    fn the_gpu_term_starts_at_the_present_calls_return() {
        let mut join = StageCostJoin::new();
        join.note_ui(1, us(300));
        assert_eq!(
            join.note_render(1, Some(cost(1_200, 400)), GpuTerm::Measured),
            None
        );
        let joined = join.note_gpu(1, us(1_000), PERIOD).expect("complete");
        assert_eq!(joined.gpu, us(600));
        assert_eq!(joined.serial(), us(2_100), "not 2,500: one present call");
        assert_eq!(join.pending(), 0);
    }

    /// Frame 5's g arrives before frame 6's r, as it does
    /// when the GPU lags a frame. Frame 5's sample is its own three costs;
    /// taking the newest of each would sum u6, r6 and g5.
    #[test]
    fn stage_costs_never_mix_frames() {
        let mut join = StageCostJoin::new();
        join.note_ui(5, us(100));
        assert_eq!(
            join.note_render(5, Some(cost(500, 0)), GpuTerm::Measured),
            None
        );
        join.note_ui(6, us(900));
        assert_eq!(
            join.note_gpu(5, us(2_000), PERIOD),
            Some(JoinedCosts {
                frame_id: 5,
                ui: us(100),
                render: us(500),
                gpu: us(2_000),
            })
        );
        assert_eq!(
            join.note_render(6, Some(cost(3_000, 0)), GpuTerm::Measured),
            None,
            "frame 6 waits for its own GPU time"
        );
        let six = join.note_gpu(6, us(700), PERIOD).expect("frame 6");
        assert_eq!((six.ui, six.render, six.gpu), (us(900), us(3_000), us(700)));
    }

    /// The race the wake slot allows: a take of the presented feedback that
    /// a store raced finds nothing, so the GPU time is taken first.
    #[test]
    fn a_gpu_time_taken_before_the_render_cost_waits_for_it() {
        let mut join = StageCostJoin::new();
        join.note_ui(3, us(200));
        assert_eq!(join.note_gpu(3, us(1_500), PERIOD), None);
        let joined = join
            .note_render(3, Some(cost(800, 300)), GpuTerm::Measured)
            .expect("complete");
        assert_eq!(joined.gpu, us(1_200), "the overlap is the render cost's");
    }

    #[test]
    fn a_fixed_gpu_term_completes_with_the_render_cost() {
        let mut join = StageCostJoin::new();
        join.note_ui(1, us(100));
        let joined = join
            .note_render(1, Some(cost(400, 50)), GpuTerm::Fixed(us(500)))
            .expect("complete");
        assert_eq!(joined.serial(), us(1_000), "a fixed term is not reduced");
        assert_eq!(
            join.note_gpu(1, us(9_000), PERIOD),
            None,
            "a later measurement of a completed frame changes nothing"
        );
    }

    /// A stall longer than a period cannot be hidden by latching earlier.
    #[test]
    fn the_gpu_term_is_at_most_the_cap() {
        let mut join = StageCostJoin::new();
        join.note_ui(1, Duration::ZERO);
        join.note_render(1, Some(cost(100, 100)), GpuTerm::Measured);
        let joined = join.note_gpu(1, us(30_000), PERIOD).expect("complete");
        assert_eq!(joined.gpu, PERIOD);
    }

    /// Frame 1 maps to frame 9's entry: a GPU that lags eight frames laps
    /// the array. The lapped frame was presented and waits for its GPU
    /// time; it is counted and its late GPU time finds nothing.
    #[test]
    fn a_lapped_pending_entry_is_counted_and_dropped() {
        let mut join = StageCostJoin::new();
        join.note_ui(1, us(100));
        assert_eq!(
            join.note_render(1, Some(cost(100, 0)), GpuTerm::Measured),
            None
        );
        for frame in 2..=JOIN_PENDING as u64 {
            join.note_ui(frame, us(100));
        }
        assert_eq!(join.lapped(), 0);
        join.note_ui(9, us(100));
        assert_eq!(join.lapped(), 1, "frame 9 took frame 1's entry");
        assert_eq!(join.pending(), JOIN_PENDING);
        assert_eq!(join.note_gpu(1, us(300), PERIOD), None);
        assert_eq!(join.abandoned(), 0, "a lapped frame is counted once");
        let nine = join
            .note_render(9, Some(cost(100, 0)), GpuTerm::Fixed(us(1)))
            .expect("frame 9 keeps the entry");
        assert_eq!(nine.frame_id, 9);
    }

    /// The render thread presents nothing for a frame it skips (an
    /// identical composite, an occluded window), so a run of skips leaves
    /// entries no feedback will reach. A newer frame taking one counts it
    /// as abandoned, not lapped: the array was not too small.
    #[test]
    fn a_frame_never_presented_is_not_lapped() {
        let mut join = StageCostJoin::new();
        for frame in 1..=JOIN_PENDING as u64 + 1 {
            join.note_ui(frame, us(100));
        }
        assert_eq!((join.lapped(), join.abandoned()), (0, 1));
        assert_eq!(join.pending(), JOIN_PENDING);
    }

    /// Feedback comes in frame order, newest only: once frame 6's render
    /// cost is in, frame 5's will never come; once frame 7's GPU time is
    /// in, frame 6's will never come.
    #[test]
    fn feedback_that_will_never_come_drops_the_frame() {
        let mut join = StageCostJoin::new();
        for frame in 5..=7 {
            join.note_ui(frame, us(100));
        }
        assert_eq!(
            join.note_render(6, Some(cost(200, 0)), GpuTerm::Measured),
            None
        );
        assert_eq!(join.abandoned(), 1, "frame 5 was never presented");
        assert_eq!(
            join.note_render(7, Some(cost(200, 0)), GpuTerm::Measured),
            None
        );
        assert!(join.note_gpu(7, us(300), PERIOD).is_some());
        assert_eq!(join.abandoned(), 2, "frame 6's GPU time was overwritten");
        assert_eq!(join.pending(), 0);
    }

    /// A render cost that arrives after a newer frame's GPU time, and
    /// waits for a measured one, can never complete.
    #[test]
    fn a_render_cost_behind_a_newer_gpu_time_drops_the_frame() {
        let mut join = StageCostJoin::new();
        join.note_ui(4, us(100));
        join.note_ui(5, us(100));
        assert_eq!(join.note_gpu(5, us(300), PERIOD), None);
        assert_eq!(
            join.note_render(4, Some(cost(200, 0)), GpuTerm::Measured),
            None
        );
        assert_eq!((join.abandoned(), join.pending()), (1, 1));
        assert!(
            join.note_render(5, Some(cost(200, 0)), GpuTerm::Measured)
                .is_some()
        );
    }

    #[test]
    fn a_frame_without_a_render_cost_is_dropped() {
        let mut join = StageCostJoin::new();
        join.note_ui(2, us(100));
        assert_eq!(join.note_render(2, None, GpuTerm::Fixed(us(1))), None);
        assert_eq!((join.abandoned(), join.pending()), (1, 0));
    }

    #[test]
    fn costs_of_an_unpublished_frame_are_ignored() {
        let mut join = StageCostJoin::new();
        assert_eq!(
            join.note_render(3, Some(cost(1, 0)), GpuTerm::Fixed(us(1))),
            None
        );
        assert_eq!(join.note_gpu(3, us(1), PERIOD), None);
        assert_eq!((join.lapped(), join.abandoned(), join.pending()), (0, 0, 0));
    }
}
