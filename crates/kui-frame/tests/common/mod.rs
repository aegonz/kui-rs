//! T0 host simulation: a discrete-event model of the V1 WindowTask loop.
//!
//! Each iteration samples the `ManualClock` once, delivers every due link
//! callback, scripted event and present, keeps the link in line with
//! `wants_link`, and steps the scheduler with that one sample. A `Produce`
//! charges the frame's work to the clock before `Completed` is reported, so
//! input and ticks that arrive during the work are seen late, as they would
//! be on the real UI thread. The model never trusts the scheduler's own slot
//! labels: T0 assertions use the script's physical vsync grid.
#![allow(dead_code)] // each T0 binary uses a subset

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kui_frame::{
    ActivityState, Clock, ControlFlow, Decision, FrameDemand, FrameInfo, FrameScheduler, Lane,
    LinkScript, LinkSink, LinkTick, ManualClock, Presented, SchedulerConfig, SchedulerEvent,
    ScriptedLink, VsyncSource,
};

/// 120 Hz.
pub const T120: Duration = Duration::from_nanos(8_333_333);
/// 60 Hz.
pub const T60: Duration = Duration::from_nanos(16_666_667);

#[derive(Default)]
pub struct TickBuffer(Mutex<Vec<LinkTick>>);

impl LinkSink for TickBuffer {
    fn tick(&self, tick: LinkTick) {
        self.0.lock().unwrap().push(tick);
    }
}

impl TickBuffer {
    fn drain(&self) -> Vec<LinkTick> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }
}

/// One `Produce` the simulated host ran.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    /// The clock reading of the step that returned `Produce`.
    pub at: Instant,
    pub info: FrameInfo,
    pub budget: Duration,
    /// UI work actually charged for this frame, including scripted spikes.
    pub work: Duration,
    /// Serial estimate in force when this frame was scheduled.
    pub serial_estimate: Duration,
    /// Whether the frame published (false: a clean frame).
    pub published: bool,
}

/// What a frame reports back: whether it published, and the combined
/// registration `ControlFlow` after firing.
pub type OnFrame = Box<dyn FnMut(&FrameInfo) -> (bool, ControlFlow)>;

/// A seeded permutation of each 100-frame block: 10 frames cost 2 ms,
/// three cost 3.5 ms, and the other 87 retain the simulator's ordinary
/// work. Shuffling each block avoids coupling the spikes to pointer phase
/// while keeping the requested proportions exact over complete blocks.
struct VariableFrameCost {
    order: [u8; 100],
    next: usize,
    seed: u64,
}

impl VariableFrameCost {
    fn new(seed: u64) -> Self {
        Self {
            order: [0; 100],
            next: 100,
            seed,
        }
    }

    fn next(&mut self, ordinary: Duration) -> Duration {
        if self.next == self.order.len() {
            for (index, value) in self.order.iter_mut().enumerate() {
                *value = u8::try_from(index).unwrap();
            }
            for index in (1..self.order.len()).rev() {
                self.seed = self
                    .seed
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let other = usize::try_from(self.seed >> 33).unwrap() % (index + 1);
                self.order.swap(index, other);
            }
            self.next = 0;
        }
        let cost = match self.order[self.next] {
            0..=2 => Duration::from_micros(3_500),
            3..=12 => Duration::from_millis(2),
            _ => ordinary,
        };
        self.next += 1;
        cost
    }
}

pub struct Sim {
    pub clock: Arc<ManualClock>,
    pub sched: FrameScheduler,
    pub link: ScriptedLink,
    pub script: LinkScript,
    ticks: Arc<TickBuffer>,
    events: VecDeque<(Instant, SchedulerEvent)>,
    presents: VecDeque<(Instant, u64)>,
    /// UI time each produced frame costs (c).
    pub work: Duration,
    variable_work: Option<VariableFrameCost>,
    /// Stage costs reported for each published frame: (u, r, g). `None`
    /// reports `(work, 0, 0)`. Handoff and acquire use the fixed reserve.
    pub costs: Option<(Duration, Duration, Duration)>,
    /// Time from the end of the work to `Presented`; `None` never presents.
    pub present_delay: Option<Duration>,
    pub on_frame: OnFrame,
    pub frames: Vec<Frame>,
    /// `Idle` returned while work was pending in a visible window.
    pub parks: u64,
    /// Ingest-only steps (`Decision::Ingest`) while covered.
    pub ingests: u64,
    /// Loop iterations that ended in a wait.
    pub waits: u64,
    next_frame_id: u64,
}

impl Sim {
    /// A host whose clock starts one period before the script's first vsync.
    pub fn new(script: LinkScript, config: SchedulerConfig) -> Self {
        let clock = Arc::new(ManualClock::new(script.first_vsync - script.period));
        let ticks = Arc::new(TickBuffer::default());
        let link = ScriptedLink::new(&script, clock.clone(), ticks.clone());
        Self {
            clock,
            sched: FrameScheduler::new(config),
            link,
            script,
            ticks,
            events: VecDeque::new(),
            presents: VecDeque::new(),
            work: Duration::from_millis(1),
            variable_work: None,
            costs: None,
            present_delay: Some(Duration::from_millis(2)),
            on_frame: Box::new(|_| (true, ControlFlow::Break)),
            frames: Vec::new(),
            parks: 0,
            ingests: 0,
            waits: 0,
            next_frame_id: 0,
        }
    }

    /// The T0 default: a jittered 120 Hz link for `vsyncs` vsyncs.
    pub fn jittered(vsyncs: u64, seed: u64) -> Self {
        let v0 = Instant::now() + Duration::from_millis(100);
        Self::new(
            LinkScript::jittered(v0, T120, vsyncs, seed),
            SchedulerConfig::for_period(T120),
        )
    }

    /// A perfect 120 Hz link for `vsyncs` vsyncs.
    pub fn steady(vsyncs: u64) -> Self {
        let v0 = Instant::now() + Duration::from_millis(100);
        Self::new(
            LinkScript::steady(v0, T120, vsyncs),
            SchedulerConfig::for_period(T120),
        )
    }

    /// V(k) of the script's nominal grid.
    pub fn vsync(&self, k: u64) -> Instant {
        let s = &self.script;
        match s.period_change {
            Some((at, period)) if k > at => {
                s.first_vsync
                    + s.period * u32::try_from(at).unwrap()
                    + period * u32::try_from(k - at).unwrap()
            }
            _ => s.first_vsync + s.period * u32::try_from(k).unwrap(),
        }
    }

    /// The physical slot containing `at` (negative before V(0)).
    pub fn physical_slot(&self, at: Instant) -> i64 {
        let s = &self.script;
        if at < s.first_vsync {
            let before = (s.first_vsync - at)
                .as_nanos()
                .div_ceil(s.period.as_nanos());
            return -i64::try_from(before).unwrap();
        }
        if let Some((change, period)) = s.period_change {
            let boundary = self.vsync(change);
            if at >= boundary {
                let n = (at - boundary).as_nanos() / period.as_nanos();
                return i64::try_from(u128::from(change) + n).unwrap();
            }
        }
        i64::try_from((at - s.first_vsync).as_nanos() / s.period.as_nanos()).unwrap()
    }

    pub fn clock_now(&self) -> Instant {
        self.clock.now()
    }

    /// Schedule `event` for `at` (kept in time order, stable).
    pub fn at(&mut self, at: Instant, event: SchedulerEvent) {
        let index = self.events.partition_point(|(t, _)| *t <= at);
        self.events.insert(index, (at, event));
    }

    pub fn pointer(&mut self, at: Instant) {
        self.at(
            at,
            SchedulerEvent::Input {
                at,
                received: at,
                pointer: true,
            },
        );
    }

    pub fn key(&mut self, at: Instant) {
        self.at(
            at,
            SchedulerEvent::Input {
                at,
                received: at,
                pointer: false,
            },
        );
    }

    pub fn content(&mut self, at: Instant) {
        self.at(at, SchedulerEvent::Demand(FrameDemand::from(Lane::Paint)));
    }

    /// Pointer events every `every` in `[from, to)`.
    pub fn pointer_stream(&mut self, from: Instant, to: Instant, every: Duration) {
        let mut at = from;
        while at < to {
            self.pointer(at);
            at += every;
        }
    }

    pub fn activity(&mut self, at: Instant, state: ActivityState) {
        self.at(at, SchedulerEvent::Activity(state));
    }

    /// Every frame fires an endless registration (`Continue`).
    pub fn animate_forever(&mut self) {
        self.on_frame = Box::new(|_| (true, ControlFlow::Continue));
    }

    /// Charge deterministic frame-cost spikes and report them to the
    /// scheduler's stage estimator unless `costs` explicitly overrides it.
    pub fn vary_work(&mut self, seed: u64) {
        self.variable_work = Some(VariableFrameCost::new(seed));
    }

    fn feed(&mut self, now: Instant) {
        self.link.deliver_due();
        for tick in self.ticks.drain() {
            self.sched.observe(SchedulerEvent::Link(tick));
        }
        while let Some(&(at, event)) = self.events.front()
            && at <= now
        {
            self.events.pop_front();
            self.sched.observe(event);
        }
        while let Some(&(at, frame_id)) = self.presents.front()
            && at <= now
        {
            self.presents.pop_front();
            self.sched.observe(SchedulerEvent::Presented(Presented {
                frame_id,
                at,
                exact: false,
                render_cost: None,
            }));
        }
    }

    fn sync_link(&mut self) {
        let wanted = self.sched.wants_link();
        if wanted && !self.link.is_running() {
            self.link.start();
        } else if !wanted && self.link.is_running() {
            self.link.stop();
        }
    }

    fn run_frame(&mut self, now: Instant, produce: kui_frame::Produce) {
        let work = self
            .variable_work
            .as_mut()
            .map_or(self.work, |costs| costs.next(self.work));
        self.clock.advance(work);
        let (published, next) = (self.on_frame)(&produce.info);
        self.frames.push(Frame {
            at: now,
            info: produce.info,
            budget: produce.budget,
            work,
            serial_estimate: self.sched.serial_estimate(),
            published,
        });
        let frame_id = published.then(|| {
            self.next_frame_id += 1;
            self.next_frame_id
        });
        if let Some(id) = frame_id {
            let (u, r, g) = self.costs.unwrap_or((work, Duration::ZERO, Duration::ZERO));
            self.sched.observe(SchedulerEvent::StageCosts { u, r, g });
            if let Some(delay) = self.present_delay {
                self.presents.push_back((self.clock.now() + delay, id));
            }
        }
        self.sched.observe(SchedulerEvent::Completed {
            published: frame_id,
        });
        self.sched.observe(SchedulerEvent::Registrations(next));
    }

    /// Run the host loop until the clock reaches `end`.
    pub fn run_until(&mut self, end: Instant) {
        loop {
            let now = self.clock.now();
            if now > end {
                return;
            }
            self.feed(now);
            self.sync_link();
            let wake = match self.sched.step(now) {
                Decision::Produce(produce) => {
                    self.run_frame(now, produce);
                    continue;
                }
                Decision::WaitUntil(at) => {
                    assert!(
                        at > now,
                        "WaitUntil({at:?}) is not after now ({now:?}): a spin"
                    );
                    Some(at)
                }
                Decision::Idle => {
                    if self.sched.has_pending() && !self.sched.activity().occluded {
                        self.parks += 1;
                    }
                    None
                }
                // A covered window's ingest-only step: no frame.
                Decision::Ingest => {
                    self.ingests += 1;
                    continue;
                }
            };
            self.waits += 1;
            let next = [
                wake,
                self.link.next_delivery(),
                self.events.front().map(|(t, _)| *t),
                self.presents.front().map(|(t, _)| *t),
            ]
            .into_iter()
            .flatten()
            .min();
            match next {
                Some(at) if at <= end => self.clock.set(at.max(now)),
                _ => {
                    self.clock.set(end.max(now));
                    return;
                }
            }
        }
    }

    /// Published frames per physical slot.
    pub fn published_per_slot(&self) -> BTreeMap<i64, usize> {
        let mut per_slot = BTreeMap::new();
        for frame in self.frames.iter().filter(|f| f.published) {
            *per_slot.entry(self.physical_slot(frame.at)).or_insert(0) += 1;
        }
        per_slot
    }

    /// Published frames produced in `[from, to)`.
    pub fn published_between(&self, from: Instant, to: Instant) -> Vec<Frame> {
        self.frames
            .iter()
            .filter(|f| f.published && f.at >= from && f.at < to)
            .copied()
            .collect()
    }
}
