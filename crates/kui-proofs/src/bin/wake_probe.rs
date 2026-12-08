//! F-497's window probe: how long a request the UI thread sends takes to
//! start on the app's runtime, with the UI thread's held wakes on, off, and
//! through a direct outbox.
//!
//! `cargo run -p kui-proofs --release --bin wake_probe`
//!
//! It drives itself and needs no one at the screen: it opens a window,
//! runs an idle phase and a busy phase, prints its tables, closes the window
//! and exits. With the defaults the run takes about 8 minutes.
//!
//! A driver thread pushes a "go" into a window inbox. Its handler runs on the
//! UI thread inside the frame's build: it changes the scene, and with it
//! what the scene paints (so the frame presents: see the phases below), and
//! sends the go to a consumer task parked on the runtime. Each
//! go is stamped three times: the push, the handler's send, and the
//! consumer's start. The arms rotate go by go, so drift hits all three
//! alike:
//! - **on**: the send's wake is held by the frame and made off it, inside
//!   the paced present's hold (F3) or after the present call;
//! - **off**: the deferral is switched off for the process
//!   (`kui_types::wake_defer::set_off`), so the send wakes at once, as K1's
//!   did;
//! - **direct**: deferral on, the send through an outbox made with
//!   `direct_wake`, which wakes at once.
//!
//! The phases, each started once the window has presented `SETTLE_FRAMES`
//! (5) frames of its own (idle: one per feed tick; busy: the feed's). The
//! settle frames are harmless, but they are not the fix for w-2's one
//! unpresented go (and w-3-2's). That was go 0. A go's frame presents only
//! when the go changes what the scene paints (`read::painted`: the scene
//! modulo 400), not just the scene's value: `Local::set` marks nothing on
//! an equal value, and the paint cutoff drops records equal to the stored
//! ones. The scene started at 0, go 0 wrote 0 again, and its build
//! presented nothing. The scene now starts at `read::SCENE_START`
//! (`u64::MAX`, which paints 15), so go 0 paints 0 over 15 and each later
//! go paints `seq % 400` over `(seq - 1) % 400`. A test walks every seq
//! under `MAX_GOS`. The phases:
//! - **idle**: one go every 250 ms, so each is the first frame after a rest;
//! - **busy**: a feed at 240 Hz keeps frames at the display's rate, with 8
//!   producer tasks sending flat out on the runtime's 4 workers, and a go
//!   every 50 ms.
//!
//! For each phase and arm it prints p50, p99 and max of push→send,
//! send→start and push→start, and of the send's own length on the UI
//! thread. For each go's frame it prints the stage split from the frame's
//! records: `ProduceStart`→`Published`, `Published`→`Acquired`,
//! `Acquired`→`Submitted` and `Submitted`→`PresentCalled` (the hold and the
//! present call). It prints how often F3 woke the go (its frame's hold had
//! room), and the margin from the present call's return to the frame's
//! target refresh, the lateness proxy: the frame records hold no planned
//! call, so a call F3 made late shows as a smaller margin than off's.
//!
//! The bars, registered before the first run (the manager's F-497 ruling):
//! - **Bar 2**: send→start at p99, on minus off, idle and busy, at most half
//!   a frame at 120 Hz (4.17 ms). Above it, the number goes to the manager
//!   before the merge.
//! - **Lateness**: the margin's p1 on go frames, on, at most 100 µs below
//!   off's, idle and busy. With 510 gos an arm in each phase (the defaults,
//!   registered before w-3) the p1 is the sixth smallest margin, five frames
//!   below it (w-2's 100 rested it on one frame), so the bar catches a
//!   systematic shift, not one or two slow frames; a rare call
//!   made late by a wake blocked in the hold is read from the minimum,
//!   printed on the same line (the manager's note on Fable's P-6).
//!
//! The run counts only when every go started, every go's frame presented,
//! the inbox never refused a go, and the counts match the arms: on, each
//! go's frame held one wake and made none directly; off, it held none and
//! made one directly; direct, neither. Nothing else woke a task directly on
//! the UI thread. And each phase settled: idle, each settle frame presented
//! within 1 s of its tick; busy, the feed presented `SETTLE_FRAMES` frames in
//! its 1 s. Every go's line says whether its handler ran inside a build
//! (`in_build`). A go counts as presented only when its handler ran inside
//! a build (`in_build=1`) and that frame made its present call. A go handled
//! outside a build (`in_build=0`: the window was covered, minimized or on
//! another Space, so its `frame` is an earlier frame's) stops the probe at
//! once with exit 2, naming the phase and the go; keep the screen clear and
//! run it again. The window's level and compositing are left as they are,
//! so what is read is what an app gets. A go whose frame did not present
//! also says what that frame's build said (`covered` when outside a build)
//! and the window's ingest-only steps from its push to its start, and is
//! left out of every spread; each phase prints its ingest-only steps.
//!
//! Environment: `WAKE_PROBE_IDLE_GOS` and `WAKE_PROBE_BUSY_GOS` (defaults
//! 1530 and 1530, each rounded down to a whole number of rotations), and
//! `WAKE_PROBE_OUT`, a file for one line per go.
//!
//! Exit status: 0 when both bars pass, 1 when one is above its bar, 2 when
//! the run does not count or the window did not open.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    probe::main()
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("wake_probe: macOS only");
    std::process::ExitCode::from(2)
}

/// Quantiles and the bars, shared with the tests.
mod read {
    /// The value at quantile `q` (0..=1) of sorted `values`; 0 when empty.
    pub fn at(sorted: &[i64], q: f64) -> i64 {
        if sorted.is_empty() {
            return 0;
        }
        let last = sorted.len() - 1;
        let i = ((last as f64) * q).round() as usize;
        sorted[i.min(last)]
    }

    /// Half a frame at 120 Hz, in ns: bar 2's bound.
    pub const BAR_2_NS: i64 = 4_166_667;
    /// The lateness bar: how far below off's the margin's p1 may read.
    pub const LATENESS_NS: i64 = 100_000;

    /// Bar 2: on's p99 send→start less off's, within the bound.
    pub const fn bar_2(on_p99: i64, off_p99: i64) -> bool {
        on_p99 - off_p99 <= BAR_2_NS
    }

    /// The lateness bar: on's margin p1 no more than the bound below off's.
    pub const fn lateness(on_p1: i64, off_p1: i64) -> bool {
        on_p1 >= off_p1 - LATENESS_NS
    }

    /// The most gos a run sends: every go's seq is under it.
    pub const MAX_GOS: usize = 4_096;

    /// The scene's starting value: what the go bar paints from before go 0.
    ///
    /// A go's frame presents only when the go changes what the scene
    /// paints ([`painted`]), not just the scene's value. `Local::set` marks
    /// nothing on an equal value, and the paint cutoff (kui-core's
    /// `cut_off`) drops a node's records when they equal the stored ones,
    /// so a build that paints the same bar presents nothing. A go writes
    /// its seq into the scene ([`scene_of`]). w-2 and w-3-2 started the
    /// scene at 0, so go 0 painted 0 over 0 and its frame did not present
    /// (F-497 w-3, Amendment G). `u64::MAX` paints 15: go 0 paints 0 over
    /// it, and each later go `seq % 400` over `(seq - 1) % 400`, which
    /// always differ. Any start that paints 0 (0, or a multiple of 400
    /// however large) repeats the fault. The tests walk every seq under
    /// [`MAX_GOS`].
    pub const SCENE_START: u64 = u64::MAX;

    /// The scene go `seq` writes.
    pub const fn scene_of(seq: u32) -> u64 {
        seq as u64
    }

    /// What a bar paints for `value`: its width past the bar's base, in
    /// px, under 400 (so exact as an `f32`). The go bar paints the scene,
    /// the feed's bar the tick.
    pub const fn painted(value: u64) -> u64 {
        value % 400
    }
}

#[cfg(target_os = "macos")]
mod probe {
    use std::fmt::Write as _;
    use std::process::ExitCode;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use block2_06::RcBlock;
    use kui_app::{FrameProbe, SetupCx, WindowCounts, WindowOptions, run};
    use kui_core::cells::{Changes, Local};
    use kui_core::inbox::{Inbox, InboxTx, Never, Tail, TryPushError};
    use kui_core::phase::{Body, PaintCx, Rd, StateId, Untracked, lane};
    use kui_frame::timings::{FrameStage, FrameTimings, stamp_ns, timing_epoch};
    use kui_records::Paint;
    use kui_tokio::outbox::{self, Queue, QueueRx};
    use kui_types::wake_defer;
    use kui_types::{Color, Size};
    use objc2_06::MainThreadMarker;
    use objc2_app_kit_03::{NSApplication, NSWindow};
    use objc2_foundation_03::NSOperationQueue;

    use super::read;

    /// The window's title, by which the probe finds its own window.
    const TITLE: &str = "kui: wake probe (drives itself)";

    const MS: Duration = Duration::from_millis(1);
    const S: Duration = Duration::from_secs(1);

    /// The most gos a run sends, and the frame ring's slots (a slot is
    /// written again only this many frames later). The judge reads every
    /// go's frame after both phases, so the ring holds the whole run: at
    /// 165 Hz its 65,536 frames are 6.6 minutes of continuous frames. A
    /// default run presents about 14,000: the idle phase one a go (1,530),
    /// the busy phase's 78 s at the display's rate (about 12,900 at 165 Hz).
    /// A wrapped slot reads as a go whose frame did not present, so the run
    /// does not count.
    const MAX_GOS: usize = read::MAX_GOS;
    const SLOTS: usize = 1 << 16;
    /// The gap between two gos, idle and busy.
    const IDLE_GAP: Duration = Duration::from_millis(250);
    const BUSY_GAP: Duration = Duration::from_millis(50);
    /// The busy feed's rate, and its producers.
    const FEED_PERIOD: Duration = Duration::from_nanos(4_166_667);
    const PRODUCERS: usize = 8;
    const WORKERS: usize = 4;
    /// How long a go has to start before it counts as lost.
    const START_TIMEOUT: Duration = Duration::from_secs(1);
    /// The frames the window presents before each phase's first go. They
    /// are harmless, and they are not the fix for w-2's unpresented go: that
    /// was go 0 painting what the scene's starting value painted (see
    /// [`read::SCENE_START`]).
    const SETTLE_FRAMES: u64 = 5;
    /// The gos an arm registered before w-3 for each phase (the manager's
    /// ruling on the lateness bar: its p1 rests on at least five frames).
    /// A run asked for fewer prints a warning before it starts.
    const REGISTERED_ARM: usize = 510;

    /// The exit statuses.
    const PASS: u8 = 0;
    const FAIL: u8 = 1;
    const INVALID: u8 = 2;

    /// The arms, in their rotation.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    enum Arm {
        #[default]
        On,
        Off,
        Direct,
    }

    const ARMS: [Arm; 3] = [Arm::On, Arm::Off, Arm::Direct];

    impl Arm {
        const fn name(self) -> &'static str {
            match self {
                Self::On => "on",
                Self::Off => "off",
                Self::Direct => "direct",
            }
        }
    }

    /// One go: its index into the stamps, and its arm.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    struct Go {
        seq: u32,
        arm: Arm,
    }

    fn atomics(n: usize) -> Box<[AtomicU64]> {
        (0..n).map(|_| AtomicU64::new(0)).collect()
    }

    /// The UI thread's held-wake counts at one moment, as three words.
    #[derive(Default)]
    struct Held {
        deferred: AtomicU64,
        in_hold: AtomicU64,
        direct: AtomicU64,
    }

    impl Held {
        fn note(&self) {
            let counts = wake_defer::counts();
            self.deferred.store(counts.deferred, Ordering::Relaxed);
            self.in_hold
                .store(counts.flushed_in_hold, Ordering::Relaxed);
            self.direct.store(counts.direct_on_ui, Ordering::Relaxed);
        }
    }

    /// What the driver, the UI thread and the consumers stamped, by go and
    /// by frame. Atomics only: the UI thread allocates nothing per go.
    struct Stamps {
        pushed: Box<[AtomicU64]>,
        sent: Box<[AtomicU64]>,
        /// The send's own length on the UI thread.
        send_ns: Box<[AtomicU64]>,
        started: Box<[AtomicU64]>,
        /// The frame whose build handled the go.
        frame_of: Box<[AtomicU64]>,
        /// By go: 1 when its handler ran inside a build (between the
        /// probe's `before` and `after`), 0 when outside one (an ingest
        /// while covered, say), so `frame_of` names an earlier frame.
        in_build: Box<[AtomicU64]>,
        /// By go: the window's ingest-only steps at its push and once it
        /// started, read for a go whose frame did not present. (w-2's and
        /// w-3-2's go 0 was neither skipped nor ingested: it was handled in
        /// a build, `in_build=1`, that painted what was already stored, so
        /// the build said `nothing`; see [`read::SCENE_START`].)
        /// The count is published at the end of its step, so an off or
        /// direct go (woken inside the step) can read one low at its start:
        /// `in_build` is the signal, and the next go's push count the
        /// settled one.
        ingests_pushed: Box<[AtomicU64]>,
        ingests_started: Box<[AtomicU64]>,
        /// The frame building now (the probe's `before`), and the counts
        /// at its start.
        building: AtomicU64,
        /// Whether a build is running now: set by `before`, cleared by
        /// `after`.
        in_build_now: AtomicBool,
        at_build: Held,
        /// By frame slot: what the probe's `after` saw, `frame_id << 1`
        /// with the low bit set when the build said the frame presents.
        built: Box<[AtomicU64]>,
        /// By frame slot: the frame id (written last), its stage stamps,
        /// its target, and what its frame did with held wakes.
        frame_id: Box<[AtomicU64]>,
        stages: Box<[AtomicU64]>,
        target: Box<[AtomicU64]>,
        deferred: Box<[AtomicU64]>,
        in_hold: Box<[AtomicU64]>,
        direct: Box<[AtomicU64]>,
        /// The UI thread's counts as of its last presented frame.
        last: Held,
        overflowed: AtomicU64,
    }

    /// The stages the split reads, in order.
    const STAGES: [FrameStage; 5] = [
        FrameStage::ProduceStart,
        FrameStage::Published,
        FrameStage::Acquired,
        FrameStage::Submitted,
        FrameStage::PresentCalled,
    ];

    impl Stamps {
        fn new() -> Self {
            Self {
                pushed: atomics(MAX_GOS),
                sent: atomics(MAX_GOS),
                send_ns: atomics(MAX_GOS),
                started: atomics(MAX_GOS),
                frame_of: atomics(MAX_GOS),
                in_build: atomics(MAX_GOS),
                ingests_pushed: atomics(MAX_GOS),
                ingests_started: atomics(MAX_GOS),
                building: AtomicU64::new(0),
                in_build_now: AtomicBool::new(false),
                at_build: Held::default(),
                built: atomics(SLOTS),
                frame_id: atomics(SLOTS),
                stages: atomics(SLOTS * STAGES.len()),
                target: atomics(SLOTS),
                deferred: atomics(SLOTS),
                in_hold: atomics(SLOTS),
                direct: atomics(SLOTS),
                last: Held::default(),
                overflowed: AtomicU64::new(0),
            }
        }

        /// The probe's `before`: frame `frame_id` starts its build.
        fn building(&self, frame_id: u64) {
            self.at_build.note();
            self.building.store(frame_id, Ordering::Relaxed);
            self.in_build_now.store(true, Ordering::Relaxed);
        }

        /// The probe's `after`: frame `frame_id`'s build is done, and says
        /// whether the frame presents.
        fn built(&self, frame_id: u64, present: bool) {
            self.in_build_now.store(false, Ordering::Relaxed);
            self.built[slot(frame_id)].store(frame_id << 1 | u64::from(present), Ordering::Relaxed);
        }

        /// The probe's `timings`: frame `record` made its present call.
        fn presented(&self, record: &FrameTimings) {
            let counts = wake_defer::counts();
            let slot = slot(record.frame_id);
            for (i, stage) in STAGES.iter().enumerate() {
                self.stages[slot * STAGES.len() + i]
                    .store(record.stamp(*stage).unwrap_or(0), Ordering::Relaxed);
            }
            self.target[slot].store(record.link_target, Ordering::Relaxed);
            if self.building.load(Ordering::Relaxed) == record.frame_id {
                let at = &self.at_build;
                let since = |now: u64, then: &AtomicU64| now - then.load(Ordering::Relaxed);
                self.deferred[slot].store(since(counts.deferred, &at.deferred), Ordering::Relaxed);
                self.in_hold[slot].store(
                    since(counts.flushed_in_hold, &at.in_hold),
                    Ordering::Relaxed,
                );
                self.direct[slot].store(since(counts.direct_on_ui, &at.direct), Ordering::Relaxed);
            } else {
                // Built in an earlier iteration: its counts are not its own.
                self.deferred[slot].store(u64::MAX, Ordering::Relaxed);
            }
            self.last.note();
            self.overflowed.store(counts.overflowed, Ordering::Relaxed);
            // Release: a reader that sees the id sees the slot.
            self.frame_id[slot].store(record.frame_id, Ordering::Release);
        }
    }

    const fn slot(frame_id: u64) -> usize {
        (frame_id % SLOTS as u64) as usize
    }

    fn now_ns() -> u64 {
        stamp_ns(Instant::now())
    }

    kui_core::state! {
        struct Probe {
            /// The scene (the last go's seq, [`read::SCENE_START`] before
            /// go 0) and the feed's tick. Each change paints the view again;
            /// its frame presents only when what it paints changes.
            scene: Local<u64>,
            tick: Local<u64>,
            held: Untracked<Queue<Go>>,
            direct: Untracked<Queue<Go>>,
            stamps: Untracked<Arc<Stamps>>,
        }
    }

    /// The go's handler, on the UI thread in the frame's build: change the
    /// scene to the go's seq, then send the go to its consumer. The frame
    /// presents only when the go changes what the scene paints
    /// ([`read::painted`]), not just its value. The scene starts at
    /// [`read::SCENE_START`], which paints 15, so go 0 paints 0 over it and
    /// every later go `seq % 400` over `(seq - 1) % 400`: each go's frame
    /// presents, go 0 included.
    fn on_go(probe: &mut Probe, marks: &mut kui_core::phase::Marks, go: &mut Go) {
        probe.scene.set(marks, read::scene_of(go.seq));
        let stamps: &Stamps = probe.stamps.get_mut();
        let i = go.seq as usize;
        stamps.frame_of[i].store(stamps.building.load(Ordering::Relaxed), Ordering::Relaxed);
        stamps.in_build[i].store(
            u64::from(stamps.in_build_now.load(Ordering::Relaxed)),
            Ordering::Relaxed,
        );
        let queue = if go.arm == Arm::Direct {
            probe.direct.get_mut()
        } else {
            probe.held.get_mut()
        };
        let start = Instant::now();
        stamps.sent[i].store(stamp_ns(start), Ordering::Relaxed);
        let sent = queue.try_send(*go);
        let took = start.elapsed();
        stamps.send_ns[i].store(
            u64::try_from(took.as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        debug_assert!(sent.is_ok(), "the go's queue has room");
    }

    fn on_tick(probe: &mut Probe, marks: &mut kui_core::phase::Marks, tick: &mut u64) {
        probe.tick.set(marks, *tick);
    }

    /// The scene: a bar whose width follows the last go and one that
    /// follows the feed, each [`read::painted`] from its value.
    struct View {
        st: StateId<Probe>,
    }

    impl Body for View {
        fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            let state = rd.state(self.st);
            let scene = *rd.local(&state.scene);
            let tick = *rd.local(&state.tick);
            let (go, feed) = (read::painted(scene) as f32, read::painted(tick) as f32);
            cx.fill_rect(
                [20.0, 40.0, 40.0 + go, 80.0],
                Paint::Literal(Color::rgb(90, 200, 120)),
            );
            cx.fill_rect(
                [20.0, 120.0, 40.0 + feed, 160.0],
                Paint::Literal(Color::rgb(230, 150, 70)),
            );
        }
    }

    /// The consumer: stamp each go's start.
    async fn consume(mut rx: QueueRx<Go>, stamps: Arc<Stamps>) {
        while let Some(go) = rx.recv().await {
            stamps.started[go.seq as usize].store(now_ns(), Ordering::Release);
        }
    }

    /// Run `work` on the probe's window, on the main thread, soon.
    fn on_main(work: fn(&NSWindow)) {
        let block = RcBlock::new(move || {
            let Some(mtm) = MainThreadMarker::new() else {
                return;
            };
            for window in NSApplication::sharedApplication(mtm).windows().iter() {
                if window.title().to_string() == TITLE {
                    work(&window);
                }
            }
        });
        // SAFETY: the block holds only a fn pointer, which is `Send`.
        unsafe { NSOperationQueue::mainQueue().addOperationWithBlock(&block) };
    }

    /// The gos a phase sends: the variable's value, or `default`, rounded
    /// down to whole rotations, at least one.
    fn gos(variable: &str, default: usize) -> usize {
        let asked = std::env::var(variable)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default);
        (asked / ARMS.len()).max(1) * ARMS.len()
    }

    /// A phase's gos: their range in the stamps.
    #[derive(Clone, Copy, Debug)]
    struct Phase {
        name: &'static str,
        from: usize,
        to: usize,
    }

    /// The feed and the run's judge, on a thread of its own.
    struct Driver {
        counts: Arc<WindowCounts>,
        stamps: Arc<Stamps>,
        status: Arc<AtomicU8>,
        gos: InboxTx<Go, Never>,
        feed: InboxTx<u64, Tail<u64>>,
        runtime: tokio::runtime::Handle,
        next: usize,
        refused: u64,
        lost: u64,
        /// The feed's value for the settle frames' ticks.
        settle_ticks: u64,
    }

    impl Driver {
        fn run(mut self) -> ! {
            let (idle_gos, busy_gos) = (
                gos("WAKE_PROBE_IDLE_GOS", 1_530),
                gos("WAKE_PROBE_BUSY_GOS", 1_530),
            );
            println!(
                "wake_probe: bars registered before the run: bar 2, send->start p99 on minus \
                 off at most {:.2} ms, idle and busy; lateness, the margin's p1 on at most \
                 {} us below off's; {SETTLE_FRAMES} frames presented before each phase",
                ms(read::BAR_2_NS),
                read::LATENESS_NS / 1_000
            );
            for (phase, n) in [("idle", idle_gos), ("busy", busy_gos)] {
                let arm = n / ARMS.len();
                let p1 = ((arm.saturating_sub(1) as f64) * 0.01).round() as usize;
                println!(
                    "wake_probe sample {phase}: {n} gos, {arm} an arm; the margin's p1 is the \
                     smallest but {p1}"
                );
                if arm < REGISTERED_ARM {
                    println!(
                        "WARNING: {phase}: {arm} gos an arm, under the {REGISTERED_ARM} \
                         registered before w-3"
                    );
                }
            }
            let opened = Instant::now();
            while self.counts.frames() == 0 {
                if opened.elapsed() > 10 * S {
                    println!("INVALID: the window presented no frame in 10 s");
                    self.close(INVALID);
                }
                thread::sleep(MS);
            }
            thread::sleep(S);
            self.settle();
            let idle = self.phase("idle", idle_gos, IDLE_GAP);
            let busy = self.busy(busy_gos);
            wake_defer::set_off(false);
            let status = self.judge(&[idle, busy]);
            self.close(status)
        }

        /// Present [`SETTLE_FRAMES`] frames before the idle phase's first go,
        /// each from a feed tick, so the phase starts only once the window
        /// has presented a few frames of its own (the busy phase's come from
        /// its feed). They change `tick`, not `scene`: they are harmless, but
        /// they were never the fix for w-2's unpresented go 0 (see
        /// [`read::SCENE_START`]). A settle frame is any present after the
        /// tick, not provably the tick's own.
        fn settle(&mut self) {
            for _ in 0..SETTLE_FRAMES {
                let frames = self.counts.frames();
                self.settle_ticks += 1;
                let _ = self.feed.try_push(self.settle_ticks);
                let asked = Instant::now();
                while self.counts.frames() == frames {
                    if asked.elapsed() > S {
                        println!("INVALID: idle: a settle frame did not present in 1 s");
                        self.close(INVALID);
                    }
                    thread::sleep(Duration::from_micros(200));
                }
                thread::sleep(20 * MS);
            }
        }

        /// The busy phase: the feed and the producers, then the gos.
        fn busy(&mut self, gos: usize) -> Phase {
            let stop = Arc::new(AtomicBool::new(false));
            let changes = Changes::new(64, || {});
            let (_load, load_tx) = Inbox::new(
                &changes,
                64,
                Tail(|tail: &mut u64, new: &mut u64| {
                    *tail = *new;
                    true
                }),
            );
            let producers: Vec<_> = (0..PRODUCERS)
                .map(|_| {
                    let mut sender = kui_tokio::Sender::new(load_tx.clone());
                    let stop = Arc::clone(&stop);
                    self.runtime.spawn(async move {
                        let mut n = 0_u64;
                        while !stop.load(Ordering::Relaxed) {
                            n += 1;
                            let _ = sender.send(n).await;
                        }
                    })
                })
                .collect();
            let feed = {
                let feed = self.feed.clone();
                let stop = Arc::clone(&stop);
                thread::Builder::new()
                    .name("wake-probe-feed".to_owned())
                    .spawn(move || {
                        let mut at = Instant::now();
                        let mut tick = 0_u64;
                        while !stop.load(Ordering::Relaxed) {
                            tick += 1;
                            let _ = feed.try_push(tick);
                            at += FEED_PERIOD;
                            sleep_until(at);
                        }
                    })
                    .expect("the feed thread")
            };
            let fed_from = self.counts.frames();
            thread::sleep(S);
            // The feed presents frames of its own: the phase starts once
            // it has presented the settle frames since the feed began.
            let settled = self.counts.frames() - fed_from;
            if settled < SETTLE_FRAMES {
                println!("INVALID: busy: the feed presented {settled} frames in 1 s");
                self.close(INVALID);
            }
            let phase = self.phase("busy", gos, BUSY_GAP);
            stop.store(true, Ordering::Relaxed);
            let _ = feed.join();
            for producer in producers {
                let _ = self.runtime.block_on(producer);
            }
            phase
        }

        /// `gos` gos, `gap` apart, the arms in rotation; each waits for its
        /// start (or its timeout) before the next.
        fn phase(&mut self, name: &'static str, gos: usize, gap: Duration) -> Phase {
            let from = self.next;
            let gos = gos.min(MAX_GOS - from);
            let ingests = self.counts.ingests();
            let mut at = Instant::now() + gap;
            for k in 0..gos {
                let arm = ARMS[k % ARMS.len()];
                // Set a gap before the go: a scope open now keeps holding.
                wake_defer::set_off(arm == Arm::Off);
                sleep_until(at);
                at += gap;
                let i = self.next;
                self.next += 1;
                let go = Go {
                    seq: u32::try_from(i).expect("under MAX_GOS"),
                    arm,
                };
                self.stamps.ingests_pushed[i].store(self.counts.ingests(), Ordering::Relaxed);
                self.stamps.pushed[i].store(now_ns(), Ordering::Relaxed);
                match self.gos.try_push(go) {
                    Ok(()) => {}
                    Err(TryPushError::Full(_)) => {
                        self.refused += 1;
                        continue;
                    }
                    Err(TryPushError::Closed(_)) => {
                        println!("INVALID: the window closed");
                        self.close(INVALID);
                    }
                }
                let pushed = Instant::now();
                while self.stamps.started[i].load(Ordering::Acquire) == 0 {
                    if pushed.elapsed() > START_TIMEOUT {
                        self.lost += 1;
                        break;
                    }
                    thread::sleep(Duration::from_micros(200));
                }
                self.stamps.ingests_started[i].store(self.counts.ingests(), Ordering::Relaxed);
                // A go handled outside a build: the window was covered,
                // minimized or on another Space. The run cannot count, so
                // stop now rather than after the whole run. (The start's
                // acquire sees the handler's `in_build`: the handler's send
                // published after it.)
                if self.stamps.started[i].load(Ordering::Acquire) != 0
                    && self.stamps.in_build[i].load(Ordering::Relaxed) == 0
                {
                    // The ingest counts as the go's line in the go file
                    // has them (at the push and at the start), and the
                    // phase's ingest-only steps so far, as its summary
                    // line would have printed them.
                    println!(
                        "INVALID: {name}: go {i} (go {k} of the phase) was handled outside a \
                         build (in_build=0, ingests={}..{}; {} ingest-only steps in the phase so \
                         far): the window was covered; keep the screen clear and run again",
                        self.stamps.ingests_pushed[i].load(Ordering::Relaxed),
                        self.stamps.ingests_started[i].load(Ordering::Relaxed),
                        self.counts.ingests() - ingests
                    );
                    self.close(INVALID);
                }
            }
            println!(
                "phase {name}: {gos} gos sent; {} ingest-only steps",
                self.counts.ingests() - ingests
            );
            Phase {
                name,
                from,
                to: self.next,
            }
        }

        /// The tables, the bars, and whether the run counts.
        fn judge(&self, phases: &[Phase]) -> u8 {
            let mut valid = self.refused == 0 && self.lost == 0;
            if !valid {
                println!(
                    "INVALID: {} gos refused by the inbox, {} never started",
                    self.refused, self.lost
                );
            }
            let mut passed = true;
            let mut out = String::new();
            let mut expected_direct = 0_u64;
            for phase in phases {
                let rows: Vec<_> = ARMS
                    .iter()
                    .map(|&arm| self.rows(phase, arm, &mut out))
                    .collect();
                for row in &rows {
                    row.print(phase.name);
                    valid &= row.counts_match();
                    if row.arm == Arm::Off {
                        expected_direct += row.n as u64;
                    }
                }
                let (on, off) = (&rows[0], &rows[1]);
                let bar_2 = read::bar_2(on.send_start.p99, off.send_start.p99);
                let lateness = read::lateness(on.margin_p1, off.margin_p1);
                println!(
                    "wake_probe bar 2 {}: send->start p99 on {:.3} ms, off {:.3} ms, on minus \
                     off {:.3} ms (at most {:.2} ms): {}",
                    phase.name,
                    ms(on.send_start.p99),
                    ms(off.send_start.p99),
                    ms(on.send_start.p99 - off.send_start.p99),
                    ms(read::BAR_2_NS),
                    if bar_2 {
                        "PASS"
                    } else {
                        "ABOVE: to the manager"
                    }
                );
                println!(
                    "wake_probe lateness {}: margin p1 on {:.3} ms, off {:.3} ms (on at most \
                     {} us below; min on {:.3} ms, off {:.3} ms, read not judged): {}",
                    phase.name,
                    ms(on.margin_p1),
                    ms(off.margin_p1),
                    read::LATENESS_NS / 1_000,
                    ms(on.margin_min),
                    ms(off.margin_min),
                    if lateness { "PASS" } else { "FAIL" }
                );
                passed &= bar_2 && lateness;
            }
            let direct = self.stamps.last.direct.load(Ordering::Relaxed);
            let overflowed = self.stamps.overflowed.load(Ordering::Relaxed);
            println!(
                "wake_probe counts: direct wakes on the UI thread {direct} (the off gos: \
                 {expected_direct}), overflowed {overflowed}"
            );
            if direct != expected_direct || overflowed != 0 {
                println!("INVALID: a wake was made directly on the UI thread outside an off go");
                valid = false;
            }
            if let Ok(path) = std::env::var("WAKE_PROBE_OUT") {
                match std::fs::write(&path, out) {
                    Ok(()) => println!("wake_probe: one line per go in {path}"),
                    Err(error) => println!("wake_probe: no go file ({error})"),
                }
            }
            if !valid {
                println!("result: the run does not count");
                INVALID
            } else if passed {
                println!("result: PASS");
                PASS
            } else {
                println!("result: FAIL");
                FAIL
            }
        }

        /// One arm's rows over `phase`, each go's line appended to `out`.
        fn rows(&self, phase: &Phase, arm: Arm, out: &mut String) -> Rows {
            let s = &self.stamps;
            let get = |v: &[AtomicU64], i: usize| v[i].load(Ordering::Acquire);
            let mut rows = Rows {
                arm,
                ..Rows::default()
            };
            let (mut push_send, mut send_start, mut push_start, mut send_ns) =
                (Vec::new(), Vec::new(), Vec::new(), Vec::new());
            let mut spans: [Vec<i64>; 4] = Default::default();
            let mut margins = Vec::new();
            for i in phase.from..phase.to {
                if ARMS[(i - phase.from) % ARMS.len()] != arm {
                    continue;
                }
                rows.n += 1;
                let (pushed, sent, started) =
                    (get(&s.pushed, i), get(&s.sent, i), get(&s.started, i));
                if started == 0 || sent == 0 {
                    continue;
                }
                rows.started += 1;
                let signed = |to: u64, from: u64| to.cast_signed() - from.cast_signed();
                let frame = get(&s.frame_of, i);
                let in_build = get(&s.in_build, i);
                let slot = slot(frame);
                let _ = write!(
                    out,
                    "{} {} {i} pushed={pushed} sent={sent} started={started} send_ns={} \
                     frame={frame} in_build={in_build}",
                    phase.name,
                    arm.name(),
                    get(&s.send_ns, i),
                );
                // Presented only when its handler ran inside a build and
                // that build's frame made its present call. A go handled
                // outside a build (in_build=0: an ingest, or an event
                // while the window was covered) carries the last built
                // frame's id, whose stages and counts are not its own. A
                // go that did not present is left out of every spread.
                if frame == 0 || in_build != 1 || get(&s.frame_id, slot) != frame {
                    // Why: outside a build, `covered`; inside one, `nothing`
                    // is a clean build, and `presents` with no present call
                    // a failed acquire or present.
                    let built = get(&s.built, slot);
                    let said = if in_build != 1 {
                        "covered"
                    } else if built >> 1 != frame {
                        "unknown"
                    } else if built & 1 == 1 {
                        "presents"
                    } else {
                        "nothing"
                    };
                    let _ = writeln!(
                        out,
                        " presented=false build_said={said} ingests={}..{}",
                        get(&s.ingests_pushed, i),
                        get(&s.ingests_started, i)
                    );
                    continue;
                }
                rows.presented += 1;
                push_send.push(signed(sent, pushed));
                send_start.push(signed(started, sent));
                push_start.push(signed(started, pushed));
                send_ns.push(get(&s.send_ns, i).cast_signed());
                let stage = |k: usize| get(&s.stages, slot * STAGES.len() + k);
                for (k, span) in spans.iter_mut().enumerate() {
                    span.push(signed(stage(k + 1), stage(k)));
                }
                let called = stage(STAGES.len() - 1);
                let target = get(&s.target, slot);
                if target > 0 {
                    margins.push(signed(target, called));
                }
                let (deferred, in_hold, direct) = (
                    get(&s.deferred, slot),
                    get(&s.in_hold, slot),
                    get(&s.direct, slot),
                );
                rows.deferred += u64::from(deferred == 1);
                rows.direct += u64::from(direct == 1);
                rows.clean += u64::from(deferred == 0 && direct == 0);
                rows.in_hold += u64::from(in_hold >= 1);
                let _ = writeln!(
                    out,
                    " presented=true stages={},{},{},{},{} target={target} deferred={deferred} \
                     in_hold={in_hold} direct={direct}",
                    stage(0),
                    stage(1),
                    stage(2),
                    stage(3),
                    stage(4)
                );
            }
            rows.push_send = Spread::of(&mut push_send);
            rows.send_start = Spread::of(&mut send_start);
            rows.push_start = Spread::of(&mut push_start);
            rows.send_ns = Spread::of(&mut send_ns);
            rows.spans = spans.map(|mut span| Spread::of(&mut span));
            margins.sort_unstable();
            rows.margin_p50 = read::at(&margins, 0.5);
            rows.margin_p1 = read::at(&margins, 0.01);
            rows.margin_min = margins.first().copied().unwrap_or(0);
            rows
        }

        /// Store `status`, then close the window: `run` returns, and the
        /// process exits with it. A window still open 15 s later exits the
        /// process from here.
        fn close(&self, status: u8) -> ! {
            self.status.store(status, Ordering::Relaxed);
            on_main(|window| window.performClose(None));
            thread::sleep(15 * S);
            eprintln!("wake_probe: the window did not close; exiting");
            std::process::exit(i32::from(status));
        }
    }

    /// Sleep until `at`: half of what is left while more than 2 ms is
    /// (macOS may stretch a timed sleep by up to half its length).
    fn sleep_until(at: Instant) {
        while let Some(left) = at.checked_duration_since(Instant::now()) {
            if left > 2 * MS {
                thread::sleep(left / 2);
            } else {
                thread::sleep(left);
                break;
            }
        }
    }

    fn ms(ns: i64) -> f64 {
        ns as f64 / 1e6
    }

    /// p50, p99 and the max of a sample, in ns.
    #[derive(Clone, Copy, Debug, Default)]
    struct Spread {
        p50: i64,
        p99: i64,
        max: i64,
    }

    impl Spread {
        fn of(values: &mut [i64]) -> Self {
            values.sort_unstable();
            Self {
                p50: read::at(values, 0.5),
                p99: read::at(values, 0.99),
                max: values.last().copied().unwrap_or(0),
            }
        }
    }

    impl std::fmt::Display for Spread {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(
                f,
                "p50 {:.3} p99 {:.3} max {:.3} ms",
                ms(self.p50),
                ms(self.p99),
                ms(self.max)
            )
        }
    }

    /// One arm's rows in one phase.
    #[derive(Debug, Default)]
    struct Rows {
        arm: Arm,
        n: usize,
        started: usize,
        presented: usize,
        /// Go frames that held one wake, made one directly, or neither.
        deferred: u64,
        direct: u64,
        clean: u64,
        /// Go frames whose hold woke it (F3).
        in_hold: u64,
        push_send: Spread,
        send_start: Spread,
        push_start: Spread,
        send_ns: Spread,
        /// The stage split: `ProduceStart`→`Published`,
        /// `Published`→`Acquired`, `Acquired`→`Submitted`,
        /// `Submitted`→`PresentCalled`.
        spans: [Spread; 4],
        margin_p50: i64,
        margin_p1: i64,
        margin_min: i64,
    }

    impl Rows {
        /// Every go started and presented, and its frame's counts match
        /// its arm.
        fn counts_match(&self) -> bool {
            let n = self.n as u64;
            let counts = match self.arm {
                Arm::On => self.deferred == n,
                Arm::Off => self.direct == n,
                Arm::Direct => self.clean == n,
            };
            self.started == self.n && self.presented == self.n && counts
        }

        fn print(&self, phase: &str) {
            let at = format!("wake_probe {phase} {}", self.arm.name());
            println!(
                "{at}: {} gos, {} started, {} presented; frames that held one wake {}, made \
                 one directly {}, neither {}; F3 woke {} of {}",
                self.n,
                self.started,
                self.presented,
                self.deferred,
                self.direct,
                self.clean,
                self.in_hold,
                self.presented
            );
            println!("{at} push->send: {}", self.push_send);
            println!("{at} send->start: {}", self.send_start);
            println!("{at} push->start: {}", self.push_start);
            println!("{at} the send on the UI thread: {}", self.send_ns);
            let names = [
                "ProduceStart->Published",
                "Published->Acquired",
                "Acquired->Submitted",
                "Submitted->PresentCalled",
            ];
            for (name, span) in names.iter().zip(&self.spans) {
                println!("{at} {name}: {span}");
            }
            println!(
                "{at} margin, the call's return to the target: p50 {:.3} p1 {:.3} min {:.3} ms",
                ms(self.margin_p50),
                ms(self.margin_p1),
                ms(self.margin_min)
            );
            if !self.counts_match() {
                println!("INVALID: {at}: the counts do not match the arm");
            }
        }
    }

    pub fn main() -> ExitCode {
        // The stamps count from the timing epoch: take it first.
        timing_epoch();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(WORKERS)
            .on_thread_start(kui_tokio::worker_start)
            .enable_all()
            .build()
            .expect("a runtime");
        let handle = runtime.handle().clone();
        let stamps = Arc::new(Stamps::new());
        let status = Arc::new(AtomicU8::new(INVALID));
        let options = WindowOptions {
            title: TITLE.to_owned(),
            size: Size::new(480.0, 200.0),
            background: Color::rgb(24, 24, 28),
            ..WindowOptions::default()
        };
        let driver_status = Arc::clone(&status);
        let opened = run(options, move |cx: &mut SetupCx<'_>| {
            let (go_inbox, gos) = Inbox::new(cx.changes(), 8, Never);
            let (feed_inbox, feed) = Inbox::new(
                cx.changes(),
                8,
                Tail(|tail: &mut u64, new: &mut u64| {
                    *tail = *new;
                    true
                }),
            );
            let (held, held_rx) = outbox::queue::<Go>(64);
            let (direct, direct_rx) = outbox::queue::<Go>(64);
            handle.spawn(consume(held_rx, Arc::clone(&stamps)));
            handle.spawn(consume(direct_rx, Arc::clone(&stamps)));
            let (before, after, presented) = (
                Arc::clone(&stamps),
                Arc::clone(&stamps),
                Arc::clone(&stamps),
            );
            cx.set_frame_probe(FrameProbe {
                before: Box::new(move |_lease, frame_id, _target_ns, _sample_ns, _visits| {
                    before.building(frame_id);
                }),
                after: Box::new(move |frame_id, _visits, present| {
                    after.built(frame_id, present);
                }),
                presented: None,
                timings: Some(Box::new(move |record: &FrameTimings| {
                    presented.presented(record);
                })),
                paced: None,
            });
            let counts = cx.counts();
            let state_stamps = Arc::clone(&stamps);
            let st = cx.insert_state(|cx| Probe {
                scene: cx.local(read::SCENE_START),
                tick: cx.local(0),
                held: Untracked::new(held),
                direct: Untracked::new(direct.direct_wake()),
                stamps: Untracked::new(state_stamps),
            });
            cx.own_inbox(go_inbox, st, on_go);
            cx.own_inbox(feed_inbox, st, on_tick);
            let driver = Driver {
                counts,
                stamps,
                status: driver_status,
                gos,
                feed,
                runtime: handle,
                next: 0,
                refused: 0,
                lost: 0,
                settle_ticks: 0,
            };
            thread::Builder::new()
                .name("wake-probe".to_owned())
                .spawn(move || driver.run())
                .expect("the driver thread");
            View { st }
        });
        drop(runtime);
        if let Err(error) = opened {
            eprintln!("wake_probe: {error}");
            return ExitCode::from(INVALID);
        }
        ExitCode::from(status.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use super::read;

    #[test]
    fn a_quantile_reads_the_sorted_values() {
        let values: Vec<i64> = (1..=100).collect();
        assert_eq!(read::at(&values, 0.5), 51);
        assert_eq!(read::at(&values, 0.99), 99);
        assert_eq!(read::at(&values, 1.0), 100);
        assert_eq!(read::at(&values, 0.0), 1);
        assert_eq!(read::at(&[], 0.5), 0);
    }

    #[test]
    fn bar_2_holds_on_minus_off_to_half_a_frame() {
        assert!(read::bar_2(5_000_000, 1_000_000));
        assert!(read::bar_2(read::BAR_2_NS, 0));
        assert!(!read::bar_2(read::BAR_2_NS + 1, 0));
    }

    #[test]
    fn the_lateness_bar_allows_100_us_less_margin() {
        assert!(read::lateness(1_000_000, 1_050_000));
        assert!(read::lateness(900_000, 1_000_000));
        assert!(!read::lateness(899_999, 1_000_000));
    }

    /// The first go whose painted value equals the one before it, with the
    /// scene started at `start` (whose painted value comes before go 0's),
    /// over every seq a run can send; `None` when every go changes it.
    fn first_go_painting_the_same(start: u64) -> Option<usize> {
        let mut before = read::painted(start);
        for seq in 0..read::MAX_GOS {
            let now = read::painted(read::scene_of(u32::try_from(seq).expect("a u32 seq")));
            if now == before {
                return Some(seq);
            }
            before = now;
        }
        None
    }

    /// A go's frame presents only when the go changes what the scene
    /// paints, `scene % 400`, not just the scene's value: `Local::set`
    /// marks nothing on an equal value, and the paint cutoff drops records
    /// equal to the stored ones. So from the start value on, every go
    /// under `MAX_GOS`, go 0 included, must paint a value other than the
    /// one before it (F-497 w-3, Amendment G.6). The start is also above
    /// every seq, so no go writes it.
    #[test]
    fn every_go_changes_what_the_scene_paints() {
        assert_eq!(read::painted(read::SCENE_START), 15);
        assert_eq!(first_go_painting_the_same(read::SCENE_START), None);
        assert!(read::SCENE_START > read::scene_of(u32::MAX));
    }

    /// The walk has teeth: a start that paints 0, as go 0 does, fails at
    /// go 0, however far above every seq it is.
    #[test]
    fn a_start_that_paints_like_go_0_fails_at_go_0() {
        for start in [0, 400 << 32, u64::MAX - 15] {
            assert_eq!(first_go_painting_the_same(start), Some(0), "start {start}");
        }
    }
}
