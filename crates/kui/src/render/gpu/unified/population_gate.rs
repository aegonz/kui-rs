//! Boundary-population budget (MR-07, V1-D18).
//!
//! Populating a `RepaintBoundary`'s retained geometry takes a block in the
//! boundary buffers for each pipeline the slice draws with and one for its
//! indices, lists the slice's segments, and records the copies that fill
//! the blocks out of the frame's own buffers. When that would push the
//! frame past its render budget, the slice is drawn uncached this frame and
//! populates on the first later frame with slack. A population that does
//! not fit is never forced. The slice renders uncached until a frame has
//! slack. A boundary that never fits stays uncached until V5's
//! RetainedStore (ADR-046:368; charter:388). Transient depth and coalesced
//! population are not built (charter §6).
//!
//! The gate decides after the slice is tessellated. The tessellation is
//! what draws the slice this frame, populated or not, so it is not the
//! population's cost. What it produced says exactly what the population
//! retains ([`Upload`]), and the gate estimates only that (PF-12). The
//! rates of the estimate are learned from the populations the gate admits,
//! and each stays within fixed factors of its seed, so a run of stalled
//! populations cannot teach the gate to admit nothing (PF-19).
//!
//! The budget is the frame's render-stage budget r(T), and its clock runs
//! from the start of that stage. In a window that is the end of the render
//! thread's selection less its check's own time
//! ([`FrameSnapshot::render_started_at`](crate::render::FrameSnapshot::render_started_at)),
//! the same instant its render cost r starts at: the damage diff, the
//! encoder and the retained frame's preparation precede the renderer and
//! are render-stage work, so they count, and the render loop's wait for a
//! drawable before the end of its selection does not. The compositor hands
//! the instant over with the budget ([`PopulationGate::begin_stage`]). A
//! renderer nobody hands one to, such as an offscreen one, starts the clock
//! at its own frame start.

use std::time::{Duration, Instant};

use super::render_stage::RenderStageBudget;

/// Whether a boundary slice may populate the retained geometry cache now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Population {
    /// Populate this frame.
    Now,
    /// Leave the slice uncached this frame. A later frame with slack may
    /// populate it; nothing forces it.
    Defer,
}

/// What a population retains. It is read off the slice's tessellation, so
/// it is exact, and known before anything is retained.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Upload {
    /// Retained segments: one for each run of the slice's primitives that
    /// share a pipeline and a scissor. Each is one entry of the segment
    /// list; their vertices and indices share the population's blocks.
    pub(super) segments: usize,
    /// Vertex and index bytes the population's blocks hold. They are no
    /// part of the estimate: the copies that fill the blocks are recorded
    /// in the same time whatever they hold, and the GPU carries them out.
    /// The count is read only where the gate is checked to have been asked
    /// about exactly what was retained: by a debug assertion of the
    /// population, and by tests.
    pub(super) bytes: usize,
}

/// What a population costs the render thread: the two rates of the gate's
/// estimate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct UploadCost {
    /// A population of one segment, in nanoseconds.
    pub(super) fixed_ns: f64,
    /// Each further segment, in nanoseconds.
    pub(super) segment_ns: f64,
}

impl UploadCost {
    /// The estimate of `upload`, term by term: fixed, segments.
    fn terms(&self, upload: Upload) -> [f64; 2] {
        [
            self.fixed_ns,
            self.segment_ns * upload.segments.saturating_sub(1) as f64,
        ]
    }

    /// The rates, in the order of their [`Self::terms`].
    fn rates(&mut self) -> [&mut f64; 2] {
        [&mut self.fixed_ns, &mut self.segment_ns]
    }
}

/// The middle one of three measurements.
fn median(of: [f64; 3]) -> f64 {
    let [a, b, c] = of;
    a.max(b).min(a.min(b).max(c))
}

/// Per-renderer population budget. Its cost model is learned from measured
/// populations, and stays near the rates it was built with.
#[derive(Debug)]
pub(super) struct PopulationGate {
    /// The render stage's clock: r(T), the handed-over stage start and the
    /// frame start. The glyph worker's raster cap will read the same clock.
    stage: RenderStageBudget,
    /// The rates the gate was built with. A learned rate stays within
    /// fixed factors of its own ([`Self::record`]).
    seed: UploadCost,
    cost: UploadCost,
    /// What the last three samples of each rate measured it at, the latest
    /// last, in the order of [`UploadCost::terms`]. A rate that has had
    /// fewer samples has its seed in their place.
    measured: [[f64; 3]; 2],
    /// How many more populations the gate is handed before it learns from
    /// one ([`Self::COLD_POPULATIONS`]).
    cold_populations: u32,
    /// A clock a test holds still: [`Self::now`] reads it in place of the
    /// wall clock.
    #[cfg(test)]
    stopped_clock: Option<StoppedClock>,
    /// The last upload [`Self::record`] was handed, and what it took.
    #[cfg(test)]
    last_sample: Option<(Upload, Duration)>,
    /// How many times [`Self::now`] has been asked for the time.
    #[cfg(test)]
    clock_reads: std::sync::atomic::AtomicU64,
}

/// A clock a test holds still ([`PopulationGate::stop_clock`]; PF-20). It
/// moves only when the renderer has done a piece of [`Work`], by what the
/// test says that piece takes.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct StoppedClock {
    now: Instant,
    /// What each piece of work takes, at its [`Work`] as an index.
    takes: [Duration; Work::ALL.len()],
}

/// The pieces of a frame's work that a stopped clock moves on for
/// ([`PopulationGate::worked`]).
#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Work {
    /// Tessellating a boundary slice.
    Tessellation,
    /// Dropping what was still retained for a boundary that is populated.
    Release,
    /// Giving a populating slice batches of its own: the split of the
    /// batch its first primitives coalesced into, where they did. It is the
    /// first work a sample holds, and the clock moves on for it before the
    /// split is made: a sample whose clock starts after the split does not
    /// hold its time. [`Self::Copies`], the last, moves the clock after the
    /// recording.
    Split,
    /// Taking a population's blocks and listing its segments.
    Preparation,
    /// Folding the paint bounds of a population's body.
    PaintBounds,
    /// Recording the copies that fill a population's blocks.
    Copies,
}

#[cfg(test)]
impl Work {
    const ALL: [Self; 6] = [
        Self::Tessellation,
        Self::Release,
        Self::Split,
        Self::Preparation,
        Self::PaintBounds,
        Self::Copies,
    ];
}

impl PopulationGate {
    /// ADR-047's render-stage budget at 120 Hz (r ≤ 2.0 ms at steady p99):
    /// the budget a [`FrameSnapshot`](crate::render::FrameSnapshot) carries
    /// until the window task sets the frame's own.
    ///
    /// Each frame replaces it with its own r(T) through
    /// [`Self::begin_stage`].
    pub(super) const DEFAULT_BUDGET: Duration =
        crate::render::frame_snapshot::DEFAULT_RENDER_BUDGET;
    /// The cost assumed before the gate has learned from a population:
    /// twice the upper end of what retaining one was measured to take on
    /// the render thread, in a renderer that had populated before
    /// (optimized build, offscreen Metal device, Apple M4 Pro with little
    /// else running). That is the work [`Self::record`] is handed the time
    /// of: giving the slice batches of its own, taking its blocks, listing
    /// its segments and recording its copies. Overestimating only leaves a
    /// slice uncached, while underestimating admits a population that
    /// overruns the budget. [`Self::record`] corrects each rate from the
    /// populations that measure it. The factor of two is the seed's alone:
    /// a learned rate follows the median of what those populations
    /// measured, with no margin over it.
    ///
    /// It is not all a populating frame does and an uncached one does not.
    /// The frame also keeps the entry and folds the paint bounds of the
    /// body it retains; the fold grows with the body's primitives and not
    /// with its segments. A populating frame measured longer than an
    /// uncached one by about 4 ns for each rect, 3 ns for each chart
    /// primitive and 25 to 29 ns for each text run: by 17 µs for 4,000
    /// rects, 12 µs for the heavy chart scene below and 99 µs for 4,000
    /// text runs, where the populations themselves measured under 5 µs. The
    /// estimate has no term for that and no sample holds it, so a
    /// population admitted with exactly its estimate left takes its frame
    /// past the budget by that much. What one population spent there is
    /// spent when the next is gated, so a frame overruns by one body's
    /// share at the most.
    ///
    /// Measured: a population of one segment, 0.2 to 0.5 µs, from 168
    /// bytes to 1 MB; each further segment, 1.5 to 2.5 ns, one entry of
    /// the segment list. The 3,840 primitives of the
    /// `animated_boundary_heavy` scene alternate between three pipelines
    /// and retain 3,168 segments, in 5 to 7 µs. Behind a boundary whose
    /// batch its first primitives coalesced into, the scene's population
    /// splits that batch, which moves its other 3,167 batches up by one:
    /// 8.5 to 9 µs, about 1 ns more for each segment, and about half of
    /// what the seed puts the scene at. Behind the tessellation of 4 MB of
    /// text, which leaves the caches cold, one segment measured up to
    /// 1.6 µs, and with every core of the machine busy up to 4.5 µs, where
    /// the scene measured 19 µs: over the seed, and what the learned rates
    /// are for. A renderer's first population of one segment measured 3 to
    /// 138 µs and its third about 1 µs, where the thirtieth measured
    /// 0.2 µs ([`Self::COLD_POPULATIONS`]).
    ///
    /// There is no rate for the bytes. Recording the copies takes 0.1 to
    /// 0.2 µs whatever they hold, and the copying is the GPU's: a command
    /// buffer of that scene's four copies, 3.6 MB, was finished 20 to 80 µs
    /// later than one that copies four bytes, out of a GPU budget of 2.5 ms
    /// at 120 Hz, and no difference showed in a whole frame. That time is
    /// not the render thread's, so r(T) does not bound it.
    pub(super) const SEED: UploadCost = UploadCost {
        fixed_ns: 1_000.0,
        segment_ns: 5.0,
    };
    /// How many populations a gate is handed before it learns from one.
    ///
    /// A renderer's first populations run code and touch buffers that
    /// nothing has warmed, and take many times what a later one does
    /// ([`Self::SEED`] has the measurements). They are admitted on the
    /// seed like any other, and none is a sample of what the next one
    /// costs. The count is the renderer's own: nothing shared between
    /// renderers is read on the frame path, and a second window's renderer
    /// sets its own first populations aside.
    const COLD_POPULATIONS: u32 = 30;
    /// How many times its seed a learned rate may reach (PF-19).
    ///
    /// The gate learns only from the populations it admits, so a rate that
    /// has risen until nothing fits can never come down. Stalls raise a
    /// rate with no cost behind them: a population measured while its
    /// thread was descheduled reads as milliseconds. With every rate at its
    /// ceiling (4 µs and 20 ns at [`Self::SEED`]) a population of one
    /// segment is estimated at 4 µs and the 3,168 segments of the heavy
    /// chart scene at 67 µs. Either fits any frame with that much of its
    /// budget left, so the gate cannot close on everything, and each rate
    /// comes down again with the populations that sample it.
    ///
    /// What it costs: where a population truly costs more than four times
    /// the seed, about eight times what was measured, the gate
    /// underestimates it and admits an overrun of the difference. A
    /// renderer's first population is one. The fold of the body's paint
    /// bounds, which no rate estimates, comes on top of either
    /// ([`Self::SEED`]).
    const CEILING_OVER_SEED: f64 = 4.0;
    /// How many times a learned rate fits into its seed at the least
    /// (PF-19): a rate never falls below an eighth of its seed, a quarter
    /// to a half of what was measured. Samples that measured nothing would
    /// otherwise take a rate towards zero, and an estimate of nothing fits
    /// every budget.
    const SEED_OVER_FLOOR: f64 = 8.0;

    /// A gate that estimates with `seed` until it has measured populations,
    /// and never with rates far from it.
    pub(super) fn new(budget: Duration, seed: UploadCost) -> Self {
        Self {
            stage: RenderStageBudget::new(budget),
            seed,
            cost: seed,
            measured: [[seed.fixed_ns; 3], [seed.segment_ns; 3]],
            cold_populations: Self::COLD_POPULATIONS,
            #[cfg(test)]
            stopped_clock: None,
            #[cfg(test)]
            last_sample: None,
            #[cfg(test)]
            clock_reads: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// Take what the caller knows about the frame about to be rendered:
    /// `budget`, the render-stage budget r(T) of its refresh period, and
    /// `stage_started`, the instant its render stage began (PF-15).
    ///
    /// Budgets follow the display's refresh period (ADR-047 rule R1,
    /// `StageBudgets::for_period`): 2 ms at 120 Hz and 0.73 ms at 240 Hz.
    ///
    /// The stage start bounds the next frame only: [`Self::begin_frame`]
    /// takes it, and [`Self::end_frame`] drops one no frame took.
    pub(super) fn begin_stage(&mut self, budget: Duration, stage_started: Option<Instant>) {
        self.stage.begin_stage(budget, stage_started);
    }

    /// Start a frame's budget clock: at the render stage start
    /// [`Self::begin_stage`] handed over, else at `own_start()`, the
    /// renderer's own frame start. The clock is read only in the second
    /// case.
    pub(super) fn begin_frame(&mut self, own_start: impl FnOnce() -> Instant) {
        self.stage.begin_frame(own_start);
    }

    /// Use `budget` for the frames that follow. They are handed no render
    /// stage start, so each runs from its own.
    #[cfg(test)]
    pub(super) fn set_budget(&mut self, budget: Duration) {
        self.stage.set_budget(budget);
    }

    /// Past the populations a gate learns nothing from
    /// ([`Self::COLD_POPULATIONS`]): the next one it is handed is a sample.
    #[cfg(test)]
    pub(super) fn warmed(mut self) -> Self {
        self.cold_populations = 0;
        self
    }

    /// The rates the gate estimates with now.
    #[cfg(test)]
    pub(super) fn cost(&self) -> UploadCost {
        self.cost
    }

    /// The clock the gate reads when a slice's population is gated, and
    /// around the work a population is measured by: the wall clock.
    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        {
            self.clock_reads
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if let Some(clock) = self.stopped_clock {
                return clock.now;
            }
        }
        Instant::now()
    }

    /// How many times [`Self::now`] has been asked for the time, stopped
    /// clock or not: each is a read of the wall clock outside a test.
    #[cfg(test)]
    pub(super) fn clock_reads(&self) -> u64 {
        self.clock_reads.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hold the gate's clock at `at` (PF-20): [`Self::now`] reads `at`
    /// until the renderer has done a piece of work `takes` names, and each
    /// such piece moves it on by the time given with it
    /// ([`Self::worked`]). Nothing else moves it, so what a frame has spent
    /// when its slice is gated, and what a population is found to have
    /// taken, do not depend on how the test's thread was scheduled.
    #[cfg(test)]
    pub(super) fn stop_clock(&mut self, at: Instant, takes: &[(Work, Duration)]) {
        let mut clock = StoppedClock {
            now: at,
            takes: [Duration::ZERO; Work::ALL.len()],
        };
        for &(work, took) in takes {
            clock.takes[work as usize] = took;
        }
        self.stopped_clock = Some(clock);
    }

    /// The renderer has just done `work`: a stopped clock moves on by what
    /// its test says that takes. A clock read before this point has not
    /// seen the work.
    #[cfg(test)]
    pub(super) fn worked(&mut self, work: Work) {
        if let Some(clock) = &mut self.stopped_clock {
            clock.now += clock.takes[work as usize];
        }
    }

    /// The last upload [`Self::record`] was handed, and what it took:
    /// `None` until one was.
    #[cfg(test)]
    pub(super) fn last_sample(&self) -> Option<(Upload, Duration)> {
        self.last_sample
    }

    /// Time spent in the current frame at `now`: zero outside a frame.
    pub(super) fn elapsed(&self, now: Instant) -> Duration {
        self.stage.elapsed(now)
    }

    /// Estimated cost of `upload`.
    pub(super) fn estimate(&self, upload: Upload) -> Duration {
        let nanos: f64 = self.cost.terms(upload).iter().sum();
        // Saturates: an estimate too large to count never fits.
        Duration::from_nanos(nanos as u64)
    }

    /// Whether `upload` fits the frame, `elapsed` into it. It never admits
    /// over budget: a population that does not fit is deferred however
    /// often it is retried (ADR-046:368).
    pub(super) fn admit(&self, upload: Upload, elapsed: Duration) -> Population {
        if elapsed.saturating_add(self.estimate(upload)) <= self.stage.budget() {
            Population::Now
        } else {
            Population::Defer
        }
    }

    /// Learn from an admitted `upload` that took `took`: the giving of its
    /// slice batches of its own, the taking of its blocks, the listing of
    /// its segments and the recording of its copies.
    ///
    /// Each term of the estimate takes its share of `took`: a term that
    /// made up a third of the estimate is taken to have cost a third of
    /// what the population took, and that, over the count of its unit, is
    /// what the population measured the term's rate at. The sample cannot
    /// tell which rate was wrong, so each moves by as much of the error as
    /// it is of the estimate. A term of nothing takes nothing: a population
    /// of one segment says nothing about what a further segment costs, and
    /// leaves that rate alone.
    ///
    /// A rate follows the median of its last three measurements: one
    /// population moves it towards the middle one of the three, so a
    /// measurement far from the other two is never what the rate moves to.
    /// A population that ran while its thread was descheduled takes
    /// milliseconds; at face value it would raise every later estimate
    /// with no cost behind it. Among populations that took what they were
    /// estimated at, one such moves nothing. Two of the last three are the
    /// median themselves, in a row or not, and do raise the rate: a
    /// population that truly costs more than its estimate has to, or the
    /// same overrun is admitted again.
    ///
    /// One population moves a rate a quarter of the way to that median,
    /// which counts for no more than twice the rate and no less than half
    /// of it: a rate rises by a quarter at most and falls by an eighth at
    /// most. Underestimating is the costlier error, so a rate falls more
    /// slowly than it rises. What a run of stalls can do is bounded
    /// besides: the rate stays between an eighth of its seed and four times
    /// it ([`Self::SEED_OVER_FLOOR`], [`Self::CEILING_OVER_SEED`]; PF-19).
    /// Nothing else draws a rate back to its seed.
    ///
    /// Some populations are no sample:
    ///
    /// - One of no segments (PF-26). A body that tessellated to nothing has
    ///   its entry retained and nothing written, so what that took is not
    ///   what a population of one segment costs. Nor is it one of the
    ///   gate's first populations: it ran none of the code they warm.
    /// - The first [`Self::COLD_POPULATIONS`] the gate is handed.
    /// - One a boundary buffer had to grow for, which took as long as a
    ///   stall: the renderer does not hand it over.
    pub(super) fn record(&mut self, upload: Upload, took: Duration) {
        #[cfg(test)]
        {
            self.last_sample = Some((upload, took));
        }
        if upload.segments == 0 {
            return;
        }
        if self.cold_populations > 0 {
            self.cold_populations -= 1;
            return;
        }
        let terms = self.cost.terms(upload);
        let estimate: f64 = terms.iter().sum();
        let took = took.as_nanos() as f64;
        // How many of its unit the upload held of each term.
        let counts = [1.0, upload.segments.saturating_sub(1) as f64];
        let seeds = [self.seed.fixed_ns, self.seed.segment_ns];
        let rates = self.cost.rates();
        for (((rate, measured), (term, count)), seed) in rates
            .into_iter()
            .zip(&mut self.measured)
            .zip(terms.into_iter().zip(counts))
            .zip(seeds)
        {
            if term <= 0.0 {
                // The upload held none of this rate's unit, or the rate is
                // zero: it has no share to take, and a zero stays zero.
                continue;
            }
            measured.rotate_left(1);
            measured[2] = took * (term / estimate) / count;
            let sample = median(*measured).clamp(*rate / 2.0, *rate * 2.0);
            let learned = *rate + (sample - *rate) / 4.0;
            // `max` then `min`, not `clamp`, which panics when the floor is
            // above the ceiling (a negative seed).
            *rate = learned
                .max(seed / Self::SEED_OVER_FLOOR)
                .min(seed * Self::CEILING_OVER_SEED);
        }
    }

    /// End the frame: its budget clock stops. A render stage start that no
    /// frame took goes too: the frame it was handed over for was skipped
    /// before it reached the renderer.
    pub(super) fn end_frame(&mut self) {
        self.stage.end_frame();
    }

    /// The render stage's clock, which the renderer reads for
    /// `UnifiedRenderer::render_stage_remaining` and for the never-fits test
    /// of `UnifiedRenderer::defer_render_work`.
    pub(super) const fn stage(&self) -> &RenderStageBudget {
        &self.stage
    }
}

impl Default for PopulationGate {
    fn default() -> Self {
        Self::new(Self::DEFAULT_BUDGET, Self::SEED)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The render-stage budget r(T) of ADR-047 rule R1 at 120 Hz: 2 ms.
    fn budget_at_120_hz() -> Duration {
        kui_frame::StageBudgets::for_period(
            Duration::from_nanos(8_333_333),
            kui_frame::LATCH_RESERVE,
        )
        .render
    }

    /// r(T) at 240 Hz: 0.73 ms.
    fn budget_at_240_hz() -> Duration {
        kui_frame::StageBudgets::for_period(
            Duration::from_nanos(4_166_666),
            kui_frame::LATCH_RESERVE,
        )
        .render
    }

    /// Round rates: 10 us for a population of one segment, 1 us for each
    /// further segment.
    const COST: UploadCost = UploadCost {
        fixed_ns: 10_000.0,
        segment_ns: 1_000.0,
    };

    /// A gate at [`COST`] and the 120 Hz budget, past the populations it
    /// learns nothing from.
    fn gate() -> PopulationGate {
        PopulationGate::new(budget_at_120_hz(), COST).warmed()
    }

    /// An upload of one segment that holds `bytes` bytes.
    fn one_segment(bytes: usize) -> Upload {
        Upload { segments: 1, bytes }
    }

    /// An upload of `segments` segments.
    fn segments(segments: usize) -> Upload {
        Upload { segments, bytes: 0 }
    }

    /// An upload [`COST`] estimates at 100 us: 10 us fixed, and 90 further
    /// segments.
    fn a_100_us_upload() -> Upload {
        segments(91)
    }

    #[test]
    fn the_budgets_are_those_of_rule_r1() {
        assert_eq!(budget_at_120_hz(), Duration::from_millis(2));
        assert_eq!(budget_at_240_hz(), Duration::from_nanos(728_204));
        assert_eq!(budget_at_120_hz(), PopulationGate::DEFAULT_BUDGET);
    }

    #[test]
    fn an_upload_is_estimated_from_its_segments() {
        let gate = gate();
        assert_eq!(gate.estimate(segments(1)), Duration::from_micros(10));
        // The fixed term covers the first segment.
        assert_eq!(gate.estimate(segments(5)), Duration::from_micros(14));
        assert_eq!(gate.estimate(a_100_us_upload()), Duration::from_micros(100));
        // A body that tessellated to nothing still costs the population.
        assert_eq!(gate.estimate(segments(0)), Duration::from_micros(10));
    }

    /// The copies that fill a population's blocks are recorded in the same
    /// time whatever they hold, and the GPU carries them out: megabytes add
    /// nothing to what the render thread spends.
    #[test]
    fn the_bytes_of_an_upload_are_no_part_of_its_estimate() {
        let gate = PopulationGate::default();
        let megabytes = Upload {
            segments: 5,
            bytes: 4_000_000,
        };
        assert_eq!(gate.estimate(megabytes), gate.estimate(segments(5)));
    }

    #[test]
    fn a_population_that_fits_the_budget_runs_now() {
        assert_eq!(
            gate().admit(a_100_us_upload(), Duration::from_micros(500)),
            Population::Now
        );
    }

    #[test]
    fn a_population_that_would_overrun_the_budget_is_deferred() {
        assert_eq!(
            gate().admit(a_100_us_upload(), Duration::from_micros(1_950)),
            Population::Defer
        );
    }

    #[test]
    fn a_deferred_population_runs_on_the_first_frame_with_slack() {
        let mut gate = gate();
        assert_eq!(
            gate.admit(a_100_us_upload(), Duration::from_micros(1_950)),
            Population::Defer
        );
        gate.end_frame();
        assert_eq!(
            gate.admit(a_100_us_upload(), Duration::ZERO),
            Population::Now
        );
    }

    #[test]
    fn an_oversized_population_is_never_admitted_over_budget() {
        let mut gate = gate();
        // 10,000 further segments at 1 us each never fit a 2 ms budget. The
        // slice renders uncached on every frame; nothing forces the
        // population (ADR-046:368).
        for _ in 0..24 {
            assert_eq!(
                gate.admit(segments(10_001), Duration::ZERO),
                Population::Defer
            );
            gate.end_frame();
        }
    }

    /// What 4,000 sharp rects retain, as measured (PF-12): one segment of
    /// 16,000 unified vertices and 24,000 indices, 672 kB. Tessellating
    /// them took 0.13 ms of the frame.
    const FOUR_THOUSAND_RECTS: Upload = Upload {
        segments: 1,
        bytes: 672_000,
    };
    /// What the 3,840 primitives of the `animated_boundary_heavy` scene
    /// retain: 3,168 segments, because its lines, rects and paths alternate
    /// between three pipelines.
    const THE_HEAVY_CHART_SCENE: Upload = Upload {
        segments: 3_168,
        bytes: 3_643_392,
    };
    /// What the frame that draws that scene uncached had spent when it was
    /// done: 0.63 ms, more than it has spent when the scene's slice is
    /// gated.
    const THE_HEAVY_CHART_SCENE_DRAWN: Duration = Duration::from_micros(630);

    /// PF-12: a seed of 4,000 ns per primitive put 4,000 rects at 16 ms,
    /// and nothing over 500 primitives was ever populated at 120 Hz. They
    /// are one segment.
    #[test]
    fn four_thousand_rects_fit_both_budgets_at_the_seed() {
        let mut gate = PopulationGate::default();
        let tessellated = Duration::from_micros(130);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Now
        );
        gate.begin_stage(budget_at_240_hz(), None);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Now
        );
    }

    /// The scene's 3,168 segments are one list of that many entries. At the
    /// seed they are estimated at 16.8 us, about twice what they measured,
    /// or more ([`PopulationGate::SEED`]): the frame that tessellates the
    /// scene retains it, at either refresh rate. Only a frame with less of
    /// its budget left than the estimate leaves it uncached.
    #[test]
    fn the_heavy_chart_scene_fits_both_budgets_at_the_seed() {
        let mut gate = PopulationGate::default();
        let estimate = gate.estimate(THE_HEAVY_CHART_SCENE);
        // 1 us, and 3,167 further segments at 5 ns.
        assert_eq!(estimate, Duration::from_nanos(16_835));
        for budget in [budget_at_120_hz(), budget_at_240_hz()] {
            gate.begin_stage(budget, None);
            assert_eq!(
                gate.admit(THE_HEAVY_CHART_SCENE, THE_HEAVY_CHART_SCENE_DRAWN),
                Population::Now,
                "a budget of {budget:?}"
            );
            let all_but_the_estimate = budget - estimate;
            assert_eq!(
                gate.admit(THE_HEAVY_CHART_SCENE, all_but_the_estimate),
                Population::Now,
                "a budget of {budget:?}"
            );
            assert_eq!(
                gate.admit(
                    THE_HEAVY_CHART_SCENE,
                    all_but_the_estimate + Duration::from_nanos(1)
                ),
                Population::Defer,
                "a budget of {budget:?}"
            );
        }
    }

    #[test]
    fn populations_of_one_segment_teach_the_fixed_term() {
        let mut gate = gate();
        // Two that took 6 us where 10 us were estimated.
        for _ in 0..2 {
            gate.record(one_segment(100), Duration::from_micros(6));
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                // 10 000 + (6 000 - 10 000) / 4.
                fixed_ns: 9_000.0,
                ..COST
            }
        );
    }

    /// Each term of the estimate takes its share of what a population took.
    /// A sample cannot tell which rate was wrong, so both move, each by as
    /// much of the error as it is of the estimate.
    #[test]
    fn a_population_of_many_segments_teaches_each_term_its_share() {
        let mut gate = gate();
        // 10 us fixed and 10 further segments at 1 us each: half of the
        // estimate each. Two such populations took 30 us: 15 us for the
        // fixed term, and 1.5 us for each of the ten segments.
        for _ in 0..2 {
            gate.record(segments(11), Duration::from_micros(30));
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                // 10 000 + (15 000 - 10 000) / 4.
                fixed_ns: 11_250.0,
                // 1 000 + (1 500 - 1 000) / 4.
                segment_ns: 1_125.0,
            }
        );
    }

    /// PF-12, sequence (a) of the review: under a model that costed a
    /// population by its primitives, ten one-rect populations taught the
    /// gate 12,400 ns per primitive, and a 256-rect table no longer fitted.
    /// A population of one segment has no further segment to measure: it
    /// teaches the fixed term only, however slow it was.
    #[test]
    fn populations_of_one_segment_teach_the_segment_rate_nothing() {
        let mut gate = gate();
        // One rect: 4 vertices and 6 indices, 168 bytes.
        for _ in 0..10 {
            gate.record(one_segment(168), Duration::from_micros(71));
        }
        let learned = gate.cost();
        assert!(learned.fixed_ns > COST.fixed_ns);
        assert_eq!(learned.segment_ns, COST.segment_ns);
    }

    /// PF-12, sequence (b): ten 256-rect populations taught the
    /// per-primitive model 361 ns per primitive. A body in one pipeline,
    /// whatever its size, says nothing about what a segment costs.
    #[test]
    fn populations_in_one_pipeline_leave_the_segment_rate_alone() {
        let mut gate = PopulationGate::default().warmed();
        let seed = gate.cost();
        // 256 rects: 1,024 vertices and 1,536 indices.
        let table = one_segment(1_024 * 36 + 1_536 * 4);
        for _ in 0..10 {
            gate.record(table, Duration::from_nanos(300));
            gate.record(FOUR_THOUSAND_RECTS, Duration::from_nanos(300));
        }
        let learned = gate.cost();
        assert!(
            learned.fixed_ns < seed.fixed_ns,
            "the populations taught the fixed term"
        );
        assert_eq!(learned.segment_ns, seed.segment_ns);
    }

    /// What a one-rect population takes when its thread is descheduled in
    /// the middle of it: the review's 10 ms.
    const STALLED: Duration = Duration::from_millis(10);

    /// A population that ran while its thread was descheduled took
    /// milliseconds. Taken at face value it raises every later estimate
    /// with no cost behind it. A rate follows the median of its last three
    /// measurements, so one stall among populations that took what they
    /// were estimated at moves nothing.
    #[test]
    fn one_stalled_population_moves_no_rate() {
        let mut gate = gate();
        let steady = Duration::from_micros(10);
        for took in [steady, steady, STALLED, steady, steady] {
            gate.record(one_segment(0), took);
            assert_eq!(gate.cost(), COST, "after one that took {took:?}");
        }

        // Nor does it as the first population a gate learns from.
        let mut gate = self::gate();
        gate.record(segments(11), STALLED);
        assert_eq!(gate.cost(), COST);
    }

    /// A population that truly costs more than its estimate has to raise
    /// the rate, or the same overrun is admitted again. The second slow one
    /// in a row does, by a quarter at most. The two outvote the population
    /// after them as well, whatever it took, and the rate rises once more;
    /// the one after that outvotes them, and the rate starts back.
    #[test]
    fn two_slow_populations_in_a_row_raise_a_rate_by_a_quarter_at_most() {
        let mut gate = gate();
        let as_estimated = Duration::from_micros(10);
        for (took, fixed_ns) in [
            (STALLED, 10_000.0),
            (STALLED, 12_500.0),
            // 12 500 * 1.25.
            (as_estimated, 15_625.0),
            // 15 625 + (10 000 - 15 625) / 4.
            (as_estimated, 14_218.75),
        ] {
            gate.record(one_segment(0), took);
            assert_eq!(
                gate.cost(),
                UploadCost { fixed_ns, ..COST },
                "after one that took {took:?}"
            );
        }
    }

    /// Underestimating admits a population that overruns the budget, so a
    /// rate comes down more slowly than it goes up.
    #[test]
    fn two_fast_populations_in_a_row_lower_a_rate_by_an_eighth_at_most() {
        let mut gate = gate();
        gate.record(one_segment(0), Duration::ZERO);
        assert_eq!(gate.cost(), COST);
        gate.record(one_segment(0), Duration::ZERO);
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 8_750.0,
                ..COST
            }
        );
    }

    /// Nothing draws a learned rate back to its seed. The segment rate that
    /// two slow populations raised stays where they put it through any
    /// number of populations of one segment, which are no sample of it.
    #[test]
    fn a_learned_rate_stays_where_its_samples_put_it() {
        let mut gate = gate();
        for _ in 0..2 {
            gate.record(segments(11), Duration::from_micros(30));
        }
        assert_eq!(gate.cost().segment_ns, 1_125.0);
        for _ in 0..1_000 {
            gate.record(one_segment(0), Duration::from_micros(10));
        }
        assert_eq!(gate.cost().segment_ns, 1_125.0);
    }

    /// The rule in plain numbers, for populations of one segment at a fixed
    /// term of 10 us: what each took, the median of the last three (the
    /// gate's own 10 us stands for the ones before the first), and the
    /// fixed term after a quarter of the way to that median. All in
    /// nanoseconds.
    #[test]
    fn a_rate_follows_the_median_of_its_last_three_measurements() {
        let mut gate = gate();
        for (took, median, fixed_ns) in [
            (20_000, 10_000, 10_000.0),
            (15_000, 15_000, 11_250.0),
            (10_000, 15_000, 12_187.5),
            // A stall: the median is one of the two before it.
            (100_000, 15_000, 12_890.625),
            (20_000, 20_000, 14_667.968_75),
        ] {
            gate.record(one_segment(0), Duration::from_nanos(took));
            assert_eq!(
                gate.cost().fixed_ns,
                fixed_ns,
                "after one that took {took} ns: the median is {median} ns"
            );
        }
    }

    /// A rate of zero stays zero: a model with no cost (a test's, to rule
    /// the estimate out) learns none.
    #[test]
    fn a_free_cost_model_learns_nothing() {
        let free = UploadCost {
            fixed_ns: 0.0,
            segment_ns: 0.0,
        };
        let mut gate = PopulationGate::new(budget_at_120_hz(), free).warmed();
        for _ in 0..3 {
            gate.record(a_100_us_upload(), Duration::from_millis(1));
        }
        assert_eq!(gate.cost(), free);
        assert_eq!(gate.estimate(a_100_us_upload()), Duration::ZERO);
    }

    // ---------- PF-19: a learned rate stays near its seed ----------

    /// One sharp rect: one segment of 4 vertices and 6 indices, 168 bytes.
    const ONE_RECT: Upload = Upload {
        segments: 1,
        bytes: 168,
    };
    /// 1,001 segments: at any rates between the floors and the ceilings,
    /// nearly all of the estimate is the segments'.
    const MANY_SEGMENTS: Upload = Upload {
        segments: 1_001,
        bytes: 0,
    };
    /// A stall so long that every rate reads it as more than twice what it
    /// expected, also of 1,000 segments.
    const LONG_STALL: Duration = Duration::from_secs(1);
    /// How far into its frame each population of the review's sequence
    /// reached the gate.
    const REACHED: Duration = Duration::from_micros(250);

    /// PF-19, the review's sequence: at the seed and the 120 Hz budget,
    /// one-rect populations, each admitted 250 us into its frame and each
    /// stalled. With nothing to bound it, every stall after the first
    /// raises the fixed term by a quarter, and a run long enough takes it
    /// past the whole budget. From then on nothing is admitted, so nothing
    /// can teach the rate down, and no boundary is retained again in that
    /// process. The fixed term stops at four times its seed instead: 21
    /// stalls take it there, and after a hundred more one rect is still
    /// admitted.
    #[test]
    fn stalled_populations_do_not_close_the_gate() {
        let mut gate = PopulationGate::default().warmed();
        for population in 1..=21 {
            assert_eq!(
                gate.admit(ONE_RECT, REACHED),
                Population::Now,
                "population {population} fitted its estimate"
            );
            gate.record(ONE_RECT, STALLED);
        }
        assert_eq!(
            gate.admit(ONE_RECT, REACHED),
            Population::Now,
            "after 21 stalls one rect is estimated at {:?}",
            gate.estimate(ONE_RECT)
        );
        // The fixed term stopped at four times its seed: 4 us.
        assert_eq!(gate.cost().fixed_ns, 4_000.0);
        assert_eq!(gate.estimate(ONE_RECT), Duration::from_micros(4));

        // However long the stalls go on.
        for _ in 0..100 {
            gate.record(ONE_RECT, STALLED);
        }
        assert_eq!(gate.admit(ONE_RECT, REACHED), Population::Now);
        assert_eq!(gate.cost().fixed_ns, 4_000.0);
    }

    /// PF-19: a rate that stalls took to its ceiling comes back. The first
    /// good sample moves nothing: two of the last three are still stalls.
    /// Each one after it lowers the rate by an eighth until it is within
    /// twice the cost, and then moves it a quarter of the way there: 20
    /// one-rect populations at 0.5 us bring the estimate from 4 us to
    /// within a tenth of that. The gate admits every one of them, which is
    /// what lets it learn.
    #[test]
    fn good_populations_bring_a_rate_back_from_its_ceiling() {
        let mut gate = PopulationGate::default().warmed();
        for _ in 0..21 {
            gate.record(ONE_RECT, STALLED);
        }
        let good = Duration::from_nanos(500);
        let within_a_tenth =
            |gate: &PopulationGate| gate.estimate(ONE_RECT).abs_diff(good) <= good / 10;
        let record_good = |gate: &mut PopulationGate, sample: u32| {
            assert_eq!(
                gate.admit(ONE_RECT, REACHED),
                Population::Now,
                "good sample {sample} is admitted at an estimate of {:?}",
                gate.estimate(ONE_RECT)
            );
            gate.record(ONE_RECT, good);
        };
        for sample in 1..=19 {
            record_good(&mut gate, sample);
        }
        assert!(
            !within_a_tenth(&gate),
            "after 19 good samples: {:?}",
            gate.estimate(ONE_RECT)
        );
        record_good(&mut gate, 20);
        assert!(
            within_a_tenth(&gate),
            "after 20 good samples: {:?}",
            gate.estimate(ONE_RECT)
        );
    }

    /// PF-19: no rate rises above four times its seed, whatever its samples
    /// measured.
    #[test]
    fn no_rate_rises_above_four_times_its_seed() {
        let mut gate = gate();
        for _ in 0..10 {
            gate.record(one_segment(0), LONG_STALL);
            gate.record(MANY_SEGMENTS, LONG_STALL);
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 40_000.0,
                segment_ns: 4_000.0,
            }
        );
    }

    /// PF-19: no rate falls below an eighth of its seed. A run of samples
    /// that measured nothing (a clock too coarse for them) would otherwise
    /// take a rate towards zero, and an estimate of nothing fits every
    /// budget.
    #[test]
    fn no_rate_falls_below_an_eighth_of_its_seed() {
        let mut gate = gate();
        for _ in 0..20 {
            gate.record(one_segment(0), Duration::ZERO);
            gate.record(MANY_SEGMENTS, Duration::ZERO);
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 1_250.0,
                segment_ns: 125.0,
            }
        );
    }

    /// PF-19: the floors are no way round the budget. With every rate at
    /// its floor the heavy chart scene is still estimated at 2.1 us (0.125
    /// us, and 3,167 further segments at 0.625 ns), under half of what it
    /// measured. A frame with less of its budget left than that does not
    /// populate it, at either refresh rate and however often it is offered.
    #[test]
    fn at_every_floor_a_population_still_has_to_fit_the_budget() {
        let mut gate = PopulationGate::default().warmed();
        for _ in 0..40 {
            gate.record(ONE_RECT, Duration::ZERO);
            gate.record(MANY_SEGMENTS, Duration::ZERO);
        }
        let seed = PopulationGate::SEED;
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: seed.fixed_ns / 8.0,
                segment_ns: seed.segment_ns / 8.0,
            }
        );
        let estimate = gate.estimate(THE_HEAVY_CHART_SCENE);
        assert_eq!(estimate, Duration::from_nanos(2_104));
        for budget in [budget_at_120_hz(), budget_at_240_hz()] {
            gate.begin_stage(budget, None);
            let all_but_the_estimate = budget - estimate;
            assert_eq!(
                gate.admit(THE_HEAVY_CHART_SCENE, all_but_the_estimate),
                Population::Now
            );
            for _ in 0..24 {
                assert_eq!(
                    gate.admit(
                        THE_HEAVY_CHART_SCENE,
                        all_but_the_estimate + Duration::from_nanos(1)
                    ),
                    Population::Defer
                );
                gate.end_frame();
            }
        }
    }

    /// PF-19, what the ceilings leave open and what they cost. With every
    /// rate at its ceiling (4 us and 20 ns) 4,000 rects are estimated at
    /// 4 us and the heavy chart scene at 67 us, several times what they
    /// measured ([`PopulationGate::SEED`]). Both still fit either budget
    /// after their tessellation, so the gate cannot close on them. What it
    /// costs is a frame near the end of its budget: at 240 Hz the scene is
    /// deferred in one that has spent 0.67 ms, which the seed's estimate
    /// populates it in.
    #[test]
    fn at_every_ceiling_the_heavy_chart_scene_still_populates_at_both_refresh_rates() {
        let mut gate = PopulationGate::default().warmed();
        for _ in 0..10 {
            gate.record(ONE_RECT, LONG_STALL);
            gate.record(MANY_SEGMENTS, LONG_STALL);
        }
        let seed = PopulationGate::SEED;
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: seed.fixed_ns * 4.0,
                segment_ns: seed.segment_ns * 4.0,
            }
        );
        assert_eq!(gate.estimate(FOUR_THOUSAND_RECTS), Duration::from_micros(4));
        assert_eq!(
            gate.estimate(THE_HEAVY_CHART_SCENE),
            Duration::from_nanos(67_340)
        );
        for budget in [budget_at_120_hz(), budget_at_240_hz()] {
            gate.begin_stage(budget, None);
            assert_eq!(
                gate.admit(FOUR_THOUSAND_RECTS, Duration::from_micros(130)),
                Population::Now,
                "a budget of {budget:?}"
            );
            assert_eq!(
                gate.admit(THE_HEAVY_CHART_SCENE, THE_HEAVY_CHART_SCENE_DRAWN),
                Population::Now,
                "a budget of {budget:?}"
            );
        }

        let spent = Duration::from_micros(670);
        let at_the_seed = PopulationGate::new(budget_at_240_hz(), seed);
        assert_eq!(
            at_the_seed.admit(THE_HEAVY_CHART_SCENE, spent),
            Population::Now
        );
        assert_eq!(gate.admit(THE_HEAVY_CHART_SCENE, spent), Population::Defer);

        // The scene is admitted at the ceilings, so it can teach both rates
        // down again: three populations of it at the 7 us it measured.
        let at_the_ceilings = gate.cost();
        for _ in 0..3 {
            gate.record(THE_HEAVY_CHART_SCENE, Duration::from_micros(7));
        }
        let learned = gate.cost();
        assert!(learned.fixed_ns < at_the_ceilings.fixed_ns);
        assert!(learned.segment_ns < at_the_ceilings.segment_ns);
        assert_eq!(gate.admit(THE_HEAVY_CHART_SCENE, spent), Population::Now);
    }

    // ---------- PF-26: an upload of nothing is not a sample ----------

    /// PF-26: a body that tessellated to nothing (an empty label) retains
    /// no segment. Nothing is written for it, so what it took says nothing
    /// about what a population of one segment costs. The gate here has just
    /// seen one population that took no time at all: a second sample of the
    /// fixed term, whatever it measured below the rate, would lower it.
    #[test]
    fn an_upload_of_no_segments_teaches_nothing() {
        let mut gate = gate();
        gate.record(one_segment(0), Duration::ZERO);
        for took in [Duration::ZERO, Duration::from_nanos(300), LONG_STALL] {
            gate.record(segments(0), took);
            assert_eq!(gate.cost(), COST, "it took {took:?}");
        }
    }

    // ---------- A renderer's first populations are no samples ----------

    /// A renderer's first populations run code and touch buffers that
    /// nothing has warmed, and take many times what a later one does
    /// ([`PopulationGate::SEED`]). The gate learns from none of the first
    /// thirty, and keeps none of them among the measurements a rate
    /// follows: the thirty-first is a first sample, which alone moves
    /// nothing, and the thirty-second moves the rate.
    #[test]
    fn the_first_thirty_populations_teach_nothing() {
        let mut gate = PopulationGate::new(budget_at_120_hz(), COST);
        for population in 1..=31 {
            gate.record(one_segment(0), STALLED);
            assert_eq!(gate.cost(), COST, "after population {population}");
        }
        gate.record(one_segment(0), STALLED);
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 12_500.0,
                ..COST
            }
        );
    }

    /// PF-26: an upload of no segments is not one of the thirty either. It
    /// ran none of the code a population warms.
    #[test]
    fn an_upload_of_no_segments_is_not_one_of_the_first_thirty() {
        let mut gate = PopulationGate::new(budget_at_120_hz(), COST);
        for _ in 0..100 {
            gate.record(segments(0), STALLED);
        }
        for population in 1..=31 {
            gate.record(one_segment(0), STALLED);
            assert_eq!(gate.cost(), COST, "after population {population}");
        }
        gate.record(one_segment(0), STALLED);
        assert_eq!(gate.cost().fixed_ns, 12_500.0);
    }

    #[test]
    fn elapsed_runs_from_begin_frame_until_end_frame() {
        let mut gate = gate();
        let start = Instant::now();
        assert_eq!(gate.elapsed(start), Duration::ZERO);
        gate.begin_frame(|| start);
        assert_eq!(
            gate.elapsed(start + Duration::from_millis(3)),
            Duration::from_millis(3)
        );
        gate.end_frame();
        assert_eq!(
            gate.elapsed(start + Duration::from_millis(3)),
            Duration::ZERO
        );
    }

    /// PF-15: the render stage begins at the stage start the render thread
    /// hands over, before the renderer's own frame start, and r(T) runs
    /// from there. Damage diffing, the encoder and the retained frame's
    /// preparation come before the renderer's frame start, so a clock
    /// started there forgives them.
    #[test]
    fn a_frame_whose_render_prefix_spent_the_budget_admits_nothing() {
        let mut gate = gate();
        let budget = budget_at_120_hz();
        let stage_started = Instant::now();
        // The frame spent its whole 2 ms before the renderer began.
        let encode_started = stage_started + budget;
        gate.begin_stage(budget, Some(stage_started));
        gate.begin_frame(|| encode_started);

        // A slice reached 10 us into the encode.
        let now = encode_started + Duration::from_micros(10);
        assert_eq!(gate.elapsed(now), budget + Duration::from_micros(10));
        assert_eq!(
            gate.admit(one_segment(0), gate.elapsed(now)),
            Population::Defer
        );
    }

    #[test]
    fn a_frame_handed_a_stage_start_never_reads_its_own() {
        let mut gate = gate();
        gate.begin_stage(budget_at_120_hz(), Some(Instant::now()));
        gate.begin_frame(|| unreachable!("the render stage start is the frame's clock"));
    }

    /// An offscreen renderer has no render thread to hand it a stage start:
    /// its budget runs from its own frame start.
    #[test]
    fn a_frame_with_no_stage_start_runs_from_its_own_start() {
        let mut gate = gate();
        let own_start = Instant::now();
        gate.begin_stage(budget_at_120_hz(), None);
        gate.begin_frame(|| own_start);
        assert_eq!(
            gate.elapsed(own_start + Duration::from_micros(300)),
            Duration::from_micros(300)
        );
    }

    #[test]
    fn a_stage_start_bounds_one_frame_only() {
        let mut gate = gate();
        let stage_started = Instant::now();
        gate.begin_stage(budget_at_120_hz(), Some(stage_started));
        gate.begin_frame(|| unreachable!("the first frame has a stage start"));

        // The next frame was handed none, and nothing ended the first (an
        // offscreen caller need not finalize its frames): the old instant
        // must not bound it.
        let own_start = stage_started + Duration::from_secs(1);
        gate.begin_frame(|| own_start);
        assert_eq!(gate.elapsed(own_start), Duration::ZERO);
    }

    /// A frame whose acquire fails after the hand-over never reaches the
    /// renderer. Its stage start must not become the next frame's.
    #[test]
    fn end_frame_drops_a_stage_start_no_frame_used() {
        let mut gate = gate();
        let stage_started = Instant::now();
        gate.begin_stage(budget_at_120_hz(), Some(stage_started));
        gate.end_frame();

        let own_start = stage_started + Duration::from_secs(1);
        gate.begin_frame(|| own_start);
        assert_eq!(gate.elapsed(own_start), Duration::ZERO);
    }

    #[test]
    fn begin_stage_sets_the_budget_of_the_frame() {
        let mut gate = gate();
        let elapsed = Duration::from_micros(700);
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Now);
        gate.begin_stage(Duration::from_micros(750), None);
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Defer);
    }

    #[test]
    fn a_faster_display_defers_what_the_120_hz_budget_admits() {
        // A 100 us upload, 0.65 ms into the frame: it fits the 2 ms render
        // budget at 120 Hz, but not r(T) at 240 Hz, which ADR-047 rule R1
        // puts at 0.73 ms.
        let mut gate = gate();
        let elapsed = Duration::from_micros(650);
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Now);
        gate.set_budget(budget_at_240_hz());
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Defer);
    }
}
