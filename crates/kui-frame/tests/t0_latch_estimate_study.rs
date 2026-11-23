//! Test-host latch study; no production estimator or admission rule is changed.
//!
//! Run with `cargo test --offline --locked -p kui-frame --test
//! t0_latch_estimate_study -- --nocapture --test-threads=1`. The marked Markdown
//! output is the study artifact. This models opportunities, not hardware truth.

use std::collections::{BTreeMap, VecDeque};
use std::time::{Duration, Instant};

use kui_frame::{
    ControlFlow, Decision, FrameDemand, FrameKind, FrameScheduler, HANDOFF_AND_ACQUIRE,
    LATCH_RESERVE, Lane, LinkTick, MIN_STAGE_COST_SAMPLES, Presented, STAGE_COST_WINDOW,
    SchedulerConfig, SchedulerEvent, StageBudgets, StageCostEstimator, latch_reserve,
};

const PERIODS: [u64; 3] = [8_333_333, 4_166_666, 13_338_208];
const WARM_SLOTS: u32 = 128;
const MEASURE_SLOTS: u32 = 384;
const PHASES: u32 = 4;
const TIME_WINDOW: Duration = Duration::from_millis(500);
const ORDINARY: Duration = Duration::from_millis(1);
const SEED: u64 = 0x4c32_5f63_6f73_7473;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Estimate {
    P95,
    Rank63,
    Maximum,
    SpikeMargin,
    TimeP95,
    TimeMaximum,
}

impl Estimate {
    const ALL: [Self; 6] = [
        Self::P95,
        Self::Rank63,
        Self::Maximum,
        Self::SpikeMargin,
        Self::TimeP95,
        Self::TimeMaximum,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::P95 => "p95/64",
            Self::Rank63 => "rank63/64",
            Self::Maximum => "p99=max64",
            Self::SpikeMargin => "p95+spike64/32",
            Self::TimeP95 => "p95/500ms-steady",
            Self::TimeMaximum => "max/500ms-steady",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleKind {
    Steady,
    Initial,
    Resize,
    Transition,
}

/// Count windows reproduce the production nearest-rank convention. Time-window
/// candidates exclude Initial, Resize and host-tagged transition work. A fresh
/// time window with <8 samples returns the R1 seed; it never retains stale costs.
struct Estimates {
    samples: [Duration; STAGE_COST_WINDOW],
    len: usize,
    next: usize,
    timed: VecDeque<(Instant, Duration)>,
    seed: Duration,
}

impl Estimates {
    fn new(seed: Duration) -> Self {
        Self {
            samples: [Duration::ZERO; STAGE_COST_WINDOW],
            len: 0,
            next: 0,
            timed: VecDeque::new(),
            seed,
        }
    }

    fn record(&mut self, at: Instant, cost: Duration, kind: SampleKind) {
        self.samples[self.next] = cost;
        self.next = (self.next + 1) % STAGE_COST_WINDOW;
        self.len = (self.len + 1).min(STAGE_COST_WINDOW);
        if kind == SampleKind::Steady {
            self.timed.push_back((at, cost));
        }
        self.expire(at);
    }

    fn expire(&mut self, now: Instant) -> bool {
        let before = self.timed.len();
        while self
            .timed
            .front()
            .is_some_and(|(at, _)| now - *at > TIME_WINDOW)
        {
            self.timed.pop_front();
        }
        self.timed.len() != before
    }

    fn get(&self, estimate: Estimate) -> Duration {
        let timed = matches!(estimate, Estimate::TimeP95 | Estimate::TimeMaximum);
        let len = if timed { self.timed.len() } else { self.len };
        if len < MIN_STAGE_COST_SAMPLES {
            return self.seed;
        }
        // At most 121 frames fit in 500 ms at the studied rates. A stack buffer
        // keeps the expanded study fast; the assertion guards model changes.
        let mut sorted = [Duration::ZERO; 256];
        assert!(len <= sorted.len());
        if timed {
            for (out, (_, cost)) in sorted.iter_mut().zip(&self.timed) {
                *out = *cost;
            }
        } else {
            sorted[..len].copy_from_slice(&self.samples[..len]);
        }
        let sorted = &mut sorted[..len];
        sorted.sort_unstable();
        let p95 = sorted[(95 * len).div_ceil(100) - 1];
        match estimate {
            Estimate::P95 | Estimate::TimeP95 => p95,
            Estimate::Maximum | Estimate::TimeMaximum => sorted[len - 1],
            Estimate::Rank63 => sorted[len.saturating_sub(2)],
            Estimate::SpikeMargin => {
                let margin = (0..self.len)
                    .map(|age| {
                        let index = (self.next + STAGE_COST_WINDOW - 1 - age) % STAGE_COST_WINDOW;
                        self.samples[index].saturating_sub(p95) / (1 << (age / 32))
                    })
                    .max()
                    .unwrap_or_default();
                p95 + margin
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Model {
    Independent,
    Heavy,
    Clustered,
}

impl Model {
    const ALL: [Self; 3] = [Self::Independent, Self::Heavy, Self::Clustered];

    const fn name(self) -> &'static str {
        match self {
            Self::Independent => "iid-87/10/3",
            Self::Heavy => "iid-86/10/3/1",
            Self::Clustered => "bursts3-5/96slots",
        }
    }
}

fn draw(mut value: u64) -> u64 {
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// A common random cost field indexed by physical slot, so paired estimates see
/// the same burden at the same wall time. Independent samples are Bernoulli
/// draws, not fixed-proportion shuffled blocks. Cluster costs last 3..5 slots.
fn cost(model: Model, slot: u64, phase: u32, period: Duration) -> Duration {
    let micros = match model {
        Model::Independent | Model::Heavy => {
            match draw(SEED.wrapping_add(slot).wrapping_add(u64::from(phase) << 32)) % 10_000 {
                0..300 => 3_500,
                300..1_300 => 2_000,
                1_300..1_400 if matches!(model, Model::Heavy) => 5_000,
                _ => 1_000,
            }
        }
        Model::Clustered => {
            let position = slot % 96;
            let length = 3 + (slot / 96) % 3;
            if position == 0 {
                5_000
            } else if position < length {
                3_500
            } else {
                1_000
            }
        }
    };
    // Same fraction of R1 serial budget at every rate; 5 ms at 120 Hz is
    // 76.923% of S(T), so even the heavy sample is feasible at slot opening.
    StageBudgets::for_period(period, LATCH_RESERVE).serial() * micros / 6_500
}

#[derive(Clone, Copy, Debug)]
enum Reporting {
    Measured,
    HostBudget,
}

impl Reporting {
    const fn name(self) -> &'static str {
        match self {
            Self::Measured => "g-measured",
            Self::HostBudget => "g=R1-budget",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Workload {
    Feed(u32),
    AnimationPointer(u32),
    FeedPointer(u32),
    Pointer,
}

impl Workload {
    const ALL: [Self; 8] = [
        Self::Feed(30),
        Self::Feed(120),
        Self::AnimationPointer(40),
        Self::Pointer,
        Self::AnimationPointer(120),
        Self::AnimationPointer(125),
        Self::FeedPointer(120),
        Self::FeedPointer(125),
    ];

    fn name(self) -> String {
        match self {
            Self::Feed(hz) => format!("feed{hz}"),
            Self::AnimationPointer(hz) => format!("animation+pointer{hz}"),
            Self::FeedPointer(hz) => format!("feed120+pointer{hz}"),
            Self::Pointer => "pointer1000".into(),
        }
    }

    fn pointer_gap(self) -> Option<Duration> {
        match self {
            Self::Feed(_) => None,
            Self::AnimationPointer(hz) | Self::FeedPointer(hz) => {
                Some(Duration::from_nanos(1_000_000_000 / u64::from(hz)))
            }
            Self::Pointer => Some(Duration::from_millis(1)),
        }
    }

    fn feed_gap(self) -> Option<Duration> {
        match self {
            Self::Feed(hz) => Some(Duration::from_nanos(1_000_000_000 / u64::from(hz))),
            Self::FeedPointer(_) => Some(Duration::from_nanos(1_000_000_000 / 120)),
            _ => None,
        }
    }

    const fn animation(self) -> bool {
        matches!(self, Self::AnimationPointer(_))
    }
}

#[derive(Default, Debug)]
struct Measurements {
    deadline_slips: usize,
    too_late_arrivals: usize,
    content_after_latch: usize,
    frames: usize,
    input_produce: Vec<Duration>,
    input_present: Vec<Duration>,
    input_glass: Vec<Duration>,
    content_produce: Vec<Duration>,
    content_glass: Vec<Duration>,
    // (phase, source event index) -> (requested slot, actual modeled glass).
    input_slots: BTreeMap<(u32, u64), (u64, u64)>,
    content_slots: BTreeMap<(u32, u64), (u64, u64)>,
    latch_sum_ns: u128,
}

impl Measurements {
    fn append(&mut self, mut other: Self) {
        self.deadline_slips += other.deadline_slips;
        self.too_late_arrivals += other.too_late_arrivals;
        self.content_after_latch += other.content_after_latch;
        self.frames += other.frames;
        self.input_produce.append(&mut other.input_produce);
        self.input_present.append(&mut other.input_present);
        self.input_glass.append(&mut other.input_glass);
        self.content_produce.append(&mut other.content_produce);
        self.content_glass.append(&mut other.content_glass);
        self.input_slots.append(&mut other.input_slots);
        self.content_slots.append(&mut other.content_slots);
        self.latch_sum_ns += other.latch_sum_ns;
    }

    fn sort(&mut self) {
        for samples in [
            &mut self.input_produce,
            &mut self.input_present,
            &mut self.input_glass,
            &mut self.content_produce,
            &mut self.content_glass,
        ] {
            samples.sort_unstable();
        }
    }
}

struct Report {
    at: Instant,
    reported: Duration,
    kind: SampleKind,
}

struct Host {
    sched: FrameScheduler,
    begin: Instant,
    now: Instant,
    period: Duration,
    next_tick: Instant,
    next_pointer: Option<Instant>,
    next_feed: Option<Instant>,
    pointer_id: u64,
    feed_id: u64,
    pending_pointer: Vec<(u64, Instant)>,
    pending_feed: Vec<(u64, Instant)>,
    workload: Workload,
    estimate: Estimate,
    reporting: Reporting,
    estimates: Estimates,
    reports: VecDeque<Report>,
    presents: VecDeque<(Instant, u64)>,
    render_available: Instant,
    gpu_available: Instant,
    model: Model,
    phase: u32,
    frame_id: u64,
    last_slot: Option<u64>,
    measured: Measurements,
}

impl Host {
    fn new(
        period: Duration,
        model: Model,
        workload: Workload,
        estimate: Estimate,
        reporting: Reporting,
        phase: u32,
    ) -> Self {
        let begin = Instant::now() + Duration::from_secs(1);
        let sched = FrameScheduler::new(SchedulerConfig::for_period(period));
        let seed = sched.budgets().serial();
        let first = begin + period * 4 + period * phase / PHASES;
        Self {
            sched,
            begin,
            now: begin,
            period,
            next_tick: begin,
            next_pointer: workload.pointer_gap().map(|_| first),
            next_feed: workload.feed_gap().map(|_| first + period / 7),
            pointer_id: 0,
            feed_id: 0,
            pending_pointer: Vec::new(),
            pending_feed: Vec::new(),
            workload,
            estimate,
            reporting,
            estimates: Estimates::new(seed),
            reports: VecDeque::new(),
            presents: VecDeque::new(),
            render_available: begin,
            gpu_available: begin,
            model,
            phase,
            frame_id: 0,
            last_slot: None,
            measured: Measurements::default(),
        }
    }

    fn slot(&self, at: Instant) -> u64 {
        u64::try_from((at - self.begin).as_nanos() / self.period.as_nanos()).unwrap()
    }

    fn at_slot(&self, slot: u64) -> Instant {
        self.begin + self.period * u32::try_from(slot).unwrap()
    }

    fn measured_event(&self, at: Instant) -> bool {
        at >= self.at_slot(u64::from(WARM_SLOTS))
            && at < self.at_slot(u64::from(WARM_SLOTS + MEASURE_SLOTS - 3))
    }

    fn update_estimate(&mut self, changed: bool) {
        let expired = self.estimates.expire(self.now);
        if !changed && !expired {
            return;
        }
        let expected = self.estimates.get(self.estimate);
        if self.estimate != Estimate::P95 && self.sched.serial_estimate() != expected {
            // Public-event-only test-host injection; no cfg or production knob.
            for _ in 0..STAGE_COST_WINDOW {
                self.sched.observe(SchedulerEvent::StageCosts {
                    u: expected,
                    r: Duration::ZERO,
                    g: Duration::ZERO,
                });
            }
        }
        assert_eq!(self.sched.serial_estimate(), expected);
    }

    fn feed(&mut self) {
        while self.next_tick <= self.now {
            if self.sched.wants_link() {
                self.sched.observe(SchedulerEvent::Link(LinkTick {
                    timestamp: self.next_tick,
                    target: self.next_tick + self.period,
                    period: self.period,
                    native_period: self.period,
                }));
            }
            self.next_tick += self.period;
        }
        let changed = self.reports.front().is_some_and(|r| r.at <= self.now);
        while self.reports.front().is_some_and(|r| r.at <= self.now) {
            let report = self.reports.pop_front().unwrap();
            self.estimates
                .record(report.at, report.reported, report.kind);
            if self.estimate == Estimate::P95 {
                self.sched.observe(SchedulerEvent::StageCosts {
                    u: report.reported,
                    r: Duration::ZERO,
                    g: Duration::ZERO,
                });
            }
        }
        while self.presents.front().is_some_and(|(at, _)| *at <= self.now) {
            let (at, frame_id) = self.presents.pop_front().unwrap();
            self.sched.observe(SchedulerEvent::Presented(Presented {
                frame_id,
                at,
                exact: false,
                render_cost: None,
            }));
        }
        self.update_estimate(changed);
        while let Some(at) = self.next_pointer.filter(|at| *at <= self.now) {
            self.pending_pointer.push((self.pointer_id, at));
            self.pointer_id += 1;
            self.sched.observe(SchedulerEvent::Input {
                at,
                received: at,
                pointer: true,
            });
            self.next_pointer = Some(at + self.workload.pointer_gap().unwrap());
        }
        while let Some(at) = self.next_feed.filter(|at| *at <= self.now) {
            self.pending_feed.push((self.feed_id, at));
            self.feed_id += 1;
            self.sched
                .observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
            self.next_feed = Some(at + self.workload.feed_gap().unwrap());
        }
    }

    fn frame(&mut self, produce: kui_frame::Produce) {
        let now = self.now;
        let slot = self.slot(now);
        assert!(
            self.last_slot.is_none_or(|old| old < slot),
            "one frame per physical slot"
        );
        self.last_slot = Some(slot);
        let actual = cost(self.model, slot, self.phase, self.period);
        let u = actual * 4 / 13;
        let r = actual * 4 / 13;
        let g = actual - u - r;
        // UI pickup is blocked only by u. Render/GPU are separate serial
        // resources; h+a is charged once, before render. No drawable queue here.
        let render_end = (now + u + HANDOFF_AND_ACQUIRE).max(self.render_available) + r;
        self.render_available = render_end;
        let gpu_end = render_end.max(self.gpu_available) + g;
        self.gpu_available = gpu_end;
        let glass_slot = u64::try_from(
            (gpu_end + LATCH_RESERVE - self.begin)
                .as_nanos()
                .div_ceil(self.period.as_nanos()),
        )
        .unwrap();
        let glass = self.at_slot(glass_slot);
        let target_slot = self.slot(produce.info.target);
        let estimate = self.sched.serial_estimate();
        let latch = produce
            .info
            .target
            .checked_sub(estimate + latch_reserve(LATCH_RESERVE))
            .unwrap()
            .max(produce.info.begin);
        if slot >= u64::from(WARM_SLOTS) {
            self.measured.frames += 1;
            let slipped = glass > produce.info.target;
            self.measured.deadline_slips += usize::from(slipped);
            let newest = self
                .pending_feed
                .last()
                .map(|(_, at)| *at)
                .into_iter()
                .chain(self.pending_pointer.last().map(|(_, at)| *at))
                .max();
            // This request's newest state could not have reached the labeled
            // refresh even if work had begun at receipt with no service delay.
            self.measured.too_late_arrivals += usize::from(
                slipped
                    && newest.is_some_and(|at| {
                        at + actual + latch_reserve(LATCH_RESERVE) > produce.info.target
                    }),
            );
            self.measured.content_after_latch +=
                usize::from(self.pending_feed.last().is_some_and(|(_, at)| *at > latch));
            self.measured.latch_sum_ns += (latch - produce.info.begin).as_nanos();
            for &(id, at) in &self.pending_pointer {
                if self.measured_event(at) {
                    self.measured.input_produce.push(now - at);
                    self.measured.input_present.push(render_end - at);
                    self.measured.input_glass.push(glass - at);
                    self.measured
                        .input_slots
                        .insert((self.phase, id), (target_slot, glass_slot));
                }
            }
            if let Some(&(_, at)) = self
                .pending_feed
                .last()
                .filter(|(_, at)| self.measured_event(*at))
            {
                self.measured.content_produce.push(now - at);
            }
            for &(id, at) in &self.pending_feed {
                if self.measured_event(at) {
                    self.measured.content_glass.push(glass - at);
                    self.measured
                        .content_slots
                        .insert((self.phase, id), (target_slot, glass_slot));
                }
            }
        }
        self.pending_pointer.clear();
        self.pending_feed.clear();
        self.frame_id += 1;
        self.reports.push_back(Report {
            at: gpu_end,
            reported: match self.reporting {
                Reporting::Measured => actual,
                Reporting::HostBudget => u + r + self.sched.budgets().gpu,
            },
            kind: match produce.info.kind {
                FrameKind::Initial => SampleKind::Initial,
                FrameKind::Resize => SampleKind::Resize,
                _ => SampleKind::Steady,
            },
        });
        self.presents.push_back((glass, self.frame_id));
        self.now += u;
        self.sched.observe(SchedulerEvent::Completed {
            published: Some(self.frame_id),
        });
        self.sched.observe(SchedulerEvent::Registrations(
            if self.workload.animation() {
                ControlFlow::Continue
            } else {
                ControlFlow::Break
            },
        ));
    }

    fn run(mut self) -> Measurements {
        let end = self.at_slot(u64::from(WARM_SLOTS + MEASURE_SLOTS));
        while self.now < end {
            self.feed();
            let deadline = match self.sched.step(self.now) {
                Decision::Produce(produce) => {
                    self.frame(produce);
                    continue;
                }
                Decision::WaitUntil(at) => {
                    assert!(at > self.now, "no spin");
                    Some(at)
                }
                Decision::Idle => {
                    assert!(!self.sched.has_pending(), "no demand park");
                    None
                }
                Decision::Ingest => unreachable!("the study never covers its window"),
            };
            self.now = [
                deadline,
                self.sched.wants_link().then_some(self.next_tick),
                self.next_pointer,
                self.next_feed,
                self.reports.front().map(|r| r.at),
                self.presents.front().map(|(at, _)| *at),
                Some(end),
            ]
            .into_iter()
            .flatten()
            .filter(|at| *at > self.now)
            .min()
            .unwrap();
        }
        self.measured
    }
}

fn run_cell(
    period: Duration,
    model: Model,
    workload: Workload,
    estimate: Estimate,
    reporting: Reporting,
) -> Measurements {
    let mut result = Measurements::default();
    for phase in 0..PHASES {
        result.append(Host::new(period, model, workload, estimate, reporting, phase).run());
    }
    result.sort();
    assert!(result.frames > 0);
    assert!(result.too_late_arrivals <= result.deadline_slips);
    result
}

fn quantiles(samples: &[Duration]) -> String {
    if samples.is_empty() {
        return "—".into();
    }
    format!(
        "{:.3}/{:.3}",
        ms(samples[(50 * samples.len()).div_ceil(100) - 1]),
        ms(samples[(99 * samples.len()).div_ceil(100) - 1])
    )
}

fn ms(value: Duration) -> f64 {
    value.as_secs_f64() * 1_000.0
}

fn shifted(
    base: &BTreeMap<(u32, u64), (u64, u64)>,
    candidate: &BTreeMap<(u32, u64), (u64, u64)>,
) -> String {
    let mut paired = 0;
    let mut target_later = 0;
    let mut glass_later = 0;
    for (id, &(target, glass)) in candidate {
        if let Some(&(base_target, base_glass)) = base.get(id) {
            paired += 1;
            target_later += usize::from(target > base_target);
            glass_later += usize::from(glass > base_glass);
        }
    }
    if paired == 0 {
        return "—".into();
    }
    format!(
        "{:.2}/{:.2}%",
        100.0 * target_later as f64 / paired as f64,
        100.0 * glass_later as f64 / paired as f64
    )
}

#[test]
fn model_integrity_scaling_ranks_time_expiry_and_frame_kind_filter() {
    for nanos in PERIODS {
        let period = Duration::from_nanos(nanos);
        for model in Model::ALL {
            for slot in 0..2_000 {
                let actual = cost(model, slot, 0, period);
                assert_eq!(actual, cost(model, slot, 0, period));
                assert!(actual + latch_reserve(LATCH_RESERVE) <= period);
            }
        }
    }
    let now = Instant::now();
    let seed = Duration::from_millis(6);
    let mut study = Estimates::new(seed);
    let mut production = StageCostEstimator::new(seed);
    for micros in 1..=200 {
        let sample = Duration::from_micros(micros);
        study.record(
            now + Duration::from_millis(micros),
            sample,
            SampleKind::Steady,
        );
        production.record(sample);
        assert_eq!(study.get(Estimate::P95), production.p95());
    }
    assert_eq!(study.get(Estimate::P95), Duration::from_micros(197));
    assert_eq!(study.get(Estimate::Rank63), Duration::from_micros(199));
    assert_eq!(study.get(Estimate::Maximum), Duration::from_micros(200));
    assert_eq!(
        (99_usize * 64).div_ceil(100),
        64,
        "p99 is the maximum, not rank63"
    );
    study.expire(now + Duration::from_secs(2));
    assert_eq!(study.get(Estimate::TimeMaximum), seed);
    assert_eq!(study.get(Estimate::Maximum), Duration::from_micros(200));
    let mut study = Estimates::new(seed);
    for _ in 0..64 {
        study.record(now, ORDINARY, SampleKind::Steady);
    }
    for kind in [
        SampleKind::Initial,
        SampleKind::Resize,
        SampleKind::Transition,
    ] {
        study.record(now, Duration::from_millis(5), kind);
        assert_eq!(study.get(Estimate::TimeMaximum), ORDINARY);
        assert_eq!(study.get(Estimate::Maximum), Duration::from_millis(5));
    }
    // The last exceptional sample has age zero; the spike margin halves at 32.
    for age in 0..=64 {
        let expected = match age {
            0..=31 => 5_000,
            32..=63 => 3_000,
            _ => 1_000,
        };
        assert_eq!(
            study.get(Estimate::SpikeMargin),
            Duration::from_micros(expected)
        );
        study.record(now, ORDINARY, SampleKind::Steady);
    }
}

#[test]
fn compare_latch_estimates_and_glass_on_the_restored_scheduler() {
    println!("K3F1 STUDY TABLE BEGIN");
    println!("# Latch estimates: deterministic model, no production change\n");
    println!(
        "Each cell covers four phases, 128 warm slots and 384 measured slots per phase. Counts are normalized per 10,000 produced frames; the N column gives the actual denominator. Rates: 120 Hz (8,333,333 ns), 240 Hz (4,166,666 ns), owner's external 74.972590 Hz (13,338,208 ns). All rows use HEAD's restored registration pacing and LateLatch input rule.\n"
    );
    println!(
        "Costs are 1/2/3.5 ms at 120 Hz with iid probabilities 87/10/3%; heavy adds a disjoint 1% at 5 ms. Every cost scales by S(T)/6.5 ms, then splits u:r:g = 4:4:5. Clustered burden is a 3–5-slot burst every 96 slots: first 5 ms, rest 3.5 ms, ordinary 1 ms otherwise. It is a time-clustered workload, not an equal-tail-probability iid comparison. A common deterministic slot-indexed cost field pairs the policies. Only u blocks input pickup; render and GPU have separate serial timelines. Report samples arrive at GPU completion; host-like reporting substitutes R1's g budget for actual g without changing actual work. This compares report values only: all variants release the sample at modeled GPU completion, whereas production combines current u, available r and budget g at UI completion; feedback age is a hardware follow-up.\n"
    );
    println!(
        "Glass is the first modeled grid vsync at/after GPU completion+m; this primary table has no drawable/backpressure model (the explicit presentation shim below adds one). `slips` means failure to reach the frame's labeled target, not a measured refresh drop. `late` counts slips whose newest request could not fit even with immediate service at receipt and its actual cost; `sensitive = slips − late`. `post-L content` is the independent admission latency class, whether it slips or not. Input columns include every delivered event; content produce age uses the newest feed tick, while content glass includes every coalesced tick. All times are p50/p99 ms. `later I/C` gives paired target-later/glass-later event percentages vs p95 for input/content: the first number isolates assignment to a later refresh from completion overruns, but includes sampling and service consequences of the earlier latch. It is not a hardware causal estimate.\n"
    );
    println!(
        "Count windows include all completed frame kinds. The 500 ms candidates admit only steady Input/Content/Animation, excluding Initial, Resize and host-tagged transitions; after expiry they use the R1 seed until eight eligible samples. No such production transition tag is added here. Nearest-rank p99 over 64 equals max64; rank63 is listed separately. Margin is p95 plus the greatest current-p95 overshoot retained for 64 frames, halved at age 32.\n"
    );
    println!(
        "| model | period ns | report | workload | estimate | N | slips/late/sensitive per10k | post-L content per10k | input→produce | input→present-call | input→glass | newest content→produce | content→glass | mean L−V ms | later I target/glass | later C target/glass |"
    );
    println!("|---|---:|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
    for model in Model::ALL {
        for nanos in PERIODS {
            let period = Duration::from_nanos(nanos);
            for reporting in [Reporting::Measured, Reporting::HostBudget] {
                for workload in Workload::ALL {
                    let baseline = run_cell(period, model, workload, Estimate::P95, reporting);
                    for estimate in Estimate::ALL {
                        let alternate;
                        let result = if estimate == Estimate::P95 {
                            &baseline
                        } else {
                            alternate = run_cell(period, model, workload, estimate, reporting);
                            &alternate
                        };
                        let normalized = |count| 10_000.0 * count as f64 / result.frames as f64;
                        println!(
                            "| {} | {nanos} | {} | {} | {} | {} | {:.2}/{:.2}/{:.2} | {:.2} | {} | {} | {} | {} | {} | {:.3} | {} | {} |",
                            model.name(),
                            reporting.name(),
                            workload.name(),
                            estimate.name(),
                            result.frames,
                            normalized(result.deadline_slips),
                            normalized(result.too_late_arrivals),
                            normalized(result.deadline_slips - result.too_late_arrivals),
                            normalized(result.content_after_latch),
                            quantiles(&result.input_produce),
                            quantiles(&result.input_present),
                            quantiles(&result.input_glass),
                            quantiles(&result.content_produce),
                            quantiles(&result.content_glass),
                            result.latch_sum_ns as f64 / result.frames as f64 / 1_000_000.0,
                            shifted(&baseline.input_slots, &result.input_slots),
                            shifted(&baseline.content_slots, &result.content_slots)
                        );
                    }
                }
            }
        }
    }
    analytic_and_cluster_report();
    late_admission_report();
    println!("\n## What the model cannot decide; hardware measurements\n");
    println!(
        "No ADR or estimator recommendation follows from this model alone. Four phase samples and a short deterministic trace are sensitivity evidence, not tail-rate certification. It cannot infer compositor cutoff, variable-refresh scanout, actual drawable-acquire backpressure, GPU overlap, mailbox loss, display-link jitter, scheduler load, or whether transition costs resemble steady spikes. The glass grid is an assumption, especially for Immediate on VRR. The 120/125 Hz animation/feed rows expose the K-latency gate: read input→present-call against absolute p50≤2 ms/p99≤4 ms, not just produce latency or miss counts. Time-window startup deliberately trades freshness for a conservative seed after idle.\n"
    );
    println!(
        "On the 120 Hz built-in panel and 13,338,208 ns (74.972590 Hz) external, capture per-frame u, r and measured g, frame kind/transition tag, input and content receipt, produce/publish/take/acquire/present-call times, target and exact presentedTime, and Fifo/Immediate mode plus frame latency. Measure spike autocorrelation and cluster length, within-cluster misses and recovery after idle/resize, true compositor misses per 10 s under p95 pacing, input/content-to-presentedTime distributions, reports arriving after L(k), their fraction still reaching V(k+1), pointer events later in the same slot, drawable queue depth/backpressure and mailbox supersession. Repeat steady and 120/125 Hz pointer+animation/feed cases and cold-cache/transition bursts; compare g-budget against measured-g estimates offline before selecting a policy.\n"
    );
    println!(
        "Regenerate: `cargo test --offline --locked -p kui-frame --test t0_latch_estimate_study -- --nocapture --test-threads=1`; save the text between K3F1 STUDY TABLE BEGIN/END. Exact assertions guard arithmetic, sample ranks, time expiry, frame-kind filtering, deterministic draws, one frame per physical slot, no spin/park with demand, and the admission/queue shim; table outcomes intentionally are not pinned.\n"
    );
    println!("K3F1 STUDY TABLE END");
}

fn analytic_and_cluster_report() {
    println!("\n## Independent-spike limit and cluster recovery\n");
    println!(
        "For an isolated high cost with independent probability q and a lower ordinary cost, max64 misses on the first spike following 64 nonspikes: q(1−q)^64. This is an analytic Bernoulli model, not a claim about the mixed-cost or clustered rows. At full-rate production, O2's ≤1 missed refresh/10 s allows 10,000/(10F) misses per10k; at a 30 Hz feed use F=30 produced frames/s, not the display Hz.\n"
    );
    println!(
        "| q | analytic misses/10k | 120 Hz misses/10s | 240 Hz misses/10s | external misses/10s |"
    );
    println!("|---:|---:|---:|---:|---:|");
    for q in [0.01_f64, 0.015, 0.03] {
        let rate = q * (1.0 - q).powi(64);
        println!(
            "| {:.1}% | {:.3} | {:.3} | {:.3} | {:.3} |",
            100.0 * q,
            10_000.0 * rate,
            1_200.0 * rate,
            2_400.0 * rate,
            10.0e9 / 13_338_208.0 * rate
        );
    }
    println!(
        "\nNone of these independent-spike maximum cases meets the 1/10 s contract at full rate. A maximum is not a zero-miss predictor. In a cluster, p95 needs four high samples in its 64-frame window, rank63 needs two, and max/margin react after the first completed high sample. p95/max/rank63 retain the cluster until its high samples leave by count; max has a cliff at 64, margin halves residual overshoot at 32. Time windows expire by wall time, avoiding indefinite retention across idle; a 500 ms p95 sees more samples at high rates and can therefore miss a short cluster entirely.\n"
    );
    println!(
        "The trace below has 64 ordinary samples at 120 Hz, 2 s idle, then a four-frame 5 ms burst, followed by ordinary work. Estimates are shown after the indicated sample; estimates during that frame could only use earlier samples. Time candidates exclude exceptional frame kinds; a separate integrity fence injects Initial/Resize/Transition and proves they cannot pin their steady window.\n"
    );
    println!("| point | p95/64 | rank63 | max64 | margin | time-p95 | time-max | (ms)");
    println!("|---|---:|---:|---:|---:|---:|---:|---|");
    let start = Instant::now();
    let t = Duration::from_nanos(PERIODS[0]);
    let mut estimates = Estimates::new(StageBudgets::for_period(t, LATCH_RESERVE).serial());
    for i in 0..64 {
        estimates.record(start + t * i, ORDINARY, SampleKind::Steady);
    }
    let resume = start + t * 64 + Duration::from_secs(2);
    estimates.expire(resume);
    let print = |label: &str, e: &Estimates| {
        println!(
            "| {label} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | |",
            ms(e.get(Estimate::P95)),
            ms(e.get(Estimate::Rank63)),
            ms(e.get(Estimate::Maximum)),
            ms(e.get(Estimate::SpikeMargin)),
            ms(e.get(Estimate::TimeP95)),
            ms(e.get(Estimate::TimeMaximum))
        );
    };
    print("after idle, before burst", &estimates);
    for i in 0..4 {
        estimates.record(resume + t * i, Duration::from_millis(5), SampleKind::Steady);
        print(&format!("burst {} completed", i + 1), &estimates);
    }
    for age in 1..=65 {
        estimates.record(resume + t * (3 + age), ORDINARY, SampleKind::Steady);
        if [4, 8, 31, 32, 60, 64, 65].contains(&age) {
            print(&format!("ordinary +{age}"), &estimates);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Admission {
    Now,
    NextLatch,
    Feasible,
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Content,
    WaitUntil,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentMode {
    Fifo1,
    Immediate,
}

fn admit_at(
    policy: Admission,
    arrival: Instant,
    target: Instant,
    estimate: Duration,
    central: Duration,
) -> Instant {
    let latch = target - estimate - latch_reserve(LATCH_RESERVE);
    if arrival <= latch
        || policy == Admission::Now
        || (policy == Admission::Feasible
            && arrival + central + latch_reserve(LATCH_RESERVE) <= target)
    {
        arrival
    } else {
        // The shim's fixed period and estimate put L(k+1) one T after L(k).
        target + Duration::from_nanos(PERIODS[0]) - estimate - latch_reserve(LATCH_RESERVE)
    }
}

#[derive(Clone, Debug)]
struct ShimFrame {
    produce: Instant,
    ready: Instant,
    target: Instant,
    content_count: usize,
    pointer: bool,
}

struct ShimTrace {
    begin: Instant,
    frames: Vec<ShimFrame>,
    content: Vec<Instant>,
    pointer: Option<Instant>,
}

fn trained_scheduler(begin: Instant, t: Duration, estimate: Duration) -> FrameScheduler {
    let mut sched = FrameScheduler::new(SchedulerConfig::for_period(t));
    assert!(matches!(sched.step(begin), Decision::Produce(_)));
    sched.observe(SchedulerEvent::Completed { published: Some(0) });
    for _ in 0..STAGE_COST_WINDOW {
        sched.observe(SchedulerEvent::StageCosts {
            u: estimate,
            r: Duration::ZERO,
            g: Duration::ZERO,
        });
    }
    sched
}

fn observe_late_work(sched: &mut FrameScheduler, source: Source, arrival: Instant) {
    match source {
        Source::Content => sched.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint))),
        Source::WaitUntil => sched.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(
            arrival,
        ))),
    }
}

/// Intercepts only late non-input demand in the host. A pointer can trigger a
/// frame with deferred content already present; neither input nor production
/// scheduler code is modified. WaitUntil uses its original due time when riding
/// input, because the user callback has already become due.
fn admission_trace(
    source: Source,
    policy: Admission,
    after_latch: Duration,
    with_pointer: bool,
) -> ShimTrace {
    let t = Duration::from_nanos(PERIODS[0]);
    let begin = Instant::now() + Duration::from_secs(1);
    let estimate = Duration::from_millis(2);
    let central = ORDINARY;
    let mut sched = trained_scheduler(begin, t, estimate);
    let base = begin + t * 10;
    let target = base + t;
    let arrival = target - estimate - latch_reserve(LATCH_RESERVE) + after_latch;
    let pointer = arrival + Duration::from_micros(350);
    let successor = target + Duration::from_micros(500);
    let release = admit_at(policy, arrival, target, estimate, central);
    let mut deferred = Some(release);
    let mut now = base;
    let mut next_tick = base;
    let mut arrived = false;
    let mut pointer_delivered = !with_pointer;
    let mut successor_delivered = false;
    let mut content_count = 0;
    let mut frames = Vec::new();
    let mut last_slot = None;
    let mut render_available = begin;
    let mut gpu_available = begin;
    if matches!(source, Source::WaitUntil) {
        sched.observe(SchedulerEvent::Registrations(ControlFlow::WaitUntil(
            release,
        )));
    }
    let end = base + t * 4;
    while now < end {
        while next_tick <= now {
            sched.observe(SchedulerEvent::Link(LinkTick {
                timestamp: next_tick,
                target: next_tick + t,
                period: t,
                native_period: t,
            }));
            next_tick += t;
        }
        if !arrived && arrival <= now {
            arrived = true;
            content_count += 1;
        }
        if deferred.is_some_and(|at| at <= now) {
            deferred = None;
            observe_late_work(&mut sched, source, arrival);
        }
        if !pointer_delivered && pointer <= now {
            pointer_delivered = true;
            sched.observe(SchedulerEvent::Input {
                at: pointer,
                received: pointer,
                pointer: true,
            });
            if arrived && deferred.take().is_some() {
                observe_late_work(&mut sched, source, arrival);
            }
        }
        if !successor_delivered && successor <= now {
            successor_delivered = true;
            content_count += 1;
            sched.observe(SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
        }
        let deadline = match sched.step(now) {
            Decision::Produce(produce) => {
                let physical_slot = (now - begin).as_nanos() / t.as_nanos();
                assert!(last_slot.is_none_or(|old| physical_slot > old));
                last_slot = Some(physical_slot);
                let u = ORDINARY * 4 / 13;
                let r = ORDINARY * 4 / 13;
                let g = ORDINARY - u - r;
                let render_end = (now + u + HANDOFF_AND_ACQUIRE).max(render_available) + r;
                render_available = render_end;
                let ready = render_end.max(gpu_available) + g;
                gpu_available = ready;
                frames.push(ShimFrame {
                    produce: now,
                    ready,
                    target: produce.info.target,
                    content_count,
                    pointer: with_pointer && pointer_delivered,
                });
                sched.observe(SchedulerEvent::Completed {
                    published: Some(frames.len() as u64),
                });
                sched.observe(SchedulerEvent::Registrations(ControlFlow::Break));
                now += u;
                continue;
            }
            Decision::WaitUntil(at) => {
                assert!(at > now);
                Some(at)
            }
            Decision::Idle => None,
            Decision::Ingest => unreachable!("the study never covers its window"),
        };
        now = [
            Some(next_tick),
            deadline,
            deferred,
            (!arrived).then_some(arrival),
            (!pointer_delivered).then_some(pointer),
            (!successor_delivered).then_some(successor),
            Some(end),
        ]
        .into_iter()
        .flatten()
        .filter(|at| *at > now)
        .min()
        .unwrap();
    }
    ShimTrace {
        begin,
        frames,
        content: vec![arrival, successor],
        pointer: with_pointer.then_some(pointer),
    }
}

/// Fifo1: ordered display, at most one new frame per refresh; an occupied sole
/// presentation slot delays its successor to at least the following refresh.
/// Immediate: no ordered queue, newest ready frame wins each modeled cutoff.
/// This is an explicit presentation shim, not an implementation of wgpu/Metal.
fn displayed_slots(ready_slots: &[u64], mode: PresentMode) -> Vec<Option<u64>> {
    let mut result = vec![None; ready_slots.len()];
    let mut previous = None;
    for (i, &ready) in ready_slots.iter().enumerate() {
        match mode {
            PresentMode::Fifo1 => {
                let slot = previous.map_or(ready, |previous: u64| ready.max(previous + 1));
                result[i] = Some(slot);
                previous = Some(slot);
            }
            PresentMode::Immediate => {
                if i > 0 && ready_slots[i - 1] == ready {
                    result[i - 1] = None;
                }
                result[i] = Some(ready);
            }
        }
    }
    result
}

/// For this fixed-cost trace, explicitly apply the frame-latency-one acquire
/// gate. The previous frame releases the sole presentation slot at glass time.
/// h precedes acquire; a, r and g follow it. Producer timestamps stay prescribed.
fn presentation_slots(trace: &ShimTrace, ready: &[u64], mode: PresentMode) -> Vec<Option<u64>> {
    if mode == PresentMode::Immediate {
        return displayed_slots(ready, mode);
    }
    let t = Duration::from_nanos(PERIODS[0]);
    let u = ORDINARY * 4 / 13;
    let r = ORDINARY * 4 / 13;
    let g = ORDINARY - u - r;
    let mut available = trace.begin;
    trace
        .frames
        .iter()
        .enumerate()
        .map(|(index, frame)| {
            let acquire = (frame.produce + u + Duration::from_micros(100)).max(available);
            if let Some(next) = trace.frames.get(index + 1) {
                assert!(
                    next.produce + u > acquire + Duration::from_micros(200),
                    "a second waiting publication needs latest-mailbox supersession modeled"
                );
            }
            let finished = acquire + Duration::from_micros(200) + r + g;
            let slot = u64::try_from(
                (finished + LATCH_RESERVE - trace.begin)
                    .as_nanos()
                    .div_ceil(t.as_nanos()),
            )
            .unwrap();
            available = trace.begin + t * u32::try_from(slot).unwrap();
            Some(slot)
        })
        .collect()
}

#[test]
fn late_admission_shim_preserves_pointer_access_and_models_queue_or_waste() {
    let t = Duration::from_nanos(PERIODS[0]);
    let now = Instant::now();
    let target = now + t;
    let estimate = Duration::from_millis(2);
    let latch = target - estimate - latch_reserve(LATCH_RESERVE);
    let feasible = latch + Duration::from_micros(200);
    let late = latch + Duration::from_micros(1_200);
    assert_eq!(
        admit_at(Admission::Feasible, feasible, target, estimate, ORDINARY),
        feasible
    );
    assert_eq!(
        admit_at(Admission::Feasible, late, target, estimate, ORDINARY),
        latch + t
    );
    assert_eq!(
        displayed_slots(&[12, 12], PresentMode::Fifo1),
        vec![Some(12), Some(13)]
    );
    assert_eq!(
        displayed_slots(&[12, 12], PresentMode::Immediate),
        vec![None, Some(12)]
    );
    for source in [Source::Content, Source::WaitUntil] {
        let baseline = admission_trace(source, Admission::Now, Duration::from_micros(1_200), true);
        let deferred = admission_trace(
            source,
            Admission::NextLatch,
            Duration::from_micros(1_200),
            true,
        );
        let pointer_produce = |trace: &ShimTrace| {
            trace
                .frames
                .iter()
                .find(|frame| frame.pointer)
                .unwrap()
                .produce
                - trace.pointer.unwrap()
        };
        assert!(pointer_produce(&baseline) > Duration::from_millis(1));
        assert_eq!(pointer_produce(&deferred), Duration::ZERO);
        assert!(deferred.frames[0].pointer);
        assert!(deferred.frames[0].content_count > 0);
        assert_eq!(
            presentation_slots(&baseline, &[], PresentMode::Fifo1),
            vec![Some(12), Some(13), Some(14)],
            "latency-one acquire delays successive frames"
        );
        let no_pointer = admission_trace(
            source,
            Admission::NextLatch,
            Duration::from_micros(1_200),
            false,
        );
        assert_eq!(
            no_pointer.frames.len(),
            1,
            "deferred and successor content coalesce"
        );
        assert_eq!(
            no_pointer.frames[0].produce,
            no_pointer.begin + t * 12 - estimate - latch_reserve(LATCH_RESERVE)
        );
        assert_eq!(
            presentation_slots(&no_pointer, &[], PresentMode::Fifo1),
            vec![Some(12)]
        );
    }
}

fn late_admission_report() {
    println!("\n## Late content and due-after-L WaitUntil: host-only admission shim\n");
    println!(
        "120 Hz, a trained 2 ms p95 latch and 1 ms central/actual serial cost; content or a WaitUntil callback becomes due L+0.2 ms (still feasible) or L+1.2 ms (cannot fit). Rows run both without a pointer and with one arriving 0.35 ms later in the same slot; a second feed update arrives V(k+1)+0.5 ms. `Now` is today's admission; `NextLatch` holds post-L demand until L(k+1); `Feasible` holds it only when receipt+central+m+h+a exceeds V(k+1). Input always remains eligible and includes already-arrived deferred content; this is a tested choice of the shim, not a proposed production contract. The deadline label can still be missed by late input.\n"
    );
    println!(
        "Fifo1 models one presentation slot: a successor's acquire waits until the preceding frame displays, then pays a=0.2 ms, r and g. A frame whose glass time is delayed by that acquire wait is `queued`. The prescribed producer trace can publish while acquire waits; these short traces never accumulate two waiting mailbox publications. Immediate keeps only the newest frame ready for each modeled cutoff; superseded frames are `wasted`. Fifo recomputes render/GPU completion after the acquire wait; the UI scheduler trace is held fixed, so feedback-induced rescheduling and mailbox overwrite are outside this shim. Immediate uses the unblocked render/GPU timeline. These assumptions need hardware traces. Content→glass tracks the first actually displayed snapshot incorporating each tick, including a later snapshot when an earlier one is superseded. Pointer→produce and →glass refer to the first incorporating frame and first displayed snapshot respectively.\n"
    );
    println!(
        "| source | pointer later? | after L ms | admission | present | frames | queued | wasted | content→glass p50/p99 ms | pointer→produce/glass ms | target slots | display slots |"
    );
    println!("|---|---|---:|---|---|---:|---:|---:|---:|---:|---|---|");
    let t = Duration::from_nanos(PERIODS[0]);
    for source in [Source::Content, Source::WaitUntil] {
        for with_pointer in [false, true] {
            for after in [Duration::from_micros(200), Duration::from_micros(1_200)] {
                for policy in [Admission::Now, Admission::NextLatch, Admission::Feasible] {
                    let trace = admission_trace(source, policy, after, with_pointer);
                    let ready: Vec<u64> = trace
                        .frames
                        .iter()
                        .map(|f| {
                            u64::try_from(
                                (f.ready + LATCH_RESERVE - trace.begin)
                                    .as_nanos()
                                    .div_ceil(t.as_nanos()),
                            )
                            .unwrap()
                        })
                        .collect();
                    for mode in [PresentMode::Fifo1, PresentMode::Immediate] {
                        let displayed = presentation_slots(&trace, &ready, mode);
                        let mut content_glass: Vec<_> = trace
                            .content
                            .iter()
                            .enumerate()
                            .map(|(id, at)| {
                                let glass_slot = trace
                                    .frames
                                    .iter()
                                    .zip(&displayed)
                                    .filter_map(|(f, slot)| {
                                        (f.content_count > id).then_some(*slot).flatten()
                                    })
                                    .min()
                                    .unwrap();
                                trace.begin + t * u32::try_from(glass_slot).unwrap() - *at
                            })
                            .collect();
                        content_glass.sort_unstable();
                        let pointer_times = trace.pointer.map_or_else(
                            || "—".into(),
                            |pointer| {
                                let produce =
                                    trace.frames.iter().find(|f| f.pointer).unwrap().produce
                                        - pointer;
                                let slot = trace
                                    .frames
                                    .iter()
                                    .zip(&displayed)
                                    .filter_map(|(f, slot)| f.pointer.then_some(*slot).flatten())
                                    .min()
                                    .unwrap();
                                let glass =
                                    trace.begin + t * u32::try_from(slot).unwrap() - pointer;
                                format!("{:.3}/{:.3}", ms(produce), ms(glass))
                            },
                        );
                        let queued = ready
                            .iter()
                            .zip(&displayed)
                            .filter(|(ready, shown)| shown.is_some_and(|shown| shown > **ready))
                            .count();
                        let wasted = displayed.iter().filter(|slot| slot.is_none()).count();
                        let targets: Vec<_> = trace
                            .frames
                            .iter()
                            .map(|f| (f.target - trace.begin).as_nanos() / t.as_nanos())
                            .collect();
                        println!(
                            "| {source:?} | {with_pointer} | {:.1} | {policy:?} | {mode:?} | {} | {queued} | {wasted} | {} | {pointer_times} | {targets:?} | {displayed:?} |",
                            ms(after),
                            trace.frames.len(),
                            quantiles(&content_glass)
                        );
                    }
                }
            }
        }
    }
    println!(
        "\nThe feasible +0.2 ms case exposes the freshness cost of blanket deferral: its content can reach the current refresh today. In the +1.2 ms case, consuming the slot immediately makes the later pointer wait; deferral lets it produce immediately with the arrived content. Fifo's ordered delay and Immediate's supersession are different costs, and neither can be selected from labeled target misses alone. A WaitUntil callback due after L has the same admission class as late content in this shim.\n"
    );
}
