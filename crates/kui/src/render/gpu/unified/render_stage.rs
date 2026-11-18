//! The render stage's clock: the render-stage budget r(T) of the frame
//! being rendered and the instant its clock started.

use std::time::{Duration, Instant};

/// The render-stage budget r(T) of the frame being rendered and the
/// instant its clock started (ADR-047 rule R1; PF-15).
///
/// The compositor hands over r(T) and the instant the frame's render stage
/// began, the end of the render thread's selection less its composite
/// check (`FrameSnapshot::render_started_at`), before each frame
/// ([`Self::begin_stage`]). The renderer starts
/// the frame's clock ([`Self::begin_frame`]) and stops it
/// ([`Self::end_frame`]). Nothing here reads a clock: each read takes
/// `now`, so a caller reads the time once per decision, and a test can
/// hold it still. [`Self::remaining`] takes it as a closure, called only
/// while a frame runs.
///
/// The population gate owns the one instance a renderer has, for as long
/// as the boundary caches it gates exist. What is left of the budget is
/// read through `UnifiedRenderer::render_stage_remaining`, which the glyph
/// worker's raster cap will read.
#[derive(Clone, Copy, Debug)]
pub(crate) struct RenderStageBudget {
    budget: Duration,
    /// The start of the frame's render stage, handed over before the frame
    /// by a caller that knows it: [`Self::begin_frame`] takes it.
    stage_started: Option<Instant>,
    frame_started: Option<Instant>,
}

impl RenderStageBudget {
    /// A clock with budget `budget` and no frame running.
    pub(crate) const fn new(budget: Duration) -> Self {
        Self {
            budget,
            stage_started: None,
            frame_started: None,
        }
    }

    /// Take what the caller knows about the frame about to be rendered:
    /// `budget`, its render-stage budget r(T), and `started`, the instant
    /// its render stage began. The start bounds the next frame only:
    /// [`Self::begin_frame`] takes it, and [`Self::end_frame`] drops one no
    /// frame took. The budget stays until it is replaced.
    pub(crate) fn begin_stage(&mut self, budget: Duration, started: Option<Instant>) {
        self.budget = budget;
        self.stage_started = started;
    }

    /// Start the frame's clock: at the stage start [`Self::begin_stage`]
    /// handed over, else at `own_start()`, the renderer's own frame start.
    /// `own_start` is called only in the second case.
    pub(crate) fn begin_frame(&mut self, own_start: impl FnOnce() -> Instant) {
        self.frame_started = Some(self.stage_started.take().unwrap_or_else(own_start));
    }

    /// Stop the frame's clock, and drop a stage start that no frame took:
    /// the frame it was handed over for was skipped before it reached the
    /// renderer.
    pub(crate) fn end_frame(&mut self) {
        self.frame_started = None;
        self.stage_started = None;
    }

    /// Use `budget` for the frames that follow, leaving the clock as it is.
    #[cfg(test)]
    pub(crate) fn set_budget(&mut self, budget: Duration) {
        self.budget = budget;
    }

    /// The render-stage budget r(T).
    pub(crate) const fn budget(&self) -> Duration {
        self.budget
    }

    /// Time spent in the current frame at `now`: zero outside a frame.
    pub(crate) fn elapsed(&self, now: Instant) -> Duration {
        self.frame_started.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        })
    }

    /// What is left of r(T) at `now()`: zero once it is spent, and all of
    /// it outside a frame. `now` is called only while a frame runs: outside
    /// one nothing is spent, and the answer needs no clock.
    pub(crate) fn remaining(&self, now: impl FnOnce() -> Instant) -> Duration {
        self.frame_started.map_or(self.budget, |started| {
            self.budget
                .saturating_sub(now().saturating_duration_since(started))
        })
    }

    /// Whether work estimated at `estimate` can never fit a frame: its
    /// estimate alone exceeds r(T), so even a frame that has spent nothing
    /// would overrun. Re-arming such work would produce a frame per slot
    /// that defers it again.
    pub(crate) const fn never_fits(&self, estimate: Duration) -> bool {
        estimate.as_nanos() > self.budget.as_nanos()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::RenderStageBudget;

    const BUDGET: Duration = Duration::from_millis(2);

    #[test]
    fn a_handed_over_stage_start_is_the_frames_clock() {
        let taken = Instant::now();
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_stage(BUDGET, Some(taken));
        stage.begin_frame(|| unreachable!("the stage start is the frame's clock"));
        let now = taken + Duration::from_micros(500);
        assert_eq!(stage.elapsed(now), Duration::from_micros(500));
        assert_eq!(stage.remaining(|| now), Duration::from_micros(1_500));
    }

    #[test]
    fn without_a_stage_start_the_frame_runs_from_its_own_start() {
        let own = Instant::now();
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_stage(BUDGET, None);
        stage.begin_frame(|| own);
        assert_eq!(
            stage.elapsed(own + Duration::from_millis(1)),
            Duration::from_millis(1)
        );
    }

    #[test]
    fn a_stage_start_bounds_one_frame() {
        let taken = Instant::now();
        let own = taken + Duration::from_millis(10);
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_stage(BUDGET, Some(taken));
        stage.begin_frame(|| unreachable!("the first frame has a stage start"));
        stage.end_frame();
        stage.begin_frame(|| own);
        assert_eq!(stage.elapsed(own), Duration::ZERO);
    }

    #[test]
    fn end_frame_drops_a_stage_start_no_frame_took() {
        let taken = Instant::now();
        let own = taken + Duration::from_millis(10);
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_stage(BUDGET, Some(taken));
        stage.end_frame();
        stage.begin_frame(|| own);
        assert_eq!(stage.elapsed(own), Duration::ZERO);
    }

    #[test]
    fn outside_a_frame_nothing_is_spent_and_the_whole_budget_is_left() {
        let stage = RenderStageBudget::new(BUDGET);
        let later = Instant::now() + Duration::from_secs(1);
        assert_eq!(stage.elapsed(later), Duration::ZERO);
        assert_eq!(stage.remaining(|| later), BUDGET);
        assert_eq!(stage.budget(), BUDGET);
    }

    #[test]
    fn outside_a_frame_what_is_left_reads_no_clock() {
        let mut stage = RenderStageBudget::new(BUDGET);
        assert_eq!(stage.remaining(|| unreachable!("no frame runs")), BUDGET);
        stage.begin_stage(BUDGET, Some(Instant::now()));
        assert_eq!(
            stage.remaining(|| unreachable!("a stage start alone is no frame")),
            BUDGET
        );
    }

    #[test]
    fn what_is_left_is_zero_past_the_budget() {
        let start = Instant::now();
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_frame(|| start);
        assert_eq!(
            stage.remaining(|| start + Duration::from_millis(3)),
            Duration::ZERO
        );
    }

    #[test]
    fn work_never_fits_only_when_its_estimate_alone_exceeds_the_budget() {
        let stage = RenderStageBudget::new(BUDGET);
        assert!(!stage.never_fits(Duration::ZERO));
        assert!(
            !stage.never_fits(BUDGET),
            "an estimate equal to r(T) fits an empty frame"
        );
        assert!(stage.never_fits(BUDGET + Duration::from_nanos(1)));
    }

    #[test]
    fn a_new_stage_sets_the_budget_of_the_frame() {
        let mut stage = RenderStageBudget::new(BUDGET);
        stage.begin_stage(Duration::from_micros(750), None);
        assert_eq!(stage.budget(), Duration::from_micros(750));
        assert!(stage.never_fits(Duration::from_millis(1)));
    }
}
