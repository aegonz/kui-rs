//! A covered window keeps ingesting (F-273, ADR-054 D7): the P2 prototype's
//! occluded-feed bar replayed on a scripted clock, through kui-host's window
//! loop and a kui-core window.
//!
//! The feed is P2's (`proto-p2`, `a2::feed_script`): trades at 20 a second
//! across two charts, bursts of 400 a second for 1 s every 10 s and a spike
//! of 2,000 a second for 100 ms at 35 s, into one inbox of 128 whose merge
//! folds a trade into the waiting trade of its bar; and a snapshot of each
//! chart at 4 Hz into a latest map. The UI thread never stalls here (P2
//! stalled it for 200 ms around the spike): the clock is the test's, and the
//! loop runs whenever its thread would wake.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use kui_app::testing::{Env, Harness};
use kui_core::cells::{Latest, Local};
use kui_core::inbox::{Inbox, InboxTx, Merge, TryPushError};
use kui_core::latest_map::{LatestMap, LatestMapTx};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind};
use kui_core::phase::lane::Paint;
use kui_core::phase::{Body, PAINT, PaintCx, Rd, StateId};
use kui_core::slots::At;
use kui_frame::COVERED_INGEST_PERIOD;
use kui_host::app::wake::WakeReason;
use kui_host::event::WindowEvent;

const S: Duration = Duration::from_secs(1);
const MS: Duration = Duration::from_millis(1);

/// P2's inbox capacity.
const CAPACITY: usize = 128;

/// A press held this long under a `GESTURES` node is a long press.
const LONG_PRESS: Duration = Duration::from_millis(500);

const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// One trade, or the trades of one bar merged at the inbox's tail.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Trade {
    chart: u8,
    /// The bar: the trade's second.
    bar: u32,
    /// The last trade's price, in cents.
    close: u32,
    volume: u64,
    trades: u64,
}

/// The merge: a trade folds into the waiting trade of its chart's bar
/// (latest price wins, volumes and counts add); any other is refused.
fn merge_trade(tail: &mut Trade, new: &mut Trade) -> bool {
    if tail.chart != new.chart || tail.bar != new.bar {
        return false;
    }
    tail.close = new.close;
    tail.volume += new.volume;
    tail.trades += new.trades;
    true
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bar {
    close: u32,
    volume: u64,
    trades: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Snapshot {
    seq: u32,
    price: u32,
}

/// Both charts: their bars and their latest snapshots.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Charts {
    bars: [Vec<Bar>; 2],
    snapshots: [Snapshot; 2],
}

impl Charts {
    fn trade(&mut self, trade: &Trade) {
        let bars = &mut self.bars[usize::from(trade.chart)];
        let at = trade.bar as usize;
        if bars.len() <= at {
            bars.resize(at + 1, Bar::default());
        }
        let bar = &mut bars[at];
        bar.close = trade.close;
        bar.volume += trade.volume;
        bar.trades += trade.trades;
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
    fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
        self.paints += 1;
        self.seen = rd.local(&rd.state(self.st).charts).clone();
    }
}

/// What the feed sends, at its offset from the cover.
#[derive(Clone, Copy, Debug)]
enum Event {
    Trade(Trade),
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

/// P2's feed over `length`: Poisson trades whose rate is piecewise constant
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
    let mut price = [10_000_u32, 25_000];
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
        let cents = &mut price[usize::from(chart)];
        *cents = (*cents + (rng.next() % 21) as u32)
            .saturating_sub(10)
            .max(1);
        out.push((
            t,
            Event::Trade(Trade {
                chart,
                bar: t.as_secs() as u32,
                close: *cents,
                volume: 1 + rng.next() % 100,
                trades: 1,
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
                        price: price[usize::from(chart)],
                    },
                ),
            ));
        }
        at += period;
    }
    out.sort_by_key(|(t, _)| *t);
    out
}

/// A window whose state owns the trade inbox and the snapshot map, and a
/// view of it, settled; its feed's producer ends.
struct Window {
    harness: Harness,
    st: StateId<Feed>,
    view: NodeId,
    trades: InboxTx<Trade>,
    snapshots: LatestMapTx<u8, Snapshot>,
}

impl Window {
    fn new() -> Self {
        let mut harness = Harness::new(Env::PANEL, ());
        let (inbox, trades) =
            Inbox::new(harness.core().changes(), CAPACITY, Merge::Tail(merge_trade));
        let (map, snapshots) = LatestMap::new(harness.core().changes(), 2, Snapshot::default());
        let root = harness.root();
        let (st, view) = harness.edit(|lease| {
            let st = lease.insert_state(|cx| Feed {
                charts: cx.local(Charts::default()),
            });
            lease.own_inbox(inbox, st, |feed: &mut Feed, marks, trade: &mut Trade| {
                feed.charts.edit(marks, |charts| charts.trade(trade));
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
                .mount(Some(root), At::End, MountSpec::new(NodeKind::new(1)), view)
                .expect("a mount");
            (st, view)
        });
        harness.steps(16);
        assert_eq!(harness.body::<View>(view).map(|v| v.paints), Some(1));
        Self {
            harness,
            st,
            view,
            trades,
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
    /// An inbox filled to half (`WakeReason::INGEST`).
    half: u64,
    /// The 4 Hz timer (its deadline).
    timer: u64,
    /// A mark a period or more after the last step: at once.
    demand: u64,
    /// Wakes that ingested nothing (a mark that armed the timer).
    arming: u64,
    /// Each step's clock sample and whether an inbox filling up woke it.
    at: Vec<(Instant, bool)>,
}

/// Wake the window's thread for everything due by `at`, counting its
/// ingest steps.
fn drive(harness: &mut Harness, at: Instant, steps: &mut Steps) {
    loop {
        let before = harness.core().ingests();
        let Some(reasons) = harness.wake_once(at) else {
            return;
        };
        let ran = harness.core().ingests() - before;
        if ran == 0 {
            steps.arming += 1;
            continue;
        }
        let half = reasons.contains(WakeReason::INGEST);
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
/// link stopped. Exposure makes exactly one frame, which presents, and
/// whose Paint reads the state a fresh drain of every event makes.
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
        while let Some(&trade) = backlog.front() {
            match window.trades.try_push(trade) {
                Ok(()) => drop(backlog.pop_front()),
                Err(TryPushError::Full(_)) => {
                    refused += 1;
                    break;
                }
                Err(TryPushError::Closed(_)) => panic!("the inbox closed"),
            }
        }
        match event {
            Event::Trade(trade) => {
                truth.trade(&trade);
                pushed += 1;
                if !backlog.is_empty() {
                    backlog.push_back(trade);
                    continue;
                }
                match window.trades.try_push(trade) {
                    Ok(()) => {}
                    Err(TryPushError::Full(trade)) => {
                        refused += 1;
                        backlog.push_back(trade);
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
    let exposure = covered + 60 * S;
    drive(&mut window.harness, exposure, &mut steps);
    while let Some(trade) = backlog.pop_front() {
        window.trades.try_push(trade).expect("drained by now");
    }
    println!(
        "{pushed} trades and {} snapshots in 60 s covered: ingest steps {} at half capacity, \
         {} on the timer, {} at once on a mark, {} wakes that armed the timer; {refused} \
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
    window.cover();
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
    let ingests = window.harness.core().ingests();
    assert_eq!(
        window.harness.run_until(press + 10 * S),
        0,
        "woke with no data"
    );
    assert_eq!(window.harness.core().ingests(), ingests);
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
    fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
        self.shown = rd.latest(&self.time);
    }
}

/// An off-thread cell write is data, so it wakes a covered window, which
/// ingests it (marks its readers) with no frame: once per write while the
/// writes come a period or more apart (a clock once a second: 10 wakes in
/// 10 s), and at most one ingest per period, each after one wake that
/// armed its timer, when they come faster (100 writes a second: 2 wakes a
/// period, 8 a second). Exposure shows the last write in one frame.
#[test]
fn a_covered_window_with_a_cell_timer_wakes_once_per_write_at_most_at_4_hz() {
    let mut harness = Harness::new(Env::PANEL, ());
    let (time, mut timer) = harness.latest(0_u64);
    let root = harness.root();
    let clock = harness.edit(|lease| {
        lease
            .mount(
                Some(root),
                At::End,
                MountSpec::new(NodeKind::new(2)),
                Clock { time, shown: 0 },
            )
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
    assert_eq!(wakes, 10, "one wake a write");
    assert_eq!(harness.core().ingests(), ingests + 10, "one ingest a write");
    let fast = covered + 10 * S;
    let ingests = harness.core().ingests();
    let mut wakes = 0;
    for write in 1..=200_u32 {
        let at = fast + write * 10 * MS;
        wakes += harness.run_until(at);
        assert!(timer.store(u64::from(write) + 10));
        wakes += harness.run_until(at);
    }
    wakes += harness.run_until(fast + 2 * S + COVERED_INGEST_PERIOD);
    let steps = harness.core().ingests() - ingests;
    println!("200 writes in 2 s covered: {wakes} wakes, {steps} ingest steps");
    assert!(steps <= 2 * 4 + 1, "{steps} ingest steps in 2 s: past 4 Hz");
    assert!(
        u64::from(wakes) <= 2 * steps + 1,
        "{wakes} wakes for {steps} ingest steps"
    );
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
    let clock = harness.body::<Clock>(clock).expect("the clock");
    assert_eq!(clock.shown, 210, "the exposure frame's Paint");
}
