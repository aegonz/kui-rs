//! A covered window keeps ingesting (F-273, ADR-054 D7): the P2 prototype's
//! occluded-feed bar replayed on a scripted clock, through kui-host's window
//! loop and a kui-core window.
//!
//! The feed is P2's (`proto-p2`, `a2::feed_script`): samples at 20 a second
//! across two charts, bursts of 400 a second for 1 s every 10 s and a spike
//! of 2,000 a second for 100 ms at 35 s, into one inbox of 128 whose merge
//! folds a sample into the waiting sample of its bar; and a snapshot of each
//! chart at 4 Hz into a latest map. The UI thread never stalls here (P2
//! stalled it for 200 ms around the spike): the clock is the test's, and the
//! loop runs whenever its thread would wake.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_app::{CoreWindow, Viewport};
use kui_core::cells::{Latest, Local};
use kui_core::inbox::{Inbox, InboxTx, Tail, TryPushError};
use kui_core::latest_map::{LatestMap, LatestMapTx};
use kui_core::node::{
    LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve, SegmentSpec,
};
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, Config, PAINT, PaintCx, Rd, StateId};
use kui_core::slots::At;
use kui_frame::COVERED_INGEST_PERIOD;
use kui_host::app::wake::{WakeReason, WakeSlot};
use kui_host::event::WindowEvent;
#[cfg(feature = "metrics")]
use kui_host::input::{EventTimestamp, InputEvent};
use kui_records::KindId;
use kui_types::Color;

const S: Duration = Duration::from_secs(1);
const MS: Duration = Duration::from_millis(1);

/// P2's inbox capacity.
const CAPACITY: usize = 128;

/// A press held this long under a `GESTURES` node is a long press.
const LONG_PRESS: Duration = Duration::from_millis(500);

const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// One sample, or the samples of one bar merged at the inbox's tail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Sample {
    chart: u8,
    /// The bar: the sample's second.
    bar: u32,
    /// The last sample's level, in hundredths.
    level: u32,
    volume: u64,
    samples: u64,
}

/// The merge: a sample folds into the waiting sample of its chart's bar
/// (latest level wins, volumes and counts add); any other is refused.
fn merge_sample(tail: &mut Sample, new: &mut Sample) -> bool {
    if tail.chart != new.chart || tail.bar != new.bar {
        return false;
    }
    tail.level = new.level;
    tail.volume += new.volume;
    tail.samples += new.samples;
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bar {
    level: u32,
    volume: u64,
    samples: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    seq: u32,
    level: u32,
}

/// Both charts: their bars and their latest snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Charts {
    bars: [Vec<Bar>; 2],
    snapshots: [Snapshot; 2],
}

impl Charts {
    /// A colour that follows what the charts hold, which the view draws:
    /// a frame that changes them writes records, and is presented.
    fn color(&self) -> Color {
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        let mut mix = |value: u64| hash = (hash ^ value).wrapping_mul(0x0100_0000_01b3);
        for bars in &self.bars {
            mix(bars.len() as u64);
            for bar in bars {
                mix(u64::from(bar.level));
                mix(bar.volume);
                mix(bar.samples);
            }
        }
        for snapshot in &self.snapshots {
            mix(u64::from(snapshot.seq));
            mix(u64::from(snapshot.level));
        }
        let [r, g, b, ..] = hash.to_le_bytes();
        Color::rgb(r, g, b)
    }

    fn sample(&mut self, sample: &Sample) {
        let bars = &mut self.bars[usize::from(sample.chart)];
        let at = sample.bar as usize;
        if bars.len() <= at {
            bars.resize(at + 1, Bar::default());
        }
        let bar = &mut bars[at];
        bar.level = sample.level;
        bar.volume += sample.volume;
        bar.samples += sample.samples;
    }
}

kui_core::state! {
    struct Feed {
        charts: Local<Charts>,
    }
}

/// A view that paints both charts: what its last Paint read.
struct View {
    st: StateId<Feed>,
    paints: u64,
    seen: Charts,
}

impl Body for View {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.paints += 1;
        self.seen = rd.local(&rd.state(self.st).charts).clone();
        cx.fill_rect(SQUARE, kui_records::Paint::Literal(self.seen.color()));
    }
}

/// What the feed sends, at its offset from the cover.
#[derive(Clone, Copy, Debug)]
enum Event {
    Sample(Sample),
    Snapshot(u8, Snapshot),
}

/// xorshift64*: the script's own generator, seeded.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1_u64 << 53) as f64
    }

    /// An exponential draw of mean `mean`, at least 1 ns.
    fn exp(&mut self, mean: Duration) -> Duration {
        let draw = -(1.0 - self.unit()).ln() * mean.as_nanos() as f64;
        Duration::from_nanos(draw as u64 + 1)
    }
}

/// P2's feed over `length`: Poisson samples whose rate is piecewise constant
/// (each piece restarts the draw at its boundary), and both charts'
/// snapshots at 4 Hz, the second chart's half a period after the first's.
fn feed_script(length: Duration, seed: u64) -> Vec<(Duration, Event)> {
    let spike = (35 * S, 35 * S + 100 * MS);
    let piece = |t: Duration| -> (f64, Duration) {
        if (spike.0..spike.1).contains(&t) {
            return (2_000.0, spike.1);
        }
        let into = Duration::from_nanos((t.as_nanos() % (10 * S).as_nanos()) as u64);
        let (rate, mut to) = if t >= 10 * S && into < S {
            (400.0, t - into + S)
        } else {
            (20.0, t - into + 10 * S)
        };
        if t < spike.0 {
            to = to.min(spike.0);
        }
        (rate, to)
    };
    let mut rng = Rng(seed | 1);
    let mut level = [10_000_u32, 25_000];
    let mut out = Vec::new();
    let mut t = Duration::ZERO;
    while t < length {
        let (rate, to) = piece(t);
        let next = t + rng.exp(Duration::from_secs_f64(1.0 / rate));
        if next >= to {
            t = to;
            continue;
        }
        t = next;
        if t >= length {
            break;
        }
        let chart = (rng.next() % 2) as u8;
        let units = &mut level[usize::from(chart)];
        *units = (*units + (rng.next() % 21) as u32)
            .saturating_sub(10)
            .max(1);
        out.push((
            t,
            Event::Sample(Sample {
                chart,
                bar: t.as_secs() as u32,
                level: *units,
                volume: 1 + rng.next() % 100,
                samples: 1,
            }),
        ));
    }
    let period = COVERED_INGEST_PERIOD;
    let mut seq = 0;
    let mut at = Duration::ZERO;
    while at < length {
        for chart in 0..2_u8 {
            seq += 1;
            out.push((
                at + period / 2 * u32::from(chart),
                Event::Snapshot(
                    chart,
                    Snapshot {
                        seq,
                        level: level[usize::from(chart)],
                    },
                ),
            ));
        }
        at += period;
    }
    out.sort_by_key(|(t, _)| *t);
    out
}

/// What a view draws: one square, in a colour that follows what it shows.
const SQUARE: [f32; 4] = [0.0, 0.0, 10.0, 10.0];

/// A node of `kind` that declares a segment, with room for its square:
/// the views here count their Paints and draw what they show, and Paint
/// runs only on a node that declared one.
fn painting(kind: u16) -> MountSpec {
    MountSpec {
        reserve: RecordReserve::NONE.records(KindId::Quad, 1),
        ..MountSpec::new(NodeKind::new(kind)).segment(SegmentSpec::default())
    }
}

/// A window whose state owns the sample inbox and the snapshot map, and a
/// view of it, settled; its feed's producer ends.
struct Window {
    harness: Harness,
    st: StateId<Feed>,
    view: NodeId,
    samples: InboxTx<Sample, Tail<Sample>>,
    snapshots: LatestMapTx<u8, Snapshot>,
}

impl Window {
    fn new() -> Self {
        let mut harness = Harness::new(Env::PANEL, ());
        let (inbox, samples) = Inbox::new(harness.core().changes(), CAPACITY, Tail(merge_sample));
        let (map, snapshots) = LatestMap::new(harness.core().changes(), 2, Snapshot::default());
        let root = harness.root();
        let (st, view) = harness.edit(|lease| {
            let st = lease.insert_state(|cx| Feed {
                charts: cx.local(Charts::default()),
            });
            lease.own_inbox(inbox, st, |feed: &mut Feed, marks, sample: &mut Sample| {
                feed.charts.edit(marks, |charts| charts.sample(sample));
            });
            lease.own_latest_map(map, st, |feed: &mut Feed, marks, chart: u8, snapshot| {
                feed.charts.edit(marks, |charts| {
                    charts.snapshots[usize::from(chart)] = snapshot;
                });
            });
            let view = View {
                st,
                paints: 0,
                seen: Charts::default(),
            };
            let view = lease
                .mount(Some(root), At::End, painting(1), view)
                .expect("a mount");
            (st, view)
        });
        harness.steps(16);
        assert_eq!(harness.body::<View>(view).map(|v| v.paints), Some(1));
        Self {
            harness,
            st,
            view,
            samples,
            snapshots,
        }
    }

    /// Cover the window and run the iteration the event wakes.
    fn cover(&mut self) {
        self.harness.send(WindowEvent::Occluded { occluded: true });
        let now = self.harness.now();
        self.harness.run_until(now);
    }

    fn view(&self) -> &View {
        self.harness.body::<View>(self.view).expect("the view")
    }

    /// The state, read untracked.
    fn charts(&mut self) -> Charts {
        let st = self.st;
        let lease = self.harness.core_mut().lease();
        lease
            .state(st)
            .expect("the feed")
            .charts
            .get(&lease)
            .clone()
    }
}

/// The covered window's ingest steps, by what woke them.
#[derive(Debug, Default)]
struct Steps {
    /// An inbox filled to half (`WakeReason::FILLING`).
    half: u64,
    /// The 4 Hz timer (its deadline).
    timer: u64,
    /// A feed's data a period or more after the last step: at once.
    demand: u64,
    /// Wakes that ingested nothing (a feed's data that armed the timer).
    arming: u64,
    /// Each step's clock sample and whether an inbox filling up woke it.
    at: Vec<(Instant, bool)>,
}

/// Wake the window's thread for everything due by `at`, counting its
/// ingest steps. Returns the wakes.
fn drive(harness: &mut Harness, at: Instant, steps: &mut Steps) -> u32 {
    let mut wakes = 0;
    loop {
        let before = harness.core().ingests();
        let Some(reasons) = harness.wake_once(at) else {
            return wakes;
        };
        wakes += 1;
        let ran = harness.core().ingests() - before;
        if ran == 0 {
            steps.arming += 1;
            continue;
        }
        let half = reasons.contains(WakeReason::FILLING);
        if half {
            steps.half += ran;
        } else if reasons.contains(WakeReason::DEADLINE) {
            steps.timer += ran;
        } else {
            steps.demand += ran;
        }
        steps.at.push((harness.now(), half));
    }
}

/// The P2 bar: 60 s covered with the feed running. The feed never waits
/// on a full inbox (its `try_push` is never refused; a refused event
/// would wait in its backlog, as a blocking push would). The window
/// ingests at half capacity and on its timer, never twice within a period
/// but at half capacity, and builds, publishes and presents nothing, its
/// link stopped. Its two feeds arm the timer with one wake a step, not
/// one each. When the feed stops, at most one wake follows its last
/// push's over the next 5 s, and no deadline is left armed. Exposure makes
/// exactly one frame, which presents, and whose Paint reads the state a
/// fresh drain of every event makes.
#[test]
fn a_covered_window_ingests_its_feed_and_shows_it_in_one_frame_on_exposure() {
    let mut window = Window::new();
    let builds = window.harness.core().builds();
    let presents = window.harness.presents();
    let paints = window.view().paints;
    window.cover();
    let covered = window.harness.now();
    let script = feed_script(60 * S, 0x00A2_FEED);
    let mut truth = Charts::default();
    let mut steps = Steps::default();
    let mut backlog = VecDeque::new();
    let mut refused = 0_u64;
    let mut pushed = 0_u64;
    for &(offset, event) in &script {
        drive(&mut window.harness, covered + offset, &mut steps);
        while let Some(&sample) = backlog.front() {
            match window.samples.try_push(sample) {
                Ok(()) => drop(backlog.pop_front()),
                Err(TryPushError::Full(_)) => {
                    refused += 1;
                    break;
                }
                Err(TryPushError::Closed(_)) => panic!("the inbox closed"),
            }
        }
        match event {
            Event::Sample(sample) => {
                truth.sample(&sample);
                pushed += 1;
                if !backlog.is_empty() {
                    backlog.push_back(sample);
                    continue;
                }
                match window.samples.try_push(sample) {
                    Ok(()) => {}
                    Err(TryPushError::Full(sample)) => {
                        refused += 1;
                        backlog.push_back(sample);
                    }
                    Err(TryPushError::Closed(_)) => panic!("the inbox closed"),
                }
            }
            Event::Snapshot(chart, snapshot) => {
                truth.snapshots[usize::from(chart)] = snapshot;
                window.snapshots.set(chart, snapshot).expect("open");
            }
        }
    }
    // The feed stops: its last push's wake, then at most the one that
    // ingests it, over twenty periods, and the timer is off.
    let last = covered + script.last().expect("a script").0;
    drive(&mut window.harness, last, &mut steps);
    let quiet = covered + 65 * S;
    let tail = drive(&mut window.harness, quiet, &mut steps);
    assert!(tail <= 1, "{tail} wakes after the feed stopped");
    assert_eq!(window.harness.armed(), None, "the timer ran on");
    while let Some(sample) = backlog.pop_front() {
        window.samples.try_push(sample).expect("drained by now");
    }
    println!(
        "{pushed} samples and {} snapshots in 60 s covered: ingest steps {} at half capacity, \
         {} on the timer, {} at once on feed data, {} wakes that armed the timer; {refused} \
         refused pushes; {} events and keys ingested",
        script.len() as u64 - pushed,
        steps.half,
        steps.timer,
        steps.demand,
        steps.arming,
        window.harness.core().ingested(),
    );
    assert_eq!(refused, 0, "the feed waited on a full inbox");
    assert!(steps.half > 0, "no ingest at half capacity");
    assert!(steps.timer > 0, "no ingest on the timer");
    let ingested = steps.half + steps.timer + steps.demand;
    assert!(
        steps.arming <= ingested + 1,
        "{} wakes armed the timer for {ingested} ingest steps",
        steps.arming
    );
    let timed = steps.timer + steps.demand;
    assert!(
        timed <= 4 * 60 + 1,
        "{timed} timed steps in 60 s: past 4 Hz"
    );
    for pair in steps.at.windows(2) {
        let ((last, _), (at, half)) = (pair[0], pair[1]);
        assert!(
            half || at - last >= COVERED_INGEST_PERIOD,
            "a timed step {:?} after the last",
            at - last
        );
    }
    assert_eq!(
        window.harness.core().builds(),
        builds,
        "built while covered"
    );
    assert_eq!(
        window.harness.presents(),
        presents,
        "presented while covered"
    );
    assert_eq!(window.view().paints, paints, "painted while covered");
    assert!(!window.harness.link_running(), "the link ran while covered");
    window
        .harness
        .send(WindowEvent::Occluded { occluded: false });
    let shown = window.harness.steps(16);
    assert_eq!(
        (shown.builds, shown.frames),
        (1, 1),
        "one frame on exposure"
    );
    assert_eq!(window.view().paints, paints + 1);
    assert_eq!(window.view().seen, truth, "the exposure frame's Paint");
    assert_eq!(window.charts(), truth, "the state");
}

/// 10 s covered with no feed: the thread never wakes (no free-running
/// timer), though the window's widgets keep both of the core's own timers
/// set: a press that arrived while covered (dispatched as it arrived) holds
/// a long press's deadline, and a view's Paint left marked asks for every
/// frame, as an animation would. Neither is data, so neither wakes a covered
/// window, and no deadline is armed. Exposure still makes the one frame that
/// repaints the window, and its dispatch fires the long press.
#[test]
fn a_covered_window_with_widget_timers_and_no_feed_never_wakes() {
    let mut window = Window::new();
    let root = window.harness.root();
    window.harness.edit(|lease| {
        lease
            .set_flags(root, NodeFlags::POINTER | NodeFlags::GESTURES)
            .expect("the root's flags");
    });
    window.harness.steps(16);
    let builds = window.harness.core().builds();
    let presents = window.harness.presents();
    let ingests = window.harness.core().ingests();
    window.cover();
    assert_eq!(window.harness.core().ingests(), ingests + 1, "the cover's");
    let press = window.harness.now() + S;
    assert_eq!(window.harness.run_until(press), 0, "woke with nothing");
    window.harness.pointer_button(true, 10.0, 10.0);
    let view = window.view;
    window
        .harness
        .edit_body::<View, _>(view, PAINT_LANE, |_| ());
    assert_eq!(
        window.harness.run_until(press),
        1,
        "the press and the edit, at once"
    );
    assert_eq!(
        window.harness.core().ingests(),
        ingests + 1,
        "an edit is no feed data"
    );
    let phases = window.harness.core().phases();
    assert_eq!(
        phases.next_deadline(),
        Some(press + LONG_PRESS),
        "the long press's timer"
    );
    assert!(phases.wants_frame(), "the animation's timer");
    assert_eq!(
        window.harness.armed(),
        None,
        "a deadline armed while covered"
    );
    assert_eq!(
        window.harness.run_until(press + 10 * S),
        0,
        "woke with no data"
    );
    assert_eq!(window.harness.core().ingests(), ingests + 1);
    assert_eq!(window.harness.core().builds(), builds);
    assert_eq!(window.harness.presents(), presents);
    assert!(!window.harness.link_running());
    window
        .harness
        .send(WindowEvent::Occluded { occluded: false });
    let shown = window.harness.steps(16);
    assert_eq!(
        (shown.builds, shown.frames),
        (1, 1),
        "the exposure frame presents"
    );
    assert_eq!(window.harness.presents(), presents + 1);
    assert_eq!(
        window.harness.core().phases().next_deadline(),
        None,
        "fired"
    );
}

/// A widget whose own timer thread writes the time into a `Latest` cell:
/// what its Paint read.
struct Clock {
    time: Latest<u64>,
    shown: u64,
}

impl Body for Clock {
    fn paint(&mut self, rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
        self.shown = rd.latest(&self.time);
        let [r, g, b, ..] = self.shown.to_le_bytes();
        cx.fill_rect(SQUARE, kui_records::Paint::Literal(Color::rgb(r, g, b)));
    }
}

/// A cell written off-thread by a widget's own timer is no feed: its value
/// is in the cell already, so it waits for the exposure frame, and a
/// covered window neither wakes nor ingests for it, whether it is written
/// once a second (10 s) or a hundred times (2 s). Exposure shows the last
/// write in one frame, and the next write wakes the visible window to
/// paint it.
#[test]
fn a_covered_window_with_a_cell_timer_never_wakes_and_shows_its_last_write() {
    let mut harness = Harness::new(Env::PANEL, ());
    let (time, mut timer) = harness.latest(0_u64);
    let root = harness.root();
    let clock = harness.edit(|lease| {
        lease
            .mount(Some(root), At::End, painting(2), Clock { time, shown: 0 })
            .expect("a mount")
    });
    harness.steps(16);
    let builds = harness.core().builds();
    let presents = harness.presents();
    harness.send(WindowEvent::Occluded { occluded: true });
    let covered = harness.now();
    harness.run_until(covered);
    let ingests = harness.core().ingests();
    let mut wakes = 0;
    for second in 1..=10 {
        let at = covered + second * S;
        wakes += harness.run_until(at);
        assert!(timer.store(u64::from(second)));
        wakes += harness.run_until(at);
    }
    let fast = covered + 10 * S;
    for write in 1..=200_u32 {
        let at = fast + write * 10 * MS;
        wakes += harness.run_until(at);
        assert!(timer.store(u64::from(write) + 10));
        wakes += harness.run_until(at);
    }
    wakes += harness.run_until(fast + 3 * S);
    assert_eq!(wakes, 0, "woke for a cell's write");
    assert_eq!(harness.core().ingests(), ingests, "ingested a cell's write");
    assert_eq!(harness.core().builds(), builds, "built while covered");
    assert_eq!(harness.presents(), presents, "presented while covered");
    assert!(!harness.link_running(), "the link ran while covered");
    harness.send(WindowEvent::Occluded { occluded: false });
    let shown = harness.steps(16);
    assert_eq!(
        (shown.builds, shown.frames),
        (1, 1),
        "one frame on exposure"
    );
    let shown = |harness: &Harness| harness.body::<Clock>(clock).expect("the clock").shown;
    assert_eq!(shown(&harness), 210, "the exposure frame's Paint");
    let presents = harness.presents();
    assert!(timer.store(211));
    let now = harness.now();
    let reasons = harness.wake_once(now).expect("a visible window's wake");
    assert!(reasons.contains(WakeReason::PAINT), "{reasons:?}");
    assert!(!reasons.contains(WakeReason::WAITING), "{reasons:?}");
    assert!(!reasons.contains(WakeReason::FILLING), "{reasons:?}");
    harness.steps(16);
    assert_eq!(harness.presents(), presents + 1, "the write's frame");
    assert_eq!(shown(&harness), 211, "the write's Paint");
}

/// Each feed wakes a covered window on its own: an inbox's first push, and
/// a latest map's first write, a period or more after the last ingest,
/// each wake one ingest at once, with no frame; the state holds the data
/// before exposure. Nothing more wakes it. A timer armed when the window
/// is exposed leaves nothing stale for the next cover.
#[test]
fn a_covered_window_wakes_for_each_feeds_first_write() {
    let mut window = Window::new();
    let presents = window.harness.presents();
    window.cover();
    let covered = window.harness.now();
    let ingests = window.harness.core().ingests();
    let sample = Sample {
        chart: 1,
        bar: 3,
        level: 10_050,
        volume: 7,
        samples: 1,
    };
    window.harness.run_until(covered + S);
    window.samples.try_push(sample).expect("room");
    assert_eq!(window.harness.run_until(covered + S), 1, "the inbox's");
    assert_eq!(window.harness.core().ingests(), ingests + 1);
    let mut truth = Charts::default();
    truth.sample(&sample);
    assert_eq!(window.charts(), truth, "ingested while covered");
    let snapshot = Snapshot {
        seq: 1,
        level: 10_100,
    };
    window.harness.run_until(covered + 2 * S);
    window.snapshots.set(0, snapshot).expect("open");
    assert_eq!(window.harness.run_until(covered + 2 * S), 1, "the map's");
    assert_eq!(window.harness.core().ingests(), ingests + 2);
    truth.snapshots[0] = snapshot;
    assert_eq!(window.charts(), truth, "ingested while covered");
    assert_eq!(
        window.harness.run_until(covered + 12 * S),
        0,
        "then nothing"
    );
    assert_eq!(window.harness.presents(), presents, "no frame");
    // Feed data within a period of the last ingest wakes the window once
    // and arms its timer. Exposed before the timer, the window shows it;
    // covered again, it ingests once and the next feed data wakes it as
    // before.
    let late = Sample { bar: 4, ..sample };
    window.samples.try_push(late).expect("room");
    assert_eq!(window.harness.run_until(covered + 12 * S), 1, "at once");
    let early = Sample { bar: 5, ..sample };
    window
        .harness
        .run_until(covered + 12 * S + COVERED_INGEST_PERIOD / 2);
    window.samples.try_push(early).expect("room");
    let at = window.harness.now();
    assert_eq!(window.harness.run_until(at), 1, "the timer armed");
    assert!(window.harness.armed().is_some());
    truth.sample(&late);
    truth.sample(&early);
    window
        .harness
        .send(WindowEvent::Occluded { occluded: false });
    assert_eq!(window.harness.steps(16).frames, 1, "the exposure frame");
    assert_eq!(window.view().seen, truth);
    let ingests = window.harness.core().ingests();
    window.cover();
    assert_eq!(window.harness.core().ingests(), ingests + 1, "the cover's");
    let again = window.harness.now() + S;
    window.harness.run_until(again);
    let next = Sample { bar: 6, ..sample };
    window.samples.try_push(next).expect("room");
    assert_eq!(window.harness.run_until(again), 1, "the next feed data");
    assert_eq!(window.harness.core().ingests(), ingests + 2);
    truth.sample(&next);
    assert_eq!(window.charts(), truth, "ingested while covered");
}

/// A covered window with nothing owed at exposure (no data, no edit)
/// still gets the one frame that repaints it.
#[test]
fn a_covered_window_with_nothing_owed_repaints_on_exposure() {
    let mut window = Window::new();
    let builds = window.harness.core().builds();
    let presents = window.harness.presents();
    window.cover();
    let covered = window.harness.now();
    assert_eq!(
        window.harness.run_until(covered + 10 * S),
        0,
        "woke with nothing"
    );
    assert!(
        !window.harness.core().phases().wants_frame(),
        "nothing owed"
    );
    window
        .harness
        .send(WindowEvent::Occluded { occluded: false });
    let shown = window.harness.steps(16);
    assert_eq!((shown.builds, shown.frames), (1, 1), "the exposure frame");
    assert_eq!(window.harness.core().builds(), builds + 1);
    assert_eq!(window.harness.presents(), presents + 1);
}

/// A visible window's feeds wake it for no ingest: a burst that fills the
/// inbox to half before the frame takes it raises a Paint request, and
/// neither `WAITING` nor `FILLING`. So again after a cover and an exposure.
#[test]
fn a_visible_windows_feeds_raise_no_ingest_wake() {
    for cycled in [false, true] {
        visible_feeds(cycled);
    }
}

fn visible_feeds(cycled: bool) {
    let mut window = Window::new();
    if cycled {
        window.cover();
        let covered = window.harness.now();
        window.harness.run_until(covered + S);
        window
            .harness
            .send(WindowEvent::Occluded { occluded: false });
        assert_eq!(window.harness.steps(16).frames, 1, "the exposure frame");
    }
    for bar in 0..CAPACITY as u32 / 2 {
        let sample = Sample {
            chart: 0,
            bar,
            level: 10_000,
            volume: 1,
            samples: 1,
        };
        window.samples.try_push(sample).expect("room");
    }
    window.snapshots.set(1, Snapshot::default()).expect("open");
    let presents = window.harness.presents();
    let now = window.harness.now();
    let reasons = window.harness.wake_once(now).expect("a wake");
    assert!(
        reasons.contains(WakeReason::PAINT),
        "{reasons:?} ({cycled})"
    );
    assert!(
        !reasons.contains(WakeReason::WAITING),
        "{reasons:?} ({cycled})"
    );
    assert!(
        !reasons.contains(WakeReason::FILLING),
        "{reasons:?} ({cycled})"
    );
    window.harness.steps(16);
    assert_eq!(
        window.harness.presents(),
        presents + 1,
        "the frame takes it ({cycled})"
    );
    assert_eq!(window.view().seen.bars[0].len(), CAPACITY / 2);
}

/// A root that shows nothing.
struct Blank;

impl Body for Blank {}

/// A window made covered (`with_occluded(true)`: a runner makes every
/// window so, before any event reports the cover) wakes for its feeds'
/// data and not for its cells' writes; one made visible wakes to paint
/// both.
#[test]
fn a_window_made_covered_wakes_for_its_feeds_only() {
    for occluded in [true, false] {
        let wake = WakeSlot::new();
        let viewport = Viewport {
            width: 200,
            height: 100,
            scale: 2.0,
        };
        let window = CoreWindow::new(viewport, &wake, Config::default(), |_| Blank, None)
            .with_occluded(occluded);
        let made = wake.take();
        let (_cell, mut timer) = Latest::new(window.changes(), 0_u64);
        assert!(timer.store(1));
        let written = wake.take();
        let (_inbox, samples) = Inbox::new(window.changes(), CAPACITY, Tail(merge_sample));
        samples.try_push(Sample::default()).expect("room");
        let pushed = wake.take();
        if occluded {
            assert!(
                written.is_empty(),
                "a cell's write: {written:?} (made {made:?})"
            );
            assert!(pushed.contains(WakeReason::WAITING), "{pushed:?}");
            assert!(!pushed.contains(WakeReason::PAINT), "{pushed:?}");
        } else {
            assert!(
                written.contains(WakeReason::PAINT),
                "{written:?} (made {made:?})"
            );
            assert!(!pushed.contains(WakeReason::WAITING), "{pushed:?}");
        }
    }
}

/// The window's counts (`metrics`) follow its own: its builds, the frames
/// it presents and its ingest steps, through a cover and an exposure. The
/// headless loop parks on no slot, so it counts no wake.
#[cfg(feature = "metrics")]
#[test]
fn the_window_counts_follow_its_builds_frames_and_ingests() {
    let mut window = Window::new();
    let counts = window.harness.core().counts();
    let check = |window: &Window, when: &str| {
        let core = window.harness.core();
        assert_eq!(counts.builds(), core.builds(), "builds {when}");
        assert_eq!(counts.ingests(), core.ingests(), "ingests {when}");
        assert_eq!(counts.frames(), window.harness.presents(), "frames {when}");
    };
    check(&window, "settled");
    window.cover();
    for bar in 0..3 {
        let sample = Sample {
            chart: 0,
            bar,
            level: 1,
            volume: 1,
            samples: 1,
        };
        window.samples.try_push(sample).expect("room");
        let at = window.harness.now() + 2 * COVERED_INGEST_PERIOD;
        window.harness.run_until(at);
    }
    assert!(counts.ingests() >= 3, "{} ingests", counts.ingests());
    check(&window, "covered");
    window
        .harness
        .send(WindowEvent::Occluded { occluded: false });
    window.harness.steps(16);
    check(&window, "exposed");
    // A focus change asks for a frame that shows nothing new: a build the
    // loop does not present.
    let (builds, frames) = (counts.builds(), counts.frames());
    let now = window.harness.now();
    window
        .harness
        .send(WindowEvent::Input(InputEvent::WindowFocusGained {
            timestamp: EventTimestamp::new(now, now, 0),
        }));
    window.harness.steps(16);
    check(&window, "after a clean build");
    assert!(counts.builds() > builds, "the focus change built no frame");
    assert_eq!(counts.frames(), frames, "a clean build counted as a frame");
    assert_eq!(counts.wakes(), 0, "the headless loop parks on no slot");
}
