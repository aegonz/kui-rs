//! The frame loop: what a scene is, and how one is run.
//!
//! A run is paced or back to back, in the `wait` mode (each frame waits for
//! its GPU work, the prototype's mode, used for parity) or the `free` mode
//! (frames are not waited for, as in the product; at most [`FREE_SLOTS`] are
//! in flight, each with its own timestamp slot and bracket).
//!
//! A scene produces one frame per call: its CPU work, its passes (each timed
//! pass takes [`FrameCx::timestamps`]) and its submit (through
//! [`FrameCx::submit`], which brackets it). Everything a scene does runs in
//! the `Own` allocation region (the renderer's facade switches to `Wgpu`
//! inside); the harness's own measurement runs in `Measure`.

use std::time::{Duration, Instant};

use crate::counters::{Region, Snapshot, Totals};
use crate::gpu::OpenError;
use crate::measure::bracket::{Bracket, CbTimes};
use crate::measure::clock::Probe;
use crate::measure::pace::{Effective, Pace, Pacer, Start};
use crate::measure::timing::{FrameGpu, PassTimer, Placement, ReadRoute};
use crate::preflight::{UtilSample, UtilSampler};
use crate::wake::cpu::{self, CoreLayout, Qos, ThreadCounts};
use crate::wake::{Arm, WakeResult, WakeSpec};

/// CPU phases a frame may mark.
pub const MAX_PHASES: usize = 8;
/// Frames in flight in the free mode.
pub const FREE_SLOTS: usize = 3;
/// How long a completed frame's post sentinel is waited for.
const BRACKET_WAIT: Duration = Duration::from_millis(100);
/// The script clock's rate back to back (the prototype's `NOMINAL_HZ`).
const NOMINAL_HZ: f64 = 120.0;

/// A target's size and format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TargetSpec {
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
}

/// What a scene is opened with: the product's targets (renderer-spine 3.3:
/// the retained target and a drawable-sized one, sRGB unless asked
/// otherwise).
#[derive(Clone, Copy, Debug)]
pub struct OpenCx {
    pub retained: TargetSpec,
    pub drawable: TargetSpec,
    /// Bench only: the quad split's threshold the grid scenes draw at
    /// (`WindowRenderer::set_quad_split`, kui-render's `testing` accessor),
    /// else [`kui_render::SLIM_MIN`]. The `quad_mix` scenes' knob.
    #[doc(hidden)]
    pub quad_slim_min: Option<u32>,
}

/// A fixed scene the harness times.
pub trait Scene {
    /// Its timed passes' names, by pass number (at most
    /// [`crate::measure::timing::MAX_PASSES`]).
    fn passes(&self) -> &'static [&'static str];
    /// The device it draws with; the harness times on the same device.
    fn device(&self) -> &wgpu::Device;
    fn queue(&self) -> &wgpu::Queue;
    /// Produce one frame. A frame that submits nothing counts as not
    /// rendered (idle renders nothing).
    fn frame(&mut self, cx: &mut FrameCx<'_>);
    /// The format the scene draws into when its renderer fixes it rather
    /// than the [`OpenCx`] (the report names this one).
    fn drawn_format(&self) -> Option<wgpu::TextureFormat> {
        None
    }
    /// Whether its renderer submits through [`FrameCx::before_submit`] and
    /// [`FrameCx::after_submit`] rather than [`FrameCx::submit`]: then a
    /// same-submit resolve cannot ride along, and the run is refused.
    fn submits_itself(&self) -> bool {
        false
    }
}

/// One `--scene` entry. Scene modules list theirs; `scenes::all` joins them.
pub struct SceneEntry {
    pub name: &'static str,
    pub about: &'static str,
    pub open: fn(&OpenCx) -> Result<Box<dyn Scene>, OpenError>,
}

/// Whether frames wait for their GPU work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Wait,
    Free,
}

impl Mode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Wait => "wait",
            Self::Free => "free",
        }
    }
}

/// What a scene sees of one frame.
pub struct FrameCx<'a> {
    frame: u64,
    time: f64,
    device: &'a wgpu::Device,
    queue: &'a wgpu::Queue,
    timer: Option<&'a PassTimer>,
    bracket: &'a mut Bracket,
    slot: usize,
    phases: [(&'static str, f32); MAX_PHASES],
    n_phases: usize,
    last: Instant,
    submit_us: Option<f32>,
    /// Time spent in the bench's own work inside the frame call (the
    /// bracket's sentinels, a same-submit resolve).
    measure: Duration,
    /// `measure` at the last mark.
    measure_at_mark: Duration,
    index: Option<wgpu::SubmissionIndex>,
}

impl<'a> FrameCx<'a> {
    /// The frame's number, warm-up included.
    pub const fn frame(&self) -> u64 {
        self.frame
    }

    /// The frame's time on the script clock, in seconds.
    pub const fn time(&self) -> f64 {
        self.time
    }

    /// The timestamp writes for timed pass `pass`; `None` when untimed.
    pub fn timestamps(&self, pass: u32) -> Option<wgpu::RenderPassTimestampWrites<'a>> {
        self.timer.and_then(|t| t.writes(pass))
    }

    /// End the CPU phase `phase`, which ran since the frame started or since
    /// the previous mark, less the bench's own work inside it.
    pub fn mark(&mut self, phase: &'static str) {
        let now = Instant::now();
        if self.n_phases < MAX_PHASES {
            let bench = self.measure.saturating_sub(self.measure_at_mark);
            self.phases[self.n_phases] = (phase, us((now - self.last).saturating_sub(bench)));
            self.n_phases += 1;
        }
        self.last = now;
        self.measure_at_mark = self.measure;
    }

    /// Submit the frame, bracketed.
    ///
    /// # Panics
    ///
    /// When the device was lost: wgpu submits nothing, and a bench frame
    /// has nothing to measure.
    pub fn submit<I>(&mut self, commands: I) -> wgpu::SubmissionIndex
    where
        I: IntoIterator<Item = wgpu::CommandBuffer>,
    {
        self.before_submit();
        let resolve = match self.timer {
            Some(t) if t.placement() == Placement::SameSubmit => {
                let _measure = Region::Measure.enter();
                let start = Instant::now();
                let resolve = t.same_submit_resolve(self.device);
                self.measure += start.elapsed();
                resolve
            }
            _ => None,
        };
        let start = Instant::now();
        let index = {
            let _wgpu = Region::Wgpu.enter();
            self.queue
                .submit(commands.into_iter().chain(resolve))
                .expect("a bench frame is submitted (wgpu submits nothing on a lost device)")
        };
        self.submit_us = Some(us(start.elapsed()));
        self.after_submit(index.clone());
        index
    }

    /// For a renderer that submits itself: call right before its submit.
    /// Without timestamps there are no GPU rows, so nothing is bracketed.
    pub fn before_submit(&mut self) {
        if self.timer.is_none() {
            return;
        }
        let _measure = Region::Measure.enter();
        let start = Instant::now();
        self.bracket.before_submit(self.slot);
        self.measure += start.elapsed();
    }

    /// For a renderer that submits itself: call right after, with its index.
    pub fn after_submit(&mut self, index: wgpu::SubmissionIndex) {
        if self.timer.is_some() {
            let _measure = Region::Measure.enter();
            let start = Instant::now();
            self.bracket.after_submit(self.slot);
            self.measure += start.elapsed();
        }
        self.index = Some(index);
    }
}

/// The scheduling class the run thread asks for before its frames (the
/// wake study compares them; [`crate::wake`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadClass {
    /// `QOS_CLASS_USER_INTERACTIVE`, as the product's frame-path threads
    /// and the prototype's headless run ask.
    UserInteractive,
    /// `QOS_CLASS_DEFAULT`, what a thread the process spawns starts at.
    Default,
    /// `QOS_CLASS_UTILITY`.
    Utility,
    /// No call: the class the process gave the thread, as the acceptance
    /// run has (a command-line process's main thread is user-interactive).
    Inherit,
}

impl ThreadClass {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UserInteractive => "user-interactive",
            Self::Default => "default",
            Self::Utility => "utility",
            Self::Inherit => "inherit",
        }
    }

    /// The class asked for; `None` for [`Self::Inherit`].
    pub const fn qos(self) -> Option<Qos> {
        match self {
            Self::UserInteractive => Some(Qos::UserInteractive),
            Self::Default => Some(Qos::Default),
            Self::Utility => Some(Qos::Utility),
            Self::Inherit => None,
        }
    }
}

/// One run's settings.
#[derive(Clone, Copy, Debug)]
pub struct RunSpec {
    pub pace: Pace,
    pub mode: Mode,
    pub frames: usize,
    pub warmup: usize,
    pub placement: Placement,
    pub thread: ThreadClass,
    /// Read the GPU's utilisation during the frames too
    /// ([`crate::preflight::UtilSampler`]); frames that overlap a reading
    /// are flagged ([`FrameRec::util_overlap`]).
    pub gpu_util_during: bool,
    /// The wake-cost study's arms (none by default).
    pub wake: WakeSpec,
}

/// One measured frame.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameRec {
    pub rendered: bool,
    /// CPU µs by phase, indexed like [`RunResult::phases`].
    pub cpu_us: [Option<f32>; MAX_PHASES],
    /// The scene's whole frame call, less [`Self::measure_us`].
    pub frame_us: f32,
    /// `None` for a renderer that submits itself.
    pub submit_us: Option<f32>,
    /// The bench's own work inside the frame call (sentinels, a same-submit
    /// resolve), left out of `frame_us`.
    pub measure_us: f32,
    /// How late the frame started after its deadline (paced).
    pub late_us: f32,
    /// The completion wait (wait mode).
    pub wait_us: f32,
    pub gpu: Option<FrameGpu>,
    pub cb: Option<CbTimes>,
    pub own: Totals,
    pub wgpu: Totals,
    pub measure: Totals,
    /// The frame's span (its start to the start of the frame that reuses
    /// its slot) overlapped a utilisation reading; the report leaves it out
    /// of the timing rows.
    pub util_overlap: bool,
    /// With [`WakeSpec::counters`]: the core the frame started on, and the
    /// thread's instructions and cycles over the frame call (the bench's
    /// own work inside it included).
    pub core: Option<u32>,
    pub counts: Option<ThreadCounts>,
    /// From the frame's start to the end of its settle: with
    /// [`Self::late_us`], whether it ended past the next slot.
    pub busy_us: f32,
    /// How long the wait spun before the slot ([`WakeSpec::spin_before`]).
    pub spin_us: f32,
}

/// A quiet-time lock's state when a run started.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockState {
    pub path: String,
    /// `absent`, `held` or `stale` (older than 45 minutes, the gate's rule).
    pub state: &'static str,
}

/// One run.
#[derive(Debug)]
pub struct RunResult {
    pub spec: RunSpec,
    pub phases: Vec<&'static str>,
    pub passes: &'static [&'static str],
    /// The measured frames (warm-up dropped).
    pub recs: Vec<FrameRec>,
    pub effective: Effective,
    /// Free mode: frames that had to wait for their slot.
    pub slot_waits: u64,
    pub read_route: Option<ReadRoute>,
    /// Completion polls that failed other than by timing out.
    pub poll_errors: u64,
    pub bracket: bool,
    pub probe_before_us: Option<f64>,
    pub probe_after_us: Option<f64>,
    pub load_before: f64,
    pub load_after: f64,
    /// The GPU's device utilisation before the warm-up and after the last
    /// frame, in percent ([`crate::preflight::gpu_util`]).
    pub gpu_util_before: Option<u32>,
    pub gpu_util_after: Option<u32>,
    /// With [`RunSpec::gpu_util_during`]: its readings during the frames,
    /// one per [`crate::preflight::DURING_GAP`], the run's own work
    /// included (unreadable ones left out).
    pub gpu_util_during: Option<Vec<u32>>,
    pub locks: Vec<LockState>,
    /// The kernel's class for the run thread after [`RunSpec::thread`]'s
    /// call, before any arm.
    pub class_seen: &'static str,
    /// What the arms set, saw and put back.
    pub wake: WakeResult,
    /// The core layout, read when frames recorded their cores.
    pub layout: Option<CoreLayout>,
}

impl RunResult {
    pub fn timestamps(&self) -> bool {
        self.read_route.is_some()
    }
}

/// The loop's state between frames.
struct Loop {
    device: wgpu::Device,
    queue: wgpu::Queue,
    mode: Mode,
    slots: usize,
    timer: Option<PassTimer>,
    bracket: Bracket,
    /// Free mode without timestamps: each slot's submission in flight.
    inflight: [Option<wgpu::SubmissionIndex>; FREE_SLOTS],
    recs: Vec<FrameRec>,
    phases: Vec<&'static str>,
    slot_waits: u64,
}

/// File a frame's GPU times, with its bracket, under its record.
fn store(recs: &mut [FrameRec], bracket: &mut Bracket, slots: usize, frame: u64, gpu: FrameGpu) {
    if let Some(rec) = recs.get_mut(frame as usize) {
        rec.gpu = Some(gpu);
        rec.cb = bracket.take(frame as usize % slots, BRACKET_WAIT);
    }
}

impl Loop {
    /// Claim frame `f`'s timestamp slot, first reading the frame that still
    /// holds it (free mode, a GPU that fell behind).
    fn claim_slot(&mut self, f: usize) {
        let Self {
            device,
            queue,
            slots,
            timer,
            bracket,
            inflight,
            recs,
            slot_waits,
            ..
        } = self;
        let slot = f % *slots;
        if let Some(t) = timer.as_mut() {
            if !t.begin(f as u64) {
                let _measure = Region::Measure.enter();
                *slot_waits += 1;
                t.finish(
                    device,
                    queue,
                    Some((f - *slots) as u64),
                    &mut |frame, gpu| {
                        store(recs, bracket, *slots, frame, gpu);
                    },
                );
                let _ = t.begin(f as u64);
            }
        } else if let Some(index) = inflight[slot].take() {
            // No timestamps: the slot's last frame still bounds the frames
            // in flight.
            let _measure = Region::Measure.enter();
            if !done(device, &index) {
                *slot_waits += 1;
                wait_for(device, index);
            }
        }
    }

    /// Add a frame's CPU phase marks to its record.
    fn record_marks(&mut self, f: usize, marks: &[(&'static str, f32)]) {
        for &(name, value) in marks {
            let phases = &mut self.phases;
            let at = phases.iter().position(|p| *p == name).or_else(|| {
                (phases.len() < MAX_PHASES).then(|| {
                    phases.push(name);
                    phases.len() - 1
                })
            });
            if let Some(at) = at {
                let cell = &mut self.recs[f].cpu_us[at];
                *cell = Some(cell.unwrap_or(0.0) + value);
            }
        }
    }

    /// After frame `f`'s call: wait for it (wait mode) or poll (free mode),
    /// and read whatever GPU times are ready.
    fn settle(&mut self, f: usize, index: Option<wgpu::SubmissionIndex>) {
        let _measure = Region::Measure.enter();
        let Self {
            device,
            queue,
            mode,
            slots,
            timer,
            bracket,
            inflight,
            recs,
            ..
        } = self;
        let slots = *slots;
        let mut file =
            |frame: u64, gpu: FrameGpu| store(recs.as_mut_slice(), bracket, slots, frame, gpu);
        match (index, timer.as_mut()) {
            (Some(index), Some(t)) => {
                t.submitted(index.clone());
                if *mode == Mode::Wait {
                    let waited = Instant::now();
                    wait_for(device, index);
                    let wait_us = us(waited.elapsed());
                    t.finish(device, queue, Some(f as u64), &mut file);
                    recs[f].wait_us = wait_us;
                } else {
                    t.poll(device, queue, &mut file);
                }
            }
            (Some(index), None) => {
                if *mode == Mode::Wait {
                    let waited = Instant::now();
                    wait_for(device, index);
                    recs[f].wait_us = us(waited.elapsed());
                } else {
                    inflight[f % slots] = Some(index);
                }
            }
            (None, Some(t)) => t.abandon(),
            (None, None) => {}
        }
    }

    /// Frame `f` at scene time `time`, started at `next`, then its record.
    /// The arm's frame starts as the wait returns (a work interval opens,
    /// starting at the slot) and ends after the scene's frame call. Returns
    /// when the call started.
    fn frame(
        &mut self,
        scene: &mut dyn Scene,
        f: usize,
        time: f64,
        next: Start,
        arm: &mut Arm,
        counters: bool,
    ) -> Instant {
        let Start { at, late, spun } = next;
        let core = if counters { cpu::core() } else { None };
        arm.frame_start(late);
        let before = Snapshot::now();
        self.claim_slot(f);
        let counts_before = if counters { ThreadCounts::now() } else { None };
        let start = Instant::now();
        let mut cx = FrameCx {
            frame: f as u64,
            time,
            device: &self.device,
            queue: &self.queue,
            timer: self.timer.as_ref(),
            bracket: &mut self.bracket,
            slot: f % self.slots,
            phases: [("", 0.0); MAX_PHASES],
            n_phases: 0,
            last: start,
            submit_us: None,
            measure: Duration::ZERO,
            measure_at_mark: Duration::ZERO,
            index: None,
        };
        {
            let _own = Region::Own.enter();
            scene.frame(&mut cx);
        }
        let elapsed = start.elapsed();
        let counts = counts_before
            .zip(if counters { ThreadCounts::now() } else { None })
            .map(|(a, b)| b.since(a));
        arm.frame_end();
        let (marks, n_marks, submit_us, measure, index) =
            (cx.phases, cx.n_phases, cx.submit_us, cx.measure, cx.index);
        let rec = &mut self.recs[f];
        rec.rendered = index.is_some();
        rec.frame_us = us(elapsed.saturating_sub(measure));
        rec.measure_us = us(measure);
        rec.late_us = us(late);
        rec.spin_us = us(spun);
        rec.submit_us = submit_us;
        rec.core = core;
        rec.counts = counts;
        self.record_marks(f, &marks[..n_marks]);
        self.settle(f, index);
        let busy = at.elapsed();
        let delta = Snapshot::now().since(before);
        let rec = &mut self.recs[f];
        rec.busy_us = us(busy);
        rec.own = delta.region(Region::Own);
        rec.wgpu = delta.region(Region::Wgpu);
        rec.measure = delta.region(Region::Measure);
        start
    }

    /// Read every frame still in flight.
    fn drain(&mut self) {
        let Self {
            device,
            queue,
            slots,
            timer,
            bracket,
            inflight,
            recs,
            ..
        } = self;
        let _measure = Region::Measure.enter();
        if let Some(t) = timer.as_mut() {
            t.finish(device, queue, None, &mut |frame, gpu| {
                store(recs, bracket, *slots, frame, gpu);
            });
        }
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        *inflight = [const { None }; FREE_SLOTS];
    }
}

/// Run `spec` on `scene`, with the clock probe before and after when given.
///
/// The calling thread asks for `spec.thread`'s class (none for
/// [`ThreadClass::Inherit`]) and stays in it. The wake arms
/// ([`RunSpec::wake`]) are set up before the warm-up and taken down after
/// the last frame, on this thread.
pub fn run(scene: &mut dyn Scene, spec: &RunSpec, mut probe: Option<&mut Probe>) -> RunResult {
    let (class_seen, class_error, layout) = set_up_thread(spec);
    let counters = spec.wake.counters;
    let (device, queue) = (scene.device().clone(), scene.queue().clone());
    let passes = scene.passes();
    let slots = match spec.mode {
        Mode::Wait => 1,
        Mode::Free => FREE_SLOTS,
    };
    let timer = {
        let _measure = Region::Measure.enter();
        PassTimer::new(&device, &queue, passes.len() as u32, slots, spec.placement).ok()
    };
    let load_before = load_average();
    let gpu_util_before = crate::preflight::gpu_util();
    let locks = lock_states();
    let mut probe_before_us = None;
    let total = spec.warmup + spec.frames;
    let mut state = Loop {
        bracket: Bracket::new(&queue, slots),
        device,
        queue,
        mode: spec.mode,
        slots,
        timer,
        inflight: [const { None }; FREE_SLOTS],
        recs: vec![FrameRec::default(); total],
        phases: Vec::with_capacity(MAX_PHASES),
        slot_waits: 0,
    };
    let mut pacer = Pacer::new(spec.pace).spin_before(spec.wake.spin_before);
    let nominal_hz = spec.pace.target_hz().unwrap_or(NOMINAL_HZ);
    let sampler = spec
        .gpu_util_during
        .then(|| UtilSampler::start(crate::preflight::DURING_GAP));
    let mut starts = Vec::with_capacity(total);
    let cores = layout.as_ref().map_or(64, |l| l.cores() as usize);
    let mut arm = Arm::start(&spec.wake, spec.pace.period(), cores);

    for f in 0..total {
        if f == spec.warmup {
            // The probe reads the clock state the measured frames start in;
            // its time is left out of the rate.
            pacer.pause();
            probe_before_us = probe
                .as_deref_mut()
                .and_then(|p| p.measure(&state.device, &state.queue));
            pacer.resume();
            pacer.start_measuring();
        }
        let next = pacer.wait_next();
        let time = (f + 1) as f64 / nominal_hz;
        starts.push(state.frame(scene, f, time, next, &mut arm, counters));
    }
    let effective = pacer.effective();
    let mut wake = arm.finish();
    wake.errors.extend(class_error);
    // Stopped now, joined after the probe: a reading in flight must not
    // delay the probe of the clock state the frames ended in.
    if let Some(sampler) = &sampler {
        sampler.stop();
    }
    state.drain();
    let drained = Instant::now();
    let probe_after_us = probe.and_then(|p| p.measure(&state.device, &state.queue));
    let gpu_util_during =
        sampler.map(|s| flag_overlaps(&mut state.recs, &starts, slots, drained, &s.finish()));
    let gpu_util_after = crate::preflight::gpu_util();
    let mut recs = state.recs;
    recs.drain(..spec.warmup.min(recs.len()));
    RunResult {
        spec: *spec,
        phases: state.phases,
        passes,
        recs,
        effective,
        slot_waits: state.slot_waits,
        read_route: state.timer.as_ref().map(PassTimer::read_route),
        poll_errors: state.timer.as_ref().map_or(0, PassTimer::poll_errors),
        bracket: state.bracket.available(),
        probe_before_us,
        probe_after_us,
        load_before,
        load_after: load_average(),
        gpu_util_before,
        gpu_util_after,
        gpu_util_during,
        locks,
        class_seen,
        wake,
        layout,
    }
}

/// Flag each frame whose span, from its start to the start of the frame
/// that reuses its slot (or the end of the drain), overlaps a reading; the
/// readings' percentages.
fn flag_overlaps(
    recs: &mut [FrameRec],
    starts: &[Instant],
    slots: usize,
    end: Instant,
    samples: &[UtilSample],
) -> Vec<u32> {
    for (f, (rec, &from)) in recs.iter_mut().zip(starts).enumerate() {
        let to = starts.get(f + slots).copied().unwrap_or(end);
        rec.util_overlap = samples.iter().any(|s| s.start < to && s.end > from);
    }
    samples.iter().filter_map(|s| s.pct).collect()
}

fn us(d: Duration) -> f32 {
    (d.as_secs_f64() * 1e6) as f32
}

/// Whether `index` has completed, without waiting.
fn done(device: &wgpu::Device, index: &wgpu::SubmissionIndex) -> bool {
    !matches!(
        device.poll(wgpu::PollType::Wait {
            submission_index: Some(index.clone()),
            timeout: Some(Duration::ZERO),
        }),
        Err(wgpu::PollError::Timeout)
    )
}

fn wait_for(device: &wgpu::Device, index: wgpu::SubmissionIndex) {
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: Some(index),
        timeout: Some(Duration::from_secs(10)),
    });
}

/// Ask for `spec.thread`'s class on the calling thread: the class the
/// kernel gave it, an error when that is not the class asked for, and the
/// core layout when an arm reports cores. A thread an earlier run's
/// time-constraint policy left without a class cannot take one again (the
/// kernel's rule, [`crate::wake::time_constraint`]); under a policy arm
/// that is no error, since the policy replaces the class for the frames.
fn set_up_thread(spec: &RunSpec) -> (&'static str, Option<String>, Option<CoreLayout>) {
    let asked = spec.thread.qos();
    let status = asked.map(Qos::set_self);
    let seen = cpu::kernel_qos_name();
    let policy_arm = spec.wake.time_constraint || spec.wake.work_interval.is_some();
    let call = match status {
        Some(Err(code)) => format!("the call returned {code}"),
        _ => "the call returned 0".to_owned(),
    };
    // Off macOS there is no class to read: the call is made and not checked.
    let error = asked
        .filter(|q| cfg!(target_os = "macos") && seen != q.as_str())
        .filter(|_| !(policy_arm && seen == "unspecified"))
        .map(|q| format!("asked for {} ({call}), runs at {seen}", q.as_str()));
    let layout = (spec.wake.counters || spec.wake.side_work.is_some())
        .then(CoreLayout::read)
        .flatten();
    (seen, error, layout)
}

/// Run the calling thread at utility QoS: the utilisation sampler's thread,
/// so its readings yield to the run thread. A failure leaves it as it was.
pub(crate) fn utility() {
    #[cfg(target_os = "macos")]
    // SAFETY: changes only the calling thread's QoS class; no pointers.
    unsafe {
        let _ = libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

/// The 1-minute load average (NaN when unavailable).
pub fn load_average() -> f64 {
    let mut out = [0.0_f64; 3];
    // SAFETY: getloadavg writes at most 3 doubles into `out`.
    let n = unsafe { libc::getloadavg(out.as_mut_ptr(), 3) };
    if n < 1 { f64::NAN } else { out[0] }
}

/// The quiet-time locks' states. `KUI_AB_PERF_LOCK` names them, space
/// separated, as the per-PR timing check reads it; unset, there are none.
pub fn lock_states() -> Vec<LockState> {
    let paths = std::env::var("KUI_AB_PERF_LOCK").unwrap_or_default();
    paths
        .split_whitespace()
        .map(|path| {
            let age = std::fs::metadata(path)
                .ok()
                .and_then(|m| m.modified().ok())
                .map(|t| t.elapsed().unwrap_or_default());
            let state = match age {
                None => "absent",
                Some(age) if age > Duration::from_mins(45) => "stale",
                Some(_) => "held",
            };
            LockState {
                path: path.to_owned(),
                state,
            }
        })
        .collect()
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    fn spec(thread: ThreadClass, wake: WakeSpec) -> RunSpec {
        RunSpec {
            pace: Pace::hz(120.0),
            mode: Mode::Wait,
            frames: 1,
            warmup: 0,
            placement: Placement::AfterCompletion,
            thread,
            gpu_util_during: false,
            wake,
        }
    }

    /// The class asked for is the class the kernel gives, or an arm error;
    /// a thread an earlier time-constraint run left without a class is no
    /// error under a policy arm only.
    #[test]
    fn a_class_the_kernel_does_not_give_is_an_arm_error() {
        std::thread::spawn(|| {
            let none = WakeSpec::default();
            let error = |thread| set_up_thread(&spec(thread, none)).1;
            assert_eq!(error(ThreadClass::Default), None);
            assert_eq!(cpu::kernel_qos_name(), "default");
            assert_eq!(error(ThreadClass::UserInteractive), None);
            let mut policy =
                crate::wake::time_constraint::apply(Duration::from_millis(8)).expect("policy");
            assert!(policy.restore().expect("restore").policy);
            let refused = error(ThreadClass::UserInteractive).expect("an arm error");
            assert!(
                refused.contains("asked for user-interactive") && refused.contains("unspecified"),
                "{refused}"
            );
            assert_eq!(error(ThreadClass::Inherit), None);
            let policy_arm = WakeSpec {
                time_constraint: true,
                ..WakeSpec::default()
            };
            assert_eq!(
                set_up_thread(&spec(ThreadClass::UserInteractive, policy_arm)).1,
                None
            );
        })
        .join()
        .expect("class thread");
    }
}
