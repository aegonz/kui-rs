//! Boundary-population budget (MR-07, V1-D18).
//!
//! Populating a `RepaintBoundary`'s retained geometry is an upload: the
//! slice's tessellated vertices and indices are copied into retained GPU
//! slots, one for each pipeline it draws with and one for its indices. One
//! first cache-hit frame measured 15.98 ms of encode and 11.05 ms of GPU,
//! with a pair of slots for every segment. When the upload would push the
//! frame past its render budget, the slice is drawn uncached this frame and
//! populates on the first later frame with slack. A population that does
//! not fit is never forced. The slice renders uncached until a frame has
//! slack. A boundary that never fits stays uncached until V5's
//! RetainedStore (ADR-046:368; charter:388). Transient depth and coalesced
//! population are not built (charter §6).
//!
//! The gate decides after the slice is tessellated. The tessellation is
//! what draws the slice this frame, populated or not, so it is not the
//! population's cost. What it produced says exactly what the upload holds
//! ([`Upload`]), and the gate estimates only that (PF-12). The rates of the
//! estimate are learned from the uploads the gate admits, and each stays
//! within fixed factors of its seed, so a run of stalled uploads cannot
//! teach the gate to admit nothing (PF-19).
//!
//! The budget is the frame's render-stage budget r(T), and its clock runs
//! from the start of that stage. In a window that is the instant the render
//! thread took the frame, the same instant its render cost r starts at: the
//! damage diff, the encoder and the retained frame's preparation follow the
//! take and precede the renderer, and they are render-stage work. The
//! compositor hands the instant over with the budget
//! ([`PopulationGate::begin_stage`]). A renderer nobody hands one to, such
//! as an offscreen one, starts the clock at its own frame start.

use std::time::{Duration, Instant};

/// Whether a boundary slice may populate the retained geometry cache now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Population {
    /// Populate this frame.
    Now,
    /// Leave the slice uncached this frame. A later frame with slack may
    /// populate it; nothing forces it.
    Defer,
}

/// What a population uploads to the retained buffers. It is read off the
/// slice's tessellation, so it is exact, and known before anything is
/// uploaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Upload {
    /// Retained segments: one for each run of the slice's primitives that
    /// share a pipeline and a scissor. Each is one entry of the segment
    /// list; their vertices and indices share the population's slots.
    pub(super) segments: usize,
    /// Vertex and index bytes copied.
    pub(super) bytes: usize,
}

/// What an upload costs: the three rates of the gate's estimate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct UploadCost {
    /// A population of one segment, before its bytes, in nanoseconds.
    pub(super) fixed_ns: f64,
    /// Each further segment, in nanoseconds.
    pub(super) segment_ns: f64,
    /// Each byte, in nanoseconds.
    pub(super) byte_ns: f64,
}

impl UploadCost {
    /// The estimate of `upload`, term by term: fixed, segments, bytes.
    fn terms(&self, upload: Upload) -> [f64; 3] {
        [
            self.fixed_ns,
            self.segment_ns * upload.segments.saturating_sub(1) as f64,
            self.byte_ns * upload.bytes as f64,
        ]
    }
}

/// Per-renderer population budget. Its cost model is learned from measured
/// uploads, and stays near the rates it was built with.
#[derive(Debug)]
pub(super) struct PopulationGate {
    budget: Duration,
    /// The rates the gate was built with. A learned rate stays within
    /// fixed factors of its own ([`Self::record`]).
    seed: UploadCost,
    cost: UploadCost,
    /// The start of the frame's render stage, handed over before the frame
    /// by a caller that knows it: [`Self::begin_frame`] takes it.
    stage_started: Option<Instant>,
    frame_started: Option<Instant>,
    /// A clock a test holds still: [`Self::now`] reads it in place of the
    /// wall clock.
    #[cfg(test)]
    stopped_clock: Option<StoppedClock>,
}

/// A clock a test holds still ([`PopulationGate::stop_clock`]; PF-20). It
/// moves only when a slice has been tessellated, by what the test says a
/// tessellation takes.
#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct StoppedClock {
    now: Instant,
    tessellation: Duration,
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
    /// The cost assumed before the first measured upload: about twice what
    /// the PF-12 measurement found on the machine it ran on (optimized
    /// build, offscreen Metal device). Overestimating only leaves a slice
    /// uncached, while underestimating admits an upload that overruns the
    /// budget. [`Self::record`] corrects each rate from the uploads that
    /// measure it.
    ///
    /// Measured: a population of one segment, 8.5 µs; each further
    /// segment, 4.9 µs (a slot allocation in two buffers and a queue write
    /// to each); each byte, 0.12 ns in an upload of megabytes and up to
    /// 0.3 ns in one of 50 kB. The cost follows the segments, not the
    /// primitives. 4,000 rects are one segment of 672 kB and upload in
    /// 0.1 ms. The 3,840 primitives of the `animated_boundary_heavy` scene
    /// alternate between three pipelines, retain 3,168 segments and take
    /// 15.5 ms. The seed this one replaces, 4,000 ns per primitive, was
    /// that scene's cost: it put the rects at 16 ms too, and nothing over
    /// 500 primitives was ever populated at 120 Hz.
    pub(super) const SEED: UploadCost = UploadCost {
        fixed_ns: 20_000.0,
        segment_ns: 10_000.0,
        byte_ns: 0.3,
    };
    /// The share of an upload's estimate that one term must make up for
    /// the upload to be a sample of that term's rate ([`Self::record`]).
    const DOMINANT_SHARE: f64 = 0.75;
    /// How many times its seed a learned rate may reach (PF-19).
    ///
    /// The gate learns only from the uploads it admits, so a rate that has
    /// risen until nothing fits can never come down. Stalls raise a rate
    /// with no cost behind them: 21 stalled one-rect uploads took the fixed
    /// term from 20 us past the whole 2 ms budget at 120 Hz, and no
    /// boundary was retained again in that process. With every rate at its
    /// ceiling (80 us, 40 us and 1.2 ns at [`Self::SEED`]) a population of
    /// one segment is estimated at 80 us and its bytes. A small one still
    /// fits any frame with that much of its budget left, so the gate
    /// cannot close on everything, and each rate comes down again with the
    /// uploads that sample it and still fit.
    ///
    /// What the ceiling does not do: a large upload can still be shut out
    /// while its rate is high (at the ceilings, one segment over 1.6 MB or
    /// a body of over 49 segments at 120 Hz), until smaller uploads that
    /// sample the same rate have brought it down. What it costs: where an
    /// upload truly costs more than four times the seed, about eight times
    /// what the PF-12 measurement found, the gate underestimates it and
    /// admits an overrun of the difference.
    const CEILING_OVER_SEED: f64 = 4.0;
    /// How many times a learned rate fits into its seed at the least
    /// (PF-19): a rate never falls below an eighth of its seed, about a
    /// quarter of what the PF-12 measurement found. Samples that measured
    /// nothing would otherwise take a rate towards zero, and an estimate of
    /// nothing fits every budget.
    const SEED_OVER_FLOOR: f64 = 8.0;

    /// A gate that estimates with `seed` until it has measured uploads,
    /// and never with rates far from it.
    pub(super) fn new(budget: Duration, seed: UploadCost) -> Self {
        Self {
            budget,
            seed,
            cost: seed,
            stage_started: None,
            frame_started: None,
            #[cfg(test)]
            stopped_clock: None,
        }
    }

    /// Take what the caller knows about the frame about to be rendered:
    /// `budget`, the render-stage budget r(T) of its refresh period, and
    /// `stage_started`, the instant its render stage began (PF-15).
    ///
    /// Budgets are fractions of the display's refresh period: 2 ms at
    /// 120 Hz. At 240 Hz `StageBudgets::for_period` gives 1.0 ms, and
    /// ADR-047 rule R1 will make that 0.73 ms.
    ///
    /// The stage start bounds the next frame only: [`Self::begin_frame`]
    /// takes it, and [`Self::end_frame`] drops one no frame took.
    pub(super) fn begin_stage(&mut self, budget: Duration, stage_started: Option<Instant>) {
        self.budget = budget;
        self.stage_started = stage_started;
    }

    /// Start a frame's budget clock: at the render stage start
    /// [`Self::begin_stage`] handed over, else at `own_start()`, the
    /// renderer's own frame start. The clock is read only in the second
    /// case.
    pub(super) fn begin_frame(&mut self, own_start: impl FnOnce() -> Instant) {
        self.frame_started = Some(self.stage_started.take().unwrap_or_else(own_start));
    }

    /// Use `budget` for the frames that follow. They are handed no render
    /// stage start, so each runs from its own.
    #[cfg(test)]
    pub(super) fn set_budget(&mut self, budget: Duration) {
        self.budget = budget;
    }

    /// The rates the gate estimates with now.
    #[cfg(test)]
    pub(super) fn cost(&self) -> UploadCost {
        self.cost
    }

    /// The clock the gate reads when a slice's upload is gated, and again
    /// when the upload is done: the wall clock.
    pub(super) fn now(&self) -> Instant {
        #[cfg(test)]
        if let Some(clock) = self.stopped_clock {
            return clock.now;
        }
        Instant::now()
    }

    /// Hold the gate's clock at `at` (PF-20): [`Self::now`] reads `at`
    /// until a slice has been tessellated, and each one moves it on by
    /// `tessellation` ([`Self::slice_tessellated`]). Nothing else moves it,
    /// so what a frame has spent when its slice is gated does not depend on
    /// how long the test's thread took to get there.
    #[cfg(test)]
    pub(super) fn stop_clock(&mut self, at: Instant, tessellation: Duration) {
        self.stopped_clock = Some(StoppedClock {
            now: at,
            tessellation,
        });
    }

    /// A slice has just been tessellated: a stopped clock moves on by what
    /// its test says that took. A clock read before this point has not seen
    /// the tessellation.
    #[cfg(test)]
    pub(super) fn slice_tessellated(&mut self) {
        if let Some(clock) = &mut self.stopped_clock {
            clock.now += clock.tessellation;
        }
    }

    /// Time spent in the current frame at `now`: zero outside a frame.
    pub(super) fn elapsed(&self, now: Instant) -> Duration {
        self.frame_started.map_or(Duration::ZERO, |started| {
            now.saturating_duration_since(started)
        })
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
        if elapsed.saturating_add(self.estimate(upload)) <= self.budget {
            Population::Now
        } else {
            Population::Defer
        }
    }

    /// Learn from an admitted `upload` that took `took`.
    ///
    /// The upload is a sample of one rate: the rate of the term that makes
    /// up at least [`Self::DOMINANT_SHARE`] of its estimate. What the other
    /// terms estimate is taken off `took`, and the rest is what that term
    /// cost. An upload no term dominates teaches nothing: it cannot tell
    /// which rate was wrong. So a body in one pipeline never moves the
    /// segment rate, and a one-rect population moves neither the segment
    /// rate nor the byte rate.
    ///
    /// One sample moves a rate a quarter of the way to what it measured,
    /// and counts for no more than twice the rate and no less than half of
    /// it: a rate rises by a quarter at most and falls by an eighth at
    /// most. An upload that ran while its thread was descheduled takes
    /// milliseconds; at face value it would put every later estimate over
    /// the budget, and a gate that admits nothing measures nothing. (One
    /// that had to grow a boundary buffer takes as long, and the renderer
    /// does not record it.) Underestimating is the costlier error, so a
    /// rate falls more slowly than it rises.
    ///
    /// A slow sample is not set aside, though: an upload that truly costs
    /// more than its estimate has to raise the rate, or the same overrun is
    /// admitted again. What a run of stalls can do is bounded instead. The
    /// rate stays between an eighth of its seed and four times it
    /// ([`Self::SEED_OVER_FLOOR`], [`Self::CEILING_OVER_SEED`]; PF-19).
    ///
    /// An upload of no segments is no sample (PF-26). A body that
    /// tessellated to nothing has its entry retained and nothing written,
    /// so what that took is not what a population of one segment costs.
    pub(super) fn record(&mut self, upload: Upload, took: Duration) {
        if upload.segments == 0 {
            return;
        }
        let [fixed, segments, bytes] = self.cost.terms(upload);
        let estimate = fixed + segments + bytes;
        let dominant = Self::DOMINANT_SHARE * estimate;
        let seed = self.seed;
        let cost = &mut self.cost;
        // The rate to learn, its seed, what its term estimated, and how
        // many of its unit the upload held.
        let (rate, seed, term, count) = if fixed >= dominant {
            (&mut cost.fixed_ns, seed.fixed_ns, fixed, 1.0)
        } else if segments >= dominant {
            let further = upload.segments.saturating_sub(1);
            (
                &mut cost.segment_ns,
                seed.segment_ns,
                segments,
                further as f64,
            )
        } else if bytes >= dominant {
            (&mut cost.byte_ns, seed.byte_ns, bytes, upload.bytes as f64)
        } else {
            return;
        };
        if term <= 0.0 {
            // A rate of zero has no term to dominate with, and stays zero.
            return;
        }
        let others = estimate - term;
        let measured = (took.as_nanos() as f64 - others) / count;
        let sample = measured.clamp(*rate / 2.0, *rate * 2.0);
        let learned = *rate + (sample - *rate) / 4.0;
        // `max` then `min`, not `clamp`, which panics when the floor is
        // above the ceiling (a negative seed).
        *rate = learned
            .max(seed / Self::SEED_OVER_FLOOR)
            .min(seed * Self::CEILING_OVER_SEED);
    }

    /// End the frame: its budget clock stops. A render stage start that no
    /// frame took goes too: the frame it was handed over for was skipped
    /// before it reached the renderer.
    pub(super) fn end_frame(&mut self) {
        self.frame_started = None;
        self.stage_started = None;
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

    const BUDGET: Duration = Duration::from_millis(2);
    /// Round rates: 10 us for a population of one segment, 1 us for each
    /// further segment, 1 ns for each byte.
    const COST: UploadCost = UploadCost {
        fixed_ns: 10_000.0,
        segment_ns: 1_000.0,
        byte_ns: 1.0,
    };

    fn gate() -> PopulationGate {
        PopulationGate::new(BUDGET, COST)
    }

    /// An upload of one segment that holds `bytes` bytes.
    fn one_segment(bytes: usize) -> Upload {
        Upload { segments: 1, bytes }
    }

    /// An upload [`COST`] estimates at 100 us: 10 us fixed, 90 us of bytes.
    fn a_100_us_upload() -> Upload {
        one_segment(90_000)
    }

    #[test]
    fn an_upload_is_estimated_from_its_segments_and_its_bytes() {
        let gate = gate();
        assert_eq!(gate.estimate(one_segment(0)), Duration::from_micros(10));
        // The fixed term covers the first segment.
        let five_segments = Upload {
            segments: 5,
            bytes: 0,
        };
        assert_eq!(gate.estimate(five_segments), Duration::from_micros(14));
        let with_bytes = Upload {
            segments: 5,
            bytes: 2_000,
        };
        assert_eq!(gate.estimate(with_bytes), Duration::from_micros(16));
        assert_eq!(gate.estimate(a_100_us_upload()), Duration::from_micros(100));
        // A body that tessellated to nothing still costs the population.
        let nothing = Upload {
            segments: 0,
            bytes: 0,
        };
        assert_eq!(gate.estimate(nothing), Duration::from_micros(10));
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
        // 10 MB at 1 ns a byte never fit a 2 ms budget. The slice renders
        // uncached on every frame; nothing forces the population
        // (ADR-046:368).
        for _ in 0..24 {
            assert_eq!(
                gate.admit(one_segment(10_000_000), Duration::ZERO),
                Population::Defer
            );
            gate.end_frame();
        }
    }

    /// What 4,000 sharp rects upload, as measured (PF-12): one segment of
    /// 16,000 unified vertices and 24,000 indices, 672 kB. Tessellating
    /// them took 0.13 ms of the frame.
    const FOUR_THOUSAND_RECTS: Upload = Upload {
        segments: 1,
        bytes: 672_000,
    };
    /// What the 3,840 primitives of the `animated_boundary_heavy` scene
    /// upload: 3,168 segments, because its lines, rects and paths alternate
    /// between three pipelines.
    const THE_HEAVY_CHART_SCENE: Upload = Upload {
        segments: 3_168,
        bytes: 3_643_392,
    };
    const BUDGET_AT_240_HZ: Duration = Duration::from_millis(1);

    /// PF-12: at the old seed (4,000 ns per primitive) nothing over 500
    /// primitives was ever populated at 120 Hz. One segment of rects
    /// uploads in about 0.1 ms.
    #[test]
    fn four_thousand_rects_fit_both_budgets_at_the_seed() {
        let mut gate = PopulationGate::default();
        let tessellated = Duration::from_micros(130);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Now
        );
        gate.begin_stage(BUDGET_AT_240_HZ, None);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Now
        );
    }

    /// PF-12: the scene's population measured 16.4 ms, and a model that
    /// costs it by its bytes or its primitive count admits that into a 2 ms
    /// budget. Its 3,168 segments rule it out at any refresh rate.
    #[test]
    fn the_heavy_chart_scene_fits_neither_budget_at_the_seed() {
        let mut gate = PopulationGate::default();
        assert_eq!(
            gate.admit(THE_HEAVY_CHART_SCENE, Duration::ZERO),
            Population::Defer
        );
        gate.begin_stage(BUDGET_AT_240_HZ, None);
        assert_eq!(
            gate.admit(THE_HEAVY_CHART_SCENE, Duration::ZERO),
            Population::Defer
        );
    }

    #[test]
    fn a_one_segment_population_teaches_the_fixed_term() {
        let mut gate = gate();
        // 10 us fixed and 0.1 us of bytes: the fixed term is the estimate.
        // It took 6 us, 5.9 us of it not the bytes.
        gate.record(one_segment(100), Duration::from_micros(6));
        assert_eq!(
            gate.cost(),
            UploadCost {
                // 10 000 + (5 900 - 10 000) / 4.
                fixed_ns: 8_975.0,
                ..COST
            }
        );
    }

    #[test]
    fn a_population_of_many_segments_teaches_the_segment_term() {
        let mut gate = gate();
        // 10 us fixed and 100 further segments at 1 us each. It took
        // 160 us: 1.5 us for each of the hundred.
        let upload = Upload {
            segments: 101,
            bytes: 0,
        };
        gate.record(upload, Duration::from_micros(160));
        assert_eq!(
            gate.cost(),
            UploadCost {
                // 1 000 + (1 500 - 1 000) / 4.
                segment_ns: 1_125.0,
                ..COST
            }
        );
    }

    #[test]
    fn a_large_upload_teaches_the_byte_term() {
        let mut gate = gate();
        // 10 us fixed and 1 ms of bytes. It took 0.76 ms: 0.75 ns a byte.
        gate.record(one_segment(1_000_000), Duration::from_micros(760));
        assert_eq!(
            gate.cost(),
            UploadCost {
                // 1 + (0.75 - 1) / 4.
                byte_ns: 0.9375,
                ..COST
            }
        );
    }

    /// A sample teaches the term that makes up three quarters of its
    /// estimate. Where no term does, the sample cannot tell which rate was
    /// wrong, and a guess would move one rate by another's error.
    #[test]
    fn a_population_no_term_dominates_teaches_nothing() {
        let mut gate = gate();
        // 10 us fixed, 10 us of segments, 10 us of bytes.
        let mixed = Upload {
            segments: 11,
            bytes: 10_000,
        };
        gate.record(mixed, Duration::from_micros(90));
        assert_eq!(gate.cost(), COST);
        // 10 us fixed, 29 us of bytes: just short of three quarters.
        gate.record(one_segment(29_000), Duration::from_micros(90));
        assert_eq!(gate.cost(), COST);
        // 10 us fixed, 30 us of bytes: three quarters.
        gate.record(one_segment(30_000), Duration::from_micros(90));
        assert_ne!(gate.cost().byte_ns, COST.byte_ns);
    }

    /// A population that ran while its thread was descheduled, or that had
    /// to grow a buffer, took milliseconds. Taken at face value it would
    /// put every later estimate over the budget, and a gate that admits
    /// nothing measures nothing: it would never learn better.
    #[test]
    fn one_slow_population_raises_a_rate_by_a_quarter_at_most() {
        let mut gate = gate();
        gate.record(one_segment(0), Duration::from_millis(10));
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 12_500.0,
                ..COST
            }
        );
    }

    /// Underestimating admits a population that overruns the budget, so a
    /// rate comes down more slowly than it goes up.
    #[test]
    fn one_fast_population_lowers_a_rate_by_an_eighth_at_most() {
        let mut gate = gate();
        gate.record(one_segment(0), Duration::ZERO);
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 8_750.0,
                ..COST
            }
        );
    }

    /// PF-12, sequence (a) of the review: under the per-primitive model ten
    /// one-rect populations taught the gate 12,400 ns per primitive, and a
    /// 256-rect table no longer fitted. Here they teach the fixed term
    /// only, however slow they were.
    #[test]
    fn small_populations_do_not_change_what_a_large_one_costs() {
        let mut gate = gate();
        // One rect: 4 vertices and 6 indices, 168 bytes.
        for _ in 0..10 {
            gate.record(one_segment(168), Duration::from_micros(71));
        }
        let learned = gate.cost();
        assert!(learned.fixed_ns > COST.fixed_ns);
        assert_eq!(
            (learned.segment_ns, learned.byte_ns),
            (COST.segment_ns, COST.byte_ns)
        );
    }

    /// PF-12, sequence (b): ten 256-rect populations taught the
    /// per-primitive model 361 ns per primitive, and it then admitted the
    /// heavy chart scene's 16 ms. A body in one pipeline, whatever its
    /// size, says nothing about what a segment costs.
    #[test]
    fn populations_in_one_pipeline_do_not_make_a_many_segment_one_fit() {
        let mut gate = PopulationGate::default();
        let seed = gate.cost();
        // 256 rects: 1,024 vertices and 1,536 indices.
        let table = one_segment(1_024 * 36 + 1_536 * 4);
        for _ in 0..10 {
            gate.record(table, Duration::from_micros(4));
            gate.record(FOUR_THOUSAND_RECTS, Duration::from_micros(40));
        }
        let learned = gate.cost();
        assert!(
            learned.byte_ns < seed.byte_ns,
            "the large uploads taught the byte rate"
        );
        assert_eq!(learned.segment_ns, seed.segment_ns);
        assert_eq!(
            gate.admit(THE_HEAVY_CHART_SCENE, Duration::ZERO),
            Population::Defer
        );
    }

    /// A rate of zero stays zero: a model with no cost (a test's, to rule
    /// the estimate out) learns none.
    #[test]
    fn a_free_cost_model_learns_nothing() {
        let free = UploadCost {
            fixed_ns: 0.0,
            segment_ns: 0.0,
            byte_ns: 0.0,
        };
        let mut gate = PopulationGate::new(BUDGET, free);
        gate.record(a_100_us_upload(), Duration::from_millis(1));
        assert_eq!(gate.cost(), free);
        assert_eq!(gate.estimate(a_100_us_upload()), Duration::ZERO);
    }

    // ---------- PF-19: a learned rate stays near its seed ----------

    /// One sharp rect: one segment of 4 vertices and 6 indices, 168 bytes.
    const ONE_RECT: Upload = Upload {
        segments: 1,
        bytes: 168,
    };
    /// 1,001 segments and no bytes: a sample of the segment rate at any
    /// rates between the floors and the ceilings.
    const MANY_SEGMENTS: Upload = Upload {
        segments: 1_001,
        bytes: 0,
    };
    /// One segment of 10 MB: a sample of the byte rate at any rates between
    /// the floors and the ceilings.
    const MANY_BYTES: Upload = Upload {
        segments: 1,
        bytes: 10_000_000,
    };
    /// What a one-rect upload takes when its thread is descheduled in the
    /// middle of it: the review's 10 ms.
    const STALLED: Duration = Duration::from_millis(10);
    /// A stall so long that every rate reads it as more than twice what it
    /// expected, also of 1,000 segments or of 10 MB.
    const LONG_STALL: Duration = Duration::from_secs(1);
    /// How far into its frame each population of the review's sequence
    /// reached the gate.
    const REACHED: Duration = Duration::from_micros(250);

    /// PF-19, the review's sequence: at the seed and the 120 Hz budget, 21
    /// one-rect populations, each admitted 250 us into its frame and each
    /// stalled. Every one raised the fixed term by a quarter: 20 us x
    /// 1.25^21 is 2.17 ms, more than the whole budget. From then on nothing
    /// was admitted, so nothing could teach the rate down, and no boundary
    /// was retained again in that process.
    #[test]
    fn stalled_populations_do_not_close_the_gate() {
        let mut gate = PopulationGate::default();
        for population in 1..=21 {
            assert_eq!(
                gate.admit(ONE_RECT, REACHED),
                Population::Now,
                "population {population} fitted its estimate"
            );
            gate.record(ONE_RECT, STALLED);
        }
        assert_eq!(
            gate.admit(ONE_RECT, Duration::ZERO),
            Population::Now,
            "after 21 stalls one rect is estimated at {:?}",
            gate.estimate(ONE_RECT)
        );
        assert_eq!(gate.admit(ONE_RECT, REACHED), Population::Now);
        // The fixed term stopped at four times its seed: 80 us, and 50 ns
        // for the rect's bytes.
        assert_eq!(gate.cost().fixed_ns, 80_000.0);
        assert_eq!(gate.estimate(ONE_RECT), Duration::from_nanos(80_050));

        // However long the stalls go on.
        for _ in 0..100 {
            gate.record(ONE_RECT, STALLED);
        }
        assert_eq!(gate.admit(ONE_RECT, REACHED), Population::Now);
        assert_eq!(gate.cost().fixed_ns, 80_000.0);
    }

    /// PF-19: a rate that stalls took to its ceiling comes back. Each good
    /// sample lowers it by an eighth until it is within twice the cost, and
    /// then moves it a quarter of the way there: 20 one-rect populations at
    /// the measured 8.5 us bring the estimate from 80 us to within a tenth
    /// of that. The gate admits every one of them, which is what lets it
    /// learn.
    #[test]
    fn good_populations_bring_a_rate_back_from_its_ceiling() {
        let mut gate = PopulationGate::default();
        for _ in 0..21 {
            gate.record(ONE_RECT, STALLED);
        }
        let good = Duration::from_nanos(8_500);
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
            gate.record(MANY_BYTES, LONG_STALL);
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 40_000.0,
                segment_ns: 4_000.0,
                byte_ns: 4.0,
            }
        );
    }

    /// PF-19: no rate falls below an eighth of its seed. A run of samples
    /// that measured nothing (a clock too coarse for them, or an upload
    /// that wrote less than its count says) used to take a rate towards
    /// zero, and an estimate of nothing fits every budget.
    #[test]
    fn no_rate_falls_below_an_eighth_of_its_seed() {
        let mut gate = gate();
        for _ in 0..20 {
            gate.record(one_segment(0), Duration::ZERO);
            gate.record(MANY_SEGMENTS, Duration::ZERO);
            gate.record(MANY_BYTES, Duration::ZERO);
        }
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: 1_250.0,
                segment_ns: 125.0,
                byte_ns: 0.125,
            }
        );
    }

    /// PF-19: the floors are no way round the budget. With every rate at
    /// its floor the heavy chart scene is estimated at 4.1 ms (2.5 us,
    /// 3,167 further segments at 1.25 us, 3.6 MB at 0.0375 ns): it measured
    /// 15.5 ms, and it is deferred at both budgets however often it is
    /// offered.
    #[test]
    fn free_samples_do_not_let_the_heavy_chart_scene_in() {
        let mut gate = PopulationGate::default();
        for _ in 0..40 {
            gate.record(ONE_RECT, Duration::ZERO);
            gate.record(MANY_SEGMENTS, Duration::ZERO);
            gate.record(MANY_BYTES, Duration::ZERO);
        }
        let seed = PopulationGate::SEED;
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: seed.fixed_ns / 8.0,
                segment_ns: seed.segment_ns / 8.0,
                byte_ns: seed.byte_ns / 8.0,
            }
        );
        assert_eq!(
            gate.estimate(THE_HEAVY_CHART_SCENE),
            Duration::from_nanos(4_097_877)
        );
        for _ in 0..24 {
            assert_eq!(
                gate.admit(THE_HEAVY_CHART_SCENE, Duration::ZERO),
                Population::Defer
            );
            gate.end_frame();
        }
        gate.begin_stage(BUDGET_AT_240_HZ, None);
        assert_eq!(
            gate.admit(THE_HEAVY_CHART_SCENE, Duration::ZERO),
            Population::Defer
        );
    }

    /// PF-19, what the ceilings leave open and what they cost. With every
    /// rate at its ceiling (80 us, 40 us, 1.2 ns) 4,000 rects are estimated
    /// at 0.89 ms where they measured 0.1 ms. That still fits the 120 Hz
    /// budget after their tessellation, so the gate cannot close on them
    /// there. It does not fit the 1 ms budget at 240 Hz: a body that large
    /// waits there until smaller uploads have taught the byte rate down.
    #[test]
    fn at_every_ceiling_four_thousand_rects_still_populate_at_120_hz() {
        let mut gate = PopulationGate::default();
        for _ in 0..10 {
            gate.record(ONE_RECT, LONG_STALL);
            gate.record(MANY_SEGMENTS, LONG_STALL);
            gate.record(MANY_BYTES, LONG_STALL);
        }
        let seed = PopulationGate::SEED;
        assert_eq!(
            gate.cost(),
            UploadCost {
                fixed_ns: seed.fixed_ns * 4.0,
                segment_ns: seed.segment_ns * 4.0,
                byte_ns: seed.byte_ns * 4.0,
            }
        );
        assert_eq!(
            gate.estimate(FOUR_THOUSAND_RECTS),
            Duration::from_nanos(886_400)
        );
        let tessellated = Duration::from_micros(130);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Now
        );
        gate.begin_stage(BUDGET_AT_240_HZ, None);
        assert_eq!(
            gate.admit(FOUR_THOUSAND_RECTS, tessellated),
            Population::Defer
        );
        // A smaller body still fits there. 250 kB in one segment is
        // estimated at 0.38 ms (it measured 56 us), and it is a sample of
        // the byte rate.
        let smaller = one_segment(250_000);
        assert_eq!(gate.admit(smaller, tessellated), Population::Now);
        let before = gate.cost().byte_ns;
        gate.record(smaller, Duration::from_micros(56));
        assert!(gate.cost().byte_ns < before);
    }

    // ---------- PF-26: an upload of nothing is not a sample ----------

    /// PF-26: a body that tessellated to nothing (an empty label) uploads
    /// no segment. The call that retains it writes nothing, so what it took
    /// says nothing about what a population of one segment costs: recorded,
    /// each such boundary lowered the fixed term by an eighth.
    #[test]
    fn an_upload_of_no_segments_teaches_nothing() {
        let mut gate = gate();
        let nothing = Upload {
            segments: 0,
            bytes: 0,
        };
        for took in [Duration::ZERO, Duration::from_nanos(300), LONG_STALL] {
            gate.record(nothing, took);
            assert_eq!(gate.cost(), COST, "it took {took:?}");
        }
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

    /// PF-15: the render stage begins when the render thread takes the
    /// frame, and r(T) runs from there. Damage diffing, the encoder and the
    /// retained frame's preparation come before the renderer's own frame
    /// start, so a clock started there forgives them.
    #[test]
    fn a_frame_whose_render_prefix_spent_the_budget_admits_nothing() {
        let mut gate = gate();
        let taken = Instant::now();
        // The frame spent its whole 2 ms before the renderer began.
        let encode_started = taken + BUDGET;
        gate.begin_stage(BUDGET, Some(taken));
        gate.begin_frame(|| encode_started);

        // A slice reached 10 us into the encode.
        let now = encode_started + Duration::from_micros(10);
        assert_eq!(gate.elapsed(now), BUDGET + Duration::from_micros(10));
        assert_eq!(
            gate.admit(one_segment(0), gate.elapsed(now)),
            Population::Defer
        );
    }

    #[test]
    fn a_frame_handed_a_stage_start_never_reads_its_own() {
        let mut gate = gate();
        gate.begin_stage(BUDGET, Some(Instant::now()));
        gate.begin_frame(|| unreachable!("the render stage start is the frame's clock"));
    }

    /// An offscreen renderer has no render thread and no take: its budget
    /// runs from its own frame start.
    #[test]
    fn a_frame_with_no_stage_start_runs_from_its_own_start() {
        let mut gate = gate();
        let own_start = Instant::now();
        gate.begin_stage(BUDGET, None);
        gate.begin_frame(|| own_start);
        assert_eq!(
            gate.elapsed(own_start + Duration::from_micros(300)),
            Duration::from_micros(300)
        );
    }

    #[test]
    fn a_stage_start_bounds_one_frame_only() {
        let mut gate = gate();
        let taken = Instant::now();
        gate.begin_stage(BUDGET, Some(taken));
        gate.begin_frame(|| unreachable!("the first frame has a stage start"));

        // The next frame was handed none, and nothing ended the first (an
        // offscreen caller need not finalize its frames): the old instant
        // must not bound it.
        let own_start = taken + Duration::from_secs(1);
        gate.begin_frame(|| own_start);
        assert_eq!(gate.elapsed(own_start), Duration::ZERO);
    }

    /// A frame whose acquire fails after the hand-over never reaches the
    /// renderer. Its stage start must not become the next frame's.
    #[test]
    fn end_frame_drops_a_stage_start_no_frame_used() {
        let mut gate = gate();
        let taken = Instant::now();
        gate.begin_stage(BUDGET, Some(taken));
        gate.end_frame();

        let own_start = taken + Duration::from_secs(1);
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
        // A 100 us upload, 0.95 ms into the frame: it fits the 2 ms render
        // budget at 120 Hz, but not r(T) at 240 Hz, which
        // `StageBudgets::for_period` scales to 1.0 ms (native-rate
        // amendment; ADR-047 rule R1 will make it 0.73 ms).
        let mut gate = gate();
        let elapsed = Duration::from_micros(950);
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Now);
        gate.set_budget(BUDGET_AT_240_HZ);
        assert_eq!(gate.admit(a_100_us_upload(), elapsed), Population::Defer);
    }
}
