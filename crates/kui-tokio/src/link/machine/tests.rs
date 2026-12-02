//! MT-D1 §6 "MT-1", tests 1 to 7, and value tests for the controls and
//! the classifier's context. Test 8's broken copies are applied to
//! `machine.rs` by a script; each fails one of these.
//!
//! The switch (MT-3, make-before-break): the walk takes over its part of
//! MT-1's invariants by name (`switch:` in each message), with the old
//! stream's moves and `OldEnded` beside the new open's; value tests for
//! each mid-switch case and for a want keeping the run are at the end.

use std::collections::{HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

use kui_core::cells::{Changes, Latest, Word, Words};

use super::{
    Action, Backoff, ClassifyCx, Doing, End, Input, Machine, Retry, Rng, Spec, Stage, Step,
};
use crate::link::{Gen, Phase, State, Why};

/// The error a test's transport fails with.
#[derive(Debug)]
struct Oops;

const fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// An end, as the classifier saw it.
const fn kind(end: &End<'_, Oops>) -> &'static str {
    match end {
        End::Refused(_) => "Refused",
        End::Failed(_) => "Failed",
        End::Finished => "Finished",
        End::TimedOut(Stage::Connect) => "TimedOut(Connect)",
        End::TimedOut(Stage::Open) => "TimedOut(Open)",
        End::Silent => "Silent",
    }
}

/// A machine, its clock, and a classifier answering `retry`. The ordered
/// sink takes every state at once.
struct Rig {
    m: Machine,
    t0: Instant,
    now: Instant,
    retry: Retry,
    offline: bool,
    /// The last end `classify` judged.
    seen: Option<&'static str>,
}

impl Rig {
    fn new(spec: &Spec) -> Self {
        let t0 = Instant::now();
        Self {
            m: Machine::new(spec),
            t0,
            now: t0,
            retry: Retry::Backoff,
            offline: false,
            seen: None,
        }
    }

    /// Moves the clock to `t` past the start.
    fn at(&mut self, t: Duration) -> &mut Self {
        self.now = self.t0 + t;
        self
    }

    /// An item read at `t` after `t0`.
    fn item_at(&mut self, t: Duration) -> Step {
        self.at(t);
        self.go(Input::Item(self.now))
    }

    fn go(&mut self, input: Input<'_, Oops>) -> Step {
        let (retry, offline) = (self.retry, self.offline);
        let mut seen = None;
        let step = self
            .m
            .step(self.now, input, &mut |end, cx: &mut ClassifyCx| {
                seen = Some(kind(&end));
                if offline {
                    cx.offline();
                }
                retry
            });
        self.seen = seen.or(self.seen.take());
        if let Some(state) = step.deliver {
            self.m.step(
                self.now,
                Input::<Oops>::Delivered(state),
                &mut |_, _| unreachable!(),
            );
        }
        step
    }

    /// Fires the timer at its deadline.
    fn fire(&mut self) -> Step {
        self.now = self.m.deadline().expect("a deadline");
        self.go(Input::Fired)
    }

    /// Starts, connects and opens: Live.
    fn live(&mut self) -> Step {
        self.go(Input::Start);
        let step = self.go(Input::Connected);
        if self.m.limits.open_timeout.is_some() {
            return self.go(Input::Opened(self.now));
        }
        step
    }
}

// ---- 1. The reachable-state walk ----

/// A pending entry of the model supervisor's FIFO.
#[derive(Clone, Copy, Debug)]
enum Pending {
    State(State),
    /// An item read at `at` from stream `stream` while the link was at `gen`.
    Item {
        at: Instant,
        stream: u32,
        generation: Gen,
    },
}

/// The machine with a model supervisor: a FIFO whose head the sink
/// refused (the read is paused while it holds anything), the stream the
/// supervisor holds, and the generation the sink took last.
#[derive(Clone, Debug)]
struct World {
    m: Machine,
    now: Instant,
    fifo: VecDeque<Pending>,
    stream: u32,
    sink: Gen,
    queued: Gen,
}

#[derive(Clone, Copy, Debug)]
enum Move {
    /// During a switch, the old stream ended: `Some` from the protocol.
    OldEnded(Option<Retry>),
    Connected,
    Refused(Retry),
    Opened,
    ItemNow,
    ItemFull,
    Failed(Retry),
    Finished(Retry),
    Ended(Retry),
    NewGen,
    Fire(Retry),
    Later,
    Kick,
    Woke,
    Restart,
    Want,
    Close,
    Drain,
}

const RETRIES: [Retry; 4] = [
    Retry::Backoff,
    Retry::Now,
    Retry::After(Duration::from_secs(1)),
    Retry::Stop(7),
];

impl World {
    fn moves(&self) -> Vec<Move> {
        let reading = self.fifo.is_empty();
        let mut moves = vec![
            Move::Later,
            Move::Kick,
            Move::Woke,
            Move::Restart,
            Move::Want,
            Move::Close,
        ];
        match self.m.doing {
            Doing::Connect { .. } => {
                moves.extend(RETRIES.map(Move::Refused));
                moves.push(Move::Connected);
            }
            Doing::Open { .. } | Doing::Stream(_) if reading => {
                moves.extend(RETRIES.map(Move::Failed));
                moves.extend(RETRIES.map(Move::Finished));
                moves.extend(RETRIES.map(Move::Ended));
                if matches!(self.m.doing, Doing::Open { .. }) {
                    moves.push(Move::Opened);
                } else {
                    moves.extend([Move::ItemNow, Move::ItemFull, Move::NewGen]);
                }
            }
            _ => {}
        }
        // A switch's old stream, still held: its items and its ends.
        if reading && self.m.old.is_some_and(|old| old.held) {
            moves.extend([Move::ItemNow, Move::ItemFull, Move::NewGen]);
            moves.extend([
                Move::OldEnded(None),
                Move::OldEnded(Some(Retry::Now)),
                Move::OldEnded(Some(Retry::Stop(7))),
            ]);
        }
        if self.m.deadline().is_some() {
            moves.extend(RETRIES.map(Move::Fire));
        }
        if !reading {
            moves.push(Move::Drain);
        }
        moves
    }

    /// Feeds `input`, checks the invariants on the edge, and returns the
    /// worlds that follow (the sink takes a new state at once, or refuses
    /// it).
    fn feed(mut self, input: Input<'_, Oops>, retry: Retry, label: Move) -> Vec<Self> {
        let before = self.m.clone();
        let step = self.m.step(self.now, input, &mut |_, _| retry);
        check(&before, &self.m, &step, label);
        assert!(
            !step.publish.is_some_and(State::is_live),
            "{label:?}: a Live published before the sink took it (§3.2)"
        );
        self.check_clocks(label);
        if matches!(
            step.action,
            Action::Drop | Action::Reopen | Action::Switch | Action::Retire
        ) {
            self.stream += 1;
        }
        let Some(state) = step.deliver else {
            return vec![self];
        };
        assert!(
            state.generation() >= self.queued,
            "{label:?}: queued {state:?} after {:?}",
            self.queued
        );
        self.queued = state.generation();
        let mut refused = self.clone();
        refused.fifo.push_back(Pending::State(state));
        if refused.fifo.len() == 1 {
            refused
                .m
                .step(refused.now, Input::<Oops>::Paused, &mut |_, _| retry);
        }
        if !self.fifo.is_empty() {
            return vec![refused];
        }
        self.take(state, label);
        vec![self, refused]
    }

    /// No clock base is past now: a pause moves a base to now at most.
    fn check_clocks(&self, label: Move) {
        let mut bases = match self.m.doing {
            Doing::Open { base } => vec![base],
            Doing::Stream(s) => vec![s.opened, s.read, s.dead_base],
            _ => vec![],
        };
        if let Some(old) = self.m.old {
            bases.extend([old.stream.opened, old.stream.read, old.stream.dead_base]);
        }
        bases.extend(self.m.run);
        assert!(
            bases.iter().all(|base| *base <= self.now),
            "{label:?}: a clock base past now: {:?} {:?} {:?}",
            self.m.doing,
            self.m.old,
            self.m.run
        );
    }

    /// The sink takes `state`.
    fn take(&mut self, state: State, label: Move) {
        assert!(
            state.generation() >= self.sink,
            "{label:?}: the sink took {state:?} after {:?}",
            self.sink
        );
        self.sink = state.generation();
        let before = self.m.clone();
        let step = self.m.step(
            self.now,
            Input::<Oops>::Delivered(state),
            &mut |_, _| unreachable!(),
        );
        check(&before, &self.m, &step, label);
        // switch: a Live the sink took while it is still the link's is the
        // probe's word, with one stream or two.
        if state.is_live() && state == self.m.state {
            assert_eq!(
                self.m.published, state,
                "{label:?}: switch: the sink took the link's {state:?}; the probe reads {:?}",
                self.m.published
            );
        }
    }

    /// The sink takes an item of generation `gen`: never one older than
    /// a state it already took.
    fn sink_item(&self, generation: Gen, label: Move) {
        assert_eq!(
            generation, self.sink,
            "{label:?}: an item of {generation:?} after the sink took {:?}",
            self.sink
        );
    }

    fn apply(mut self, mv: Move) -> Vec<Self> {
        let item = |w: &Self| Pending::Item {
            at: w.now,
            stream: w.stream,
            generation: w.m.state.generation(),
        };
        match mv {
            Move::Connected => {
                // A switch's new stream becomes current only at its open.
                if !self.m.switching() {
                    self.stream += 1;
                }
                self.feed(Input::Connected, Retry::Backoff, mv)
            }
            Move::OldEnded(given) => self.feed(Input::OldEnded(given), Retry::Backoff, mv),
            Move::Refused(r) => self.feed(Input::Refused(&Oops), r, mv),
            Move::Opened => {
                let now = self.now;
                self.feed(Input::Opened(now), Retry::Backoff, mv)
            }
            Move::ItemNow => {
                self.sink_item(self.m.state.generation(), mv);
                let now = self.now;
                self.feed(Input::Item(now), Retry::Backoff, mv)
            }
            Move::ItemFull => {
                self.fifo.push_back(item(&self));
                self.feed(Input::Paused, Retry::Backoff, mv)
            }
            Move::Failed(r) => self.feed(Input::Failed(&Oops), r, mv),
            Move::Finished(r) => self.feed(Input::Finished, r, mv),
            Move::Ended(r) => self.feed(Input::Ended(r), r, mv),
            Move::NewGen => {
                let was = self.m.state;
                let next = was.generation().next();
                let live = State::new(Phase::Live, Why::None, was.attempt(), next);
                let worlds = self.feed(Input::NewGen, Retry::Backoff, mv);
                // The item that started the generation follows its Live.
                worlds
                    .into_iter()
                    .flat_map(|mut w| {
                        assert_eq!(
                            (w.m.state, w.queued),
                            (live, next),
                            "NewGen queues the next generation's Live after {was:?}"
                        );
                        if w.fifo.is_empty() {
                            w.sink_item(w.m.state.generation(), mv);
                            let now = w.now;
                            return w.feed(Input::Item(now), Retry::Backoff, mv);
                        }
                        w.fifo.push_back(item(&w));
                        vec![w]
                    })
                    .collect()
            }
            Move::Fire(r) => {
                self.now = self.now.max(self.m.deadline().expect("a deadline"));
                self.feed(Input::Fired, r, mv)
            }
            Move::Later => {
                self.now += secs(1);
                vec![self]
            }
            Move::Kick => self.feed(Input::Kick, Retry::Backoff, mv),
            Move::Woke => self.feed(Input::Woke, Retry::Backoff, mv),
            Move::Restart => self.feed(Input::Restart, Retry::Backoff, mv),
            Move::Want => self.feed(Input::Want, Retry::Backoff, mv),
            Move::Close => self.feed(Input::Close, Retry::Backoff, mv),
            Move::Drain => {
                match self.fifo.pop_front().expect("a pending entry") {
                    Pending::State(state) => self.take(state, mv),
                    Pending::Item {
                        at,
                        stream,
                        generation,
                    } => {
                        self.sink_item(generation, mv);
                        // An item of a dropped stream moves nothing.
                        if stream == self.stream {
                            self = self.feed(Input::Item(at), Retry::Backoff, mv).remove(0);
                        }
                    }
                }
                if self.fifo.is_empty() {
                    return self.feed(Input::Resumed, Retry::Backoff, mv);
                }
                vec![self]
            }
        }
    }

    /// The world with its times relative to now, in whole seconds (the
    /// walk's buckets); the jitter's state is left out.
    fn key(&self) -> impl Hash + Eq + use<> {
        let rel = |t: Instant| {
            let ms = if t >= self.now {
                (t - self.now).as_millis() as i64
            } else {
                -((self.now - t).as_millis() as i64)
            };
            ms.div_euclid(1000).clamp(-12, 12)
        };
        let doing = match self.m.doing {
            Doing::Idle => (0, [0; 3]),
            Doing::Wait { until } => (1, [rel(until), 0, 0]),
            Doing::Connect { deadline } => (2, [deadline.map_or(99, rel), 0, 0]),
            Doing::Open { base } => (3, [rel(base), 0, 0]),
            // `opened` only gives `live_for`, which the walk's classifier
            // does not read: the run gives the attempt.
            Doing::Stream(s) => (4, [rel(s.read), rel(s.dead_base), 0]),
            Doing::Closed => (5, [0; 3]),
        };
        // A retired old stream has no dead clock.
        let old = self.m.old.map(|old| {
            let s = old.stream;
            let dead = if old.held { rel(s.dead_base) } else { 0 };
            ([rel(s.read), dead], old.held, old.attempt)
        });
        // A run as old as `reset_after` (6 s) behaves the same at any age.
        let run = self.m.run.map(|run| rel(run).max(-7));
        let fifo: Vec<_> = self
            .fifo
            .iter()
            .map(|p| match *p {
                Pending::State(s) => (s.to_word(), 0, false),
                Pending::Item {
                    at,
                    stream,
                    generation,
                } => (u64::from(generation.0), rel(at), stream == self.stream),
            })
            .collect();
        (
            (self.m.state, self.m.published, self.m.delivered, doing),
            (old, run),
            (
                self.m.paused.map(rel),
                self.m.last_kick.map(rel),
                fifo,
                self.sink,
                self.queued,
            ),
        )
    }
}

/// The walk's invariants on one edge.
fn check(before: &Machine, after: &Machine, step: &Step, label: Move) {
    let (b, a) = (before.state, after.state);
    let ctx = || {
        format!(
            "{label:?}: {b:?} -> {a:?} (published {:?})",
            after.published
        )
    };
    assert!(
        a.generation() >= b.generation() && after.delivered >= before.delivered,
        "gen fell: {}",
        ctx()
    );
    assert_eq!(
        after.published.generation(),
        after.delivered,
        "published gen: {}",
        ctx()
    );
    if a.is_live() && (!b.is_live() || a.generation() != b.generation()) {
        if b.phase() == Phase::Stale && a.generation() == b.generation() {
            assert!(matches!(label, Move::ItemNow), "{}", ctx());
        } else {
            assert_eq!(
                a.generation().0,
                b.generation().0 + 1,
                "a Live after an open: {}",
                ctx()
            );
            let open = matches!(label, Move::Connected | Move::Opened | Move::NewGen);
            assert!(open, "Live only after an open: {}", ctx());
        }
    }
    let streaming = matches!(after.doing, Doing::Stream(_));
    // Live or Stale exactly while a stream is open, or (switch:) while a
    // switch's old stream is held or retired.
    assert_eq!(
        matches!(a.phase(), Phase::Live | Phase::Stale),
        streaming || after.old.is_some(),
        "a stream: {}",
        ctx()
    );
    assert!(
        after.old.is_none() || matches!(after.doing, Doing::Connect { .. } | Doing::Open { .. }),
        "switch: a switch with no new open: {} {:?}",
        ctx(),
        after.doing
    );
    // switch: Live with a retired old stream (no stream at all) ends at the
    // next deadline: the new open's timeout, or the stale clock. So it has
    // one, and a timer that fires in it never leaves it Live.
    let retired = |m: &Machine| m.old.is_some_and(|old| !old.held) && m.state.is_live();
    if retired(after) {
        let fired = retired(before) && matches!(label, Move::Fire(_));
        assert!(
            step.deadline.is_some() && !fired,
            "switch: Live with no stream past the switch bound: {}",
            ctx()
        );
    }
    if let Doing::Stream(s) = after.doing {
        assert!(
            s.read >= s.opened,
            "an item older than its stream: {}",
            ctx()
        );
    }
    if after.published.is_live() {
        assert!(
            (streaming || after.old.is_some()) && a.is_live(),
            "the probe is Live with no live stream: {}",
            ctx()
        );
    }
    if a.phase() == Phase::Closed && b.phase() != Phase::Closed {
        let closing = matches!(
            label,
            Move::Close
                | Move::OldEnded(Some(Retry::Stop(_)))
                | Move::Ended(Retry::Stop(_))
                | Move::Refused(Retry::Stop(_))
                | Move::Failed(Retry::Stop(_))
                | Move::Finished(Retry::Stop(_))
                | Move::Fire(Retry::Stop(_))
        );
        assert!(closing, "Closed only from a stop or a close: {}", ctx());
    }
    if b.phase() == Phase::Closed && !matches!(label, Move::Restart) {
        assert!(
            a == b && step.action == Action::None,
            "Closed absorbs: {}",
            ctx()
        );
    }
    assert!(
        !matches!(after.doing, Doing::Wait { .. }) || step.deadline.is_some(),
        "a wait with no deadline: {}",
        ctx()
    );
    // The action keeps the supervisor's hands in step: a stream or an open
    // it holds is dropped when the machine leaves it, and a connect starts
    // only when the action says so.
    let (held, holds) = (before.holds(), after.holds());
    let fresh = matches!(after.doing, Doing::Connect { .. })
        && !matches!(before.doing, Doing::Connect { .. });
    let connects = matches!(after.doing, Doing::Connect { .. });
    let (was, now) = (
        before.old.map(|old| old.held),
        after.old.map(|old| old.held),
    );
    // switch: it starts only from an open stream, with the stream kept;
    // it ends at the new open (Switch), with the old stream retired first
    // or not, or with everything dropped.
    let starts = matches!(before.doing, Doing::Stream(_)) && now == Some(true);
    let fine = match step.action {
        Action::Connect => connects && (!held || (starts && before.limits.make_before_break)),
        Action::Reopen => held && connects && now.is_none(),
        Action::Drop => held && !holds && now.is_none(),
        Action::None => (!held || holds) && !fresh && was == now,
        Action::Switch => was.is_some() && streaming && now.is_none(),
        Action::Retire => was == Some(true) && now == Some(false),
    };
    assert!(fine, "the action {:?}: {}", step.action, ctx());
}

#[test]
fn the_reachable_state_walk_holds_every_invariant() {
    walks(false);
}

/// MT-3's part of the walk (MT-1 review F6): a want reopens
/// make-before-break, so every state with a switch's old stream, held or
/// retired, is reached and checked.
#[test]
fn the_switch_walk_holds_every_invariant() {
    walks(true);
}

/// The walk with an open timeout, and without one: then a stream opens at
/// connect, and a connect that overlaps a drain opens it during a pause.
fn walks(switch: bool) {
    for open_timeout in [Some(secs(2)), None] {
        let spec = Spec::default()
            .make_before_break(switch)
            .seed(42)
            .backoff(Backoff {
                base: secs(1),
                cap: secs(4),
                reset_after: secs(6),
            })
            .connect_timeout(Some(secs(2)))
            .open_timeout(open_timeout)
            .stale_after(Some(secs(2)))
            .dead_after(Some(secs(4)));
        walk(&spec);
    }
}

/// A world's key in 128 bits: two SipHash passes, the second salted. A
/// collision would leave one world unexplored; among the walk's few
/// million keys its odds are below 2^-80.
fn fingerprint(key: &impl Hash) -> u128 {
    let mut a = DefaultHasher::new();
    key.hash(&mut a);
    let mut b = DefaultHasher::new();
    0x9e37_79b9_7f4a_7c15_u64.hash(&mut b);
    key.hash(&mut b);
    (u128::from(a.finish()) << 64) | u128::from(b.finish())
}

/// Walks every state `spec`'s machine reaches under the model supervisor.
fn walk(spec: &Spec) {
    let mut start = World {
        m: Machine::new(spec),
        now: Instant::now(),
        fifo: VecDeque::new(),
        stream: 0,
        sink: Gen(0),
        queued: Gen(0),
    };
    start = start
        .feed(Input::Start, Retry::Backoff, Move::Later)
        .remove(0);
    // A world is queued once, when first seen, and kept as its key's
    // fingerprint. A switch walk expands generations and attempts up to 2,
    // not 3: its second stream multiplies the states. Every edge into the
    // bound is still checked.
    let bound: u16 = if spec.make_before_break { 2 } else { 3 };
    let mut seen = HashSet::from([fingerprint(&start.key())]);
    let (mut queue, mut edges) = (VecDeque::from([start]), 0_u64);
    let mut phases = HashSet::new();
    let (mut switches, mut retired) = (0_u64, 0_u64);
    while let Some(world) = queue.pop_front() {
        phases.insert(format!("{:?}", world.m.state.phase()));
        if let Some(old) = world.m.old {
            switches += 1;
            retired += u64::from(!old.held);
        }
        for mv in world.moves() {
            for next in world.clone().apply(mv) {
                edges += 1;
                let small = next.m.state.generation().0 <= u32::from(bound)
                    && next.m.state.attempt() <= bound
                    && next.fifo.len() <= 2;
                if small && seen.insert(fingerprint(&next.key())) {
                    queue.push_back(next);
                }
            }
        }
    }
    eprintln!(
        "the walk, open timeout {:?}, make-before-break {}: {} states, {edges} edges, \
         {switches} in a switch, phases {phases:?}",
        spec.open_timeout,
        spec.make_before_break,
        seen.len()
    );
    if spec.make_before_break {
        assert!(
            switches > 1_000 && retired > 100,
            "control: {switches} states in a switch, {retired} with the old stream retired"
        );
    }
    assert_eq!(phases.len(), 5, "every phase is reached: {phases:?}");
    assert!(
        seen.len() > 1_000,
        "control: the walk explored {} states",
        seen.len()
    );
}

// ---- 2. Every end lands where it should ----

#[test]
fn every_end_class_and_retry_lands_in_its_state() {
    type Drive = fn(&mut Rig) -> Step;
    // Each end, its why, the end `classify` sees, and the generation.
    let ends: [(&str, Why, &str, u32, Drive); 7] = [
        ("refused", Why::Failed, "Refused", 0, |r| {
            r.go(Input::Start);
            r.go(Input::Refused(&Oops))
        }),
        (
            "connect timeout",
            Why::TimedOut,
            "TimedOut(Connect)",
            0,
            |r| {
                r.go(Input::Start);
                r.fire()
            },
        ),
        ("open timeout", Why::TimedOut, "TimedOut(Open)", 0, |r| {
            r.go(Input::Start);
            r.go(Input::Connected);
            r.fire()
        }),
        ("failed", Why::Failed, "Failed", 1, |r| {
            r.live();
            r.go(Input::Failed(&Oops))
        }),
        ("finished", Why::Ended, "Finished", 1, |r| {
            r.live();
            r.go(Input::Finished)
        }),
        ("silent", Why::Silent, "Silent", 1, |r| {
            r.live();
            r.fire()
        }),
        ("protocol", Why::Ended, "", 1, |r| {
            r.live();
            r.go(Input::Ended(r.retry))
        }),
    ];
    let retries = [
        Retry::Backoff,
        Retry::After(secs(3)),
        Retry::Now,
        Retry::Stop(9),
    ];
    for (name, why, end, generation, drive) in ends {
        for retry in retries {
            for offline in [false, true] {
                let spec = Spec::default()
                    .seed(5)
                    .open_timeout(Some(secs(5)))
                    .dead_after(Some(secs(45)));
                let mut r = Rig::new(&spec);
                (r.retry, r.offline) = (retry, offline);
                let step = drive(&mut r);
                let ctx = format!("{name}, {retry:?}, offline {offline}: {step:?}");
                assert_eq!(r.seen.unwrap_or(""), end, "{ctx}");
                let generation = Gen(generation);
                let why = if offline && !end.is_empty() {
                    Why::Offline
                } else {
                    why
                };
                let (state, action, deadline) = match retry {
                    Retry::Stop(c) => (
                        State::new(Phase::Closed, Why::Stopped(c), 0, generation),
                        Action::Drop,
                        None,
                    ),
                    Retry::Now => {
                        let next = State::new(Phase::Reconnecting, why, 1, generation);
                        (next, Action::Reopen, Some(r.now + secs(10)))
                    }
                    Retry::After(d) => (
                        State::new(Phase::Reconnecting, why, 1, generation),
                        Action::Drop,
                        Some(r.now + d),
                    ),
                    _ => {
                        let wait = step.deadline.expect("a wait") - r.now;
                        assert!(wait <= Backoff::default().base, "{ctx}");
                        (
                            State::new(Phase::Reconnecting, why, 1, generation),
                            Action::Drop,
                            step.deadline,
                        )
                    }
                };
                assert_eq!(
                    (step.state, step.action, step.deadline),
                    (state, action, deadline),
                    "{ctx}"
                );
                assert_eq!(r.m.published(), state, "published at once: {ctx}");
            }
        }
    }
}

#[test]
fn now_and_after_zero_are_honoured_only_at_attempt_zero() {
    for protocol in [true, false] {
        let mut r = Rig::new(&Spec::default().seed(11).open_timeout(Some(secs(5))));
        r.retry = Retry::After(Duration::ZERO);
        r.go(Input::Start);
        let mut waited = Duration::ZERO;
        for _ in 0..100 {
            r.go(Input::Connected);
            r.go(Input::Opened(r.now));
            r.go(Input::Item(r.now));
            let step = if protocol {
                r.go(Input::Ended(Retry::Now))
            } else {
                r.go(Input::Finished)
            };
            if step.action == Action::Drop {
                let until = step.deadline.expect("a wait");
                waited += until - r.now;
                r.now = until;
                assert_eq!(r.go(Input::Fired).action, Action::Connect);
            }
        }
        let (mut rng, backoff) = (Rng(11), Backoff::default());
        let expected: Duration = (1..100)
            .map(|attempt| rng.up_to(backoff.ceiling(attempt)))
            .sum();
        assert!(
            expected > secs(100),
            "control: the draws add up to {expected:?}"
        );
        assert!(
            waited >= expected,
            "protocol end {protocol}: waited {waited:?} of {expected:?}"
        );
    }
}

// ---- 3. Backoff ----

#[test]
fn backoff_is_bounded_seeded_and_reset_by_a_healthy_run_and_a_kick() {
    let backoff = Backoff::default();
    let draws = |seed| {
        let mut r = Rig::new(&Spec::default().seed(seed).connect_timeout(None));
        r.go(Input::Start);
        (0..10_000_u16)
            .map(|attempt| {
                let step = r.go(Input::Refused(&Oops));
                let wait = step.deadline.map_or(Duration::ZERO, |until| until - r.now);
                let factor = 1_u32.checked_shl(u32::from(attempt)).unwrap_or(u32::MAX);
                let bound = backoff.cap.min(backoff.base.saturating_mul(factor));
                assert!(wait <= bound, "attempt {attempt}: {wait:?} past {bound:?}");
                if let Some(until) = step.deadline {
                    r.now = until;
                    r.go(Input::Fired);
                }
                wait
            })
            .collect::<Vec<_>>()
    };
    let (first, again, other) = (draws(5), draws(5), draws(6));
    assert_eq!(first, again, "one seed, one series");
    assert_ne!(first, other, "control: another seed, another series");
    assert!(
        first.iter().any(|w| *w > secs(5)),
        "control: the draws reach past half the cap"
    );

    // A healthy run resets the count; one shorter by a nanosecond does not.
    for (live, reset) in [
        (backoff.reset_after, true),
        (backoff.reset_after - Duration::from_nanos(1), false),
    ] {
        let mut r = Rig::new(&Spec::default().seed(3));
        r.retry = Retry::Now;
        r.go(Input::Start);
        r.go(Input::Refused(&Oops));
        let start = r.go(Input::Connected);
        assert_eq!(start.state.attempt(), 1);
        let t = r.now - r.t0;
        // An item late in the run: the run counts from the open.
        r.at(t + live - secs(1));
        r.go(Input::Item(r.now));
        let step = r.at(t + live).go(Input::Finished);
        assert_eq!(
            step.action == Action::Reopen,
            reset,
            "live for {live:?}: {step:?}"
        );
    }

    // A kick resets it; a second kick within `base` does nothing.
    let mut r = Rig::new(&Spec::default().seed(4).connect_timeout(None));
    r.go(Input::Start);
    for _ in 0..3 {
        r.go(Input::Refused(&Oops));
        r.fire();
    }
    let step = r.go(Input::Refused(&Oops));
    assert_eq!(step.state.attempt(), 4);
    let kick = r.go(Input::Kick);
    assert_eq!(
        (kick.state.attempt(), kick.state.why(), kick.action),
        (0, Why::Asked, Action::Connect)
    );
    r.go(Input::Refused(&Oops));
    let t = r.now - r.t0;
    assert_eq!(
        r.at(t + backoff.base / 2).go(Input::Kick).action,
        Action::None,
        "within base"
    );
    assert_eq!(
        r.at(t + backoff.base).go(Input::Kick).action,
        Action::Connect,
        "after base"
    );
}

#[test]
fn a_want_a_close_and_a_stale_run_count_a_healthy_run() {
    let backoff = Backoff::default();
    // A want and a close after a healthy run reset the count; ones a
    // nanosecond short do not.
    for (live, reset) in [
        (backoff.reset_after, true),
        (backoff.reset_after - Duration::from_nanos(1), false),
    ] {
        // Live at attempt 3 for `live`, an item read a second before its end.
        let healthy = || {
            let spec = Spec::default()
                .seed(3)
                .connect_timeout(None)
                .make_before_break(false);
            let mut r = Rig::new(&spec);
            r.go(Input::Start);
            for _ in 0..3 {
                r.go(Input::Refused(&Oops));
                r.fire();
            }
            let open = r.go(Input::Connected);
            assert_eq!((open.state.phase(), open.state.attempt()), (Phase::Live, 3));
            let t = r.now - r.t0;
            r.at(t + live - secs(1));
            r.go(Input::Item(r.now));
            r.at(t + live);
            r
        };
        let attempt = if reset { 0 } else { 3 };
        let mut r = healthy();
        let want = r.go(Input::Want);
        assert_eq!(
            (want.state.attempt(), want.action),
            (attempt, Action::Reopen),
            "live for {live:?}"
        );
        r.retry = Retry::Now;
        let step = r.go(Input::Refused(&Oops));
        assert_eq!(
            step.action == Action::Reopen,
            reset,
            "a want after {live:?} of Live: {step:?}"
        );
        let close = healthy().go(Input::Close);
        assert_eq!(
            (close.state.why(), close.state.attempt()),
            (Why::Cancelled, attempt),
            "a close after {live:?} of Live"
        );
    }

    // A run that went Stale counts too: the stream stayed open.
    let mut r = Rig::new(&Spec::default().seed(3).stale_after(Some(secs(2))));
    r.retry = Retry::Now;
    r.go(Input::Start);
    r.go(Input::Refused(&Oops));
    assert_eq!(r.go(Input::Connected).state.attempt(), 1);
    assert_eq!(r.fire().state.phase(), Phase::Stale);
    let step = r.at(backoff.reset_after).go(Input::Finished);
    assert_eq!(
        step.action,
        Action::Reopen,
        "a Stale run of {:?}",
        backoff.reset_after
    );
}

// ---- 4. Timeouts ----

#[test]
fn timeouts_fire_at_their_limits_and_the_open_one_only_while_reading() {
    let nano = Duration::from_nanos(1);
    let spec = || {
        Spec::default()
            .seed(1)
            .connect_timeout(Some(secs(10)))
            .open_timeout(Some(secs(5)))
    };
    let mut r = Rig::new(&spec());
    assert_eq!(r.go(Input::Start).deadline, Some(r.t0 + secs(10)));
    assert_eq!(r.at(secs(10) - nano).go(Input::Fired).action, Action::None);
    let step = r.at(secs(10)).go(Input::Fired);
    assert_eq!(
        (step.state.why(), r.seen),
        (Why::TimedOut, Some("TimedOut(Connect)"))
    );

    let mut r = Rig::new(&spec());
    r.go(Input::Start);
    assert_eq!(
        r.at(secs(2)).go(Input::Connected).deadline,
        Some(r.t0 + secs(7))
    );
    assert_eq!(r.at(secs(7) - nano).go(Input::Fired).action, Action::None);
    r.at(secs(7)).go(Input::Fired);
    assert_eq!(r.seen, Some("TimedOut(Open)"));

    // Paused from 3 s to 13 s: the open's 5 s end at 15 s.
    let mut r = Rig::new(&spec());
    r.go(Input::Start);
    r.go(Input::Connected);
    assert_eq!(
        r.at(secs(3)).go(Input::Paused).deadline,
        None,
        "no open clock while paused"
    );
    assert_eq!(
        r.at(secs(13)).go(Input::Resumed).deadline,
        Some(r.t0 + secs(15))
    );
    assert_eq!(r.at(secs(15) - nano).go(Input::Fired).action, Action::None);
    assert_eq!(r.at(secs(15)).go(Input::Fired).state.why(), Why::TimedOut);

    // `None` disables each: no connect deadline, and open at connect.
    let mut r = Rig::new(&Spec::default().seed(1).connect_timeout(None));
    assert_eq!(r.go(Input::Start).deadline, None);
    let step = r.at(secs(600)).go(Input::Connected);
    assert_eq!((step.state.phase(), step.deadline), (Phase::Live, None));
}

// ---- 5. Silence, per link ----

#[test]
fn silence_limits_are_per_link() {
    let quick = Spec::default()
        .seed(1)
        .stale_after(Some(secs(2)))
        .dead_after(Some(secs(5)));
    let slow = Spec::default()
        .seed(1)
        .stale_after(Some(secs(20)))
        .dead_after(Some(secs(45)));
    let mut links = [(Rig::new(&quick), 2, 5), (Rig::new(&slow), 20, 45)];
    for (r, stale, dead) in &mut links {
        let (stale, dead) = (secs(*stale), secs(*dead));
        r.live();
        r.at(secs(1));
        r.go(Input::Item(r.now));
        let step = r.fire();
        assert_eq!(
            (step.state.phase(), step.state.why()),
            (Phase::Stale, Why::Silent)
        );
        assert_eq!(r.now, r.t0 + secs(1) + stale, "stale at its limit");
        let step = r.go(Input::Item(r.now));
        assert_eq!(
            (step.state.phase(), step.state.generation()),
            (Phase::Live, Gen(1)),
            "Live on the next item"
        );
        let read = r.now;
        r.fire();
        let step = r.fire();
        assert_eq!(
            (step.state.phase(), step.state.why()),
            (Phase::Reconnecting, Why::Silent)
        );
        assert_eq!(r.now, read + dead, "dead at its limit");
    }

    // A 60 s pause, stale 20 s and dead 45 s: Stale(Paused) at 20 s, no end,
    // Live at the first item read after the pause.
    let mut r = Rig::new(&slow);
    r.live();
    r.go(Input::Paused);
    assert_eq!(
        r.m.deadline(),
        Some(r.t0 + secs(20)),
        "the stale clock counts through the pause"
    );
    while let Some(at) = r.m.deadline().filter(|at| *at <= r.t0 + secs(60)) {
        r.now = at;
        let step = r.go(Input::Fired);
        assert_eq!(
            step.state,
            State::new(Phase::Stale, Why::Paused, 0, Gen(1)),
            "at {:?}",
            at - r.t0
        );
    }
    // The item read at the pause, delivered as it ends.
    let pending = r.t0;
    let step = r.at(secs(60)).go(Input::Item(pending));
    assert_eq!(
        step.state.phase(),
        Phase::Stale,
        "the pending item does not make it Live"
    );
    r.go(Input::Resumed);
    assert_eq!(
        r.m.deadline(),
        Some(r.t0 + secs(105)),
        "dead counts reading only"
    );
    r.at(secs(61));
    let step = r.go(Input::Item(r.now));
    assert_eq!(
        step.state,
        State::new(Phase::Live, Why::None, 0, Gen(1)),
        "Live on the first read"
    );

    // A stream that opens during a pause: the dead clock counts from the
    // open, not from the pause, once the read goes on. Paused at 1 s, a wake
    // at 2 s, open at connect at 10 s, the read on at 30 s: dead at 75 s.
    let mut r = Rig::new(&Spec::default().seed(1).dead_after(Some(secs(45))));
    r.live();
    r.at(secs(1)).go(Input::Paused);
    r.at(secs(2)).go(Input::Woke);
    let open = r.at(secs(10)).go(Input::Connected);
    assert_eq!((open.state.phase(), open.deadline), (Phase::Live, None));
    let step = r.at(secs(30)).go(Input::Resumed);
    assert_eq!(
        step.deadline,
        Some(r.t0 + secs(75)),
        "dead counts reading only"
    );
}

// ---- 6. Controls ----

#[test]
fn kick_woke_and_restart_act_where_they_should() {
    let spec = || {
        Spec::default()
            .seed(2)
            .open_timeout(Some(secs(5)))
            .stale_after(Some(secs(2)))
    };
    // Kick while Live: nothing.
    let mut r = Rig::new(&spec());
    r.live();
    let live = r.m.state();
    assert_eq!(
        (r.go(Input::Kick).action, r.m.state()),
        (Action::None, live)
    );

    // Woke in every phase but Closed: Reconnecting(Woke), attempt 0, at once.
    type Drive = fn(&mut Rig);
    let phases: [(&str, Drive, Action); 5] = [
        (
            "connecting",
            |r| {
                r.go(Input::Start);
            },
            Action::Reopen,
        ),
        (
            "opening",
            |r| {
                r.go(Input::Start);
                r.go(Input::Connected);
            },
            Action::Reopen,
        ),
        (
            "live",
            |r| {
                r.live();
            },
            Action::Reopen,
        ),
        (
            "stale",
            |r| {
                r.live();
                r.fire();
            },
            Action::Reopen,
        ),
        (
            "waiting",
            |r| {
                r.go(Input::Start);
                r.go(Input::Refused(&Oops));
            },
            Action::Connect,
        ),
    ];
    for (name, drive, action) in phases {
        let mut r = Rig::new(&spec());
        drive(&mut r);
        let generation = r.m.state().generation();
        let step = r.go(Input::Woke);
        assert_eq!(
            step.state,
            State::new(Phase::Reconnecting, Why::Woke, 0, generation),
            "{name}"
        );
        assert_eq!(
            (step.action, r.m.published().phase()),
            (action, Phase::Reconnecting),
            "{name}"
        );
    }

    // Closed: a woke and a kick change nothing; a restart reaches Live, and
    // the probe reads Live once the sink took it.
    let mut r = Rig::new(&spec());
    r.retry = Retry::Stop(3);
    r.live();
    let closed = r.go(Input::Finished).state;
    assert_eq!(
        closed,
        State::new(Phase::Closed, Why::Stopped(3), 0, Gen(1))
    );
    for input in [
        Input::Woke,
        Input::Kick,
        Input::Want,
        Input::Close,
        Input::Fired,
    ] {
        let step = r.go(input);
        assert_eq!(
            (step.state, step.action, step.deadline),
            (closed, Action::None, None)
        );
    }
    let restart = r.go(Input::Restart);
    assert_eq!(
        (restart.state.phase(), restart.state.why(), restart.action),
        (Phase::Connecting, Why::Asked, Action::Connect)
    );
    r.go(Input::Connected);
    let live = r.go(Input::Opened(r.now));
    assert_eq!(
        (live.state, r.m.published()),
        (State::new(Phase::Live, Why::None, 0, Gen(2)), live.state)
    );
    // Restart does nothing unless Closed.
    assert_eq!(r.go(Input::Restart).action, Action::None);
    assert_eq!(r.m.state(), live.state);
}

/// Live at attempt 1: one refusal, then an open.
fn live_after_a_retry(r: &mut Rig) {
    r.go(Input::Start);
    r.go(Input::Refused(&Oops));
    r.fire();
    r.go(Input::Connected);
    r.go(Input::Opened(r.now));
}

#[test]
fn want_close_kick_and_restart_act_only_where_they_should() {
    type Drive = fn(&mut Rig);
    let spec = || {
        Spec::default()
            .seed(8)
            .open_timeout(Some(secs(5)))
            .stale_after(Some(secs(2)))
            .make_before_break(false)
    };
    // Each phase, and whether the supervisor holds a connect, an open or a
    // stream there.
    let phases: [(&str, Drive, bool); 6] = [
        ("idle", |_| {}, false),
        (
            "connecting",
            |r| {
                r.go(Input::Start);
            },
            true,
        ),
        (
            "opening",
            |r| {
                r.go(Input::Start);
                r.go(Input::Connected);
            },
            true,
        ),
        ("live", live_after_a_retry, true),
        (
            "stale",
            |r| {
                live_after_a_retry(r);
                r.fire();
            },
            true,
        ),
        (
            "waiting",
            |r| {
                r.go(Input::Start);
                r.go(Input::Refused(&Oops));
            },
            false,
        ),
    ];
    for (name, drive, held) in phases {
        let fresh = || {
            let mut r = Rig::new(&spec());
            drive(&mut r);
            r
        };

        // A want reopens an open stream at once, at its attempt; elsewhere
        // the next open takes it.
        let mut r = fresh();
        let (before, deadline) = (r.m.state(), r.m.deadline());
        let step = r.go(Input::Want);
        if matches!(before.phase(), Phase::Live | Phase::Stale) {
            let want = State::new(Phase::Reconnecting, Why::Want, 1, before.generation());
            assert_eq!(
                (step.state, step.action, step.deadline, r.m.published()),
                (want, Action::Reopen, Some(r.now + secs(10)), want),
                "{name}"
            );
        } else {
            assert_eq!(
                (step.state, step.deliver, step.action, step.deadline),
                (before, None, Action::None, deadline),
                "{name}"
            );
        }

        // A kick acts only in a wait (test 3), a restart only when Closed
        // (test 6).
        for kick in [true, false] {
            if kick && name == "waiting" {
                continue;
            }
            let mut r = fresh();
            let (state, deadline) = (r.m.state(), r.m.deadline());
            let step = r.go(if kick { Input::Kick } else { Input::Restart });
            assert_eq!(
                (step.state, step.action, step.deadline),
                (state, Action::None, deadline),
                "{name}, kick {kick}"
            );
        }

        // A close ends every phase, and drops what the supervisor holds.
        let mut r = fresh();
        let before = r.m.state();
        let step = r.go(Input::Close);
        let closed = State::new(
            Phase::Closed,
            Why::Cancelled,
            before.attempt(),
            before.generation(),
        );
        let action = if held { Action::Drop } else { Action::None };
        assert_eq!(
            (step.state, step.action, step.deadline, r.m.published()),
            (closed, action, None, closed),
            "{name}"
        );
    }
}

// ---- The classifier's context, and `After` ----

/// What `classify` saw of one end: `now`, `attempt` and `live_for`.
type Seen = (Instant, u16, Duration);

/// Feeds `input` to `m` at `now`; `classify` records what it saw and
/// answers `retry`.
fn judged(
    m: &mut Machine,
    now: Instant,
    input: Input<'_, Oops>,
    retry: Retry,
    seen: &mut Vec<Seen>,
) -> Step {
    m.step(now, input, &mut |_, cx: &mut ClassifyCx| {
        seen.push((cx.now(), cx.attempt(), cx.live_for()));
        retry
    })
}

#[test]
fn classify_sees_each_end_and_after_is_bounded() {
    let backoff = Backoff {
        base: secs(1),
        cap: secs(30),
        reset_after: secs(60),
    };
    let spec = || {
        Spec::default()
            .seed(21)
            .backoff(backoff)
            .connect_timeout(None)
    };
    let t0 = Instant::now();
    let start = |m: &mut Machine| m.step(t0, Input::<Oops>::Start, &mut |_, _| unreachable!());

    // A refused connect, a short run and a healthy one, each run with an
    // item read a second before its end: a run counts from its open. The
    // healthy one ends in a stop, at attempt 0.
    let (mut m, mut seen) = (Machine::new(&spec()), Vec::new());
    start(&mut m);
    let mut feed =
        |m: &mut Machine, at: Instant, input, retry| judged(m, at, input, retry, &mut seen);
    feed(&mut m, t0 + secs(1), Input::Refused(&Oops), Retry::Now);
    feed(&mut m, t0 + secs(2), Input::Connected, Retry::Now);
    feed(
        &mut m,
        t0 + secs(21),
        Input::Item(t0 + secs(21)),
        Retry::Now,
    );
    let step = feed(&mut m, t0 + secs(22), Input::Finished, Retry::Backoff);
    let until = step.deadline.expect("a wait");
    feed(&mut m, until, Input::Fired, Retry::Backoff);
    feed(&mut m, until, Input::Connected, Retry::Backoff);
    assert_eq!(m.state().attempt(), 2);
    feed(
        &mut m,
        until + secs(59),
        Input::Item(until + secs(59)),
        Retry::Backoff,
    );
    let closed = feed(&mut m, until + secs(60), Input::Finished, Retry::Stop(1));
    assert_eq!(
        closed.state,
        State::new(Phase::Closed, Why::Stopped(1), 0, Gen(2))
    );
    assert_eq!(
        seen,
        [
            (t0 + secs(1), 0, Duration::ZERO),
            (t0 + secs(22), 1, secs(20)),
            (until + secs(60), 0, secs(60)),
        ]
    );

    // The jitter spreads over `[lo, hi]` and reaches both ends; a range
    // upside down gives its first bound.
    let mut m = Machine::new(&spec());
    start(&mut m);
    let (lo, hi) = (secs(2), secs(3));
    let (mut draws, mut upside_down) = (Vec::new(), None);
    m.step(t0, Input::Refused(&Oops), &mut |_, cx: &mut ClassifyCx| {
        draws.extend((0..1_000).map(|_| cx.jitter(lo, hi)));
        upside_down = Some(cx.jitter(hi, lo));
        Retry::Backoff
    });
    let near = Duration::from_millis(10);
    assert!(draws.iter().all(|d| (lo..=hi).contains(d)), "{draws:?}");
    let (min, max) = (draws.iter().min(), draws.iter().max());
    assert!(
        min.is_some_and(|d| *d < lo + near) && max.is_some_and(|d| *d > hi - near),
        "the draws span {min:?} to {max:?}"
    );
    assert_eq!(upside_down, Some(hi));

    // Past attempt 0 `After` waits the longer of its wait and the draw.
    let mut m = Machine::new(&spec());
    start(&mut m);
    let mut now = t0;
    for _ in 0..5 {
        let step = m.step(now, Input::Refused(&Oops), &mut |_, _| Retry::Backoff);
        now = step.deadline.expect("a wait");
        m.step(now, Input::<Oops>::Fired, &mut |_, _| unreachable!());
    }
    assert_eq!(m.state().attempt(), 5);
    let mut rng = m.rng;
    let draw = rng.up_to(backoff.ceiling(5));
    let step = m.step(now, Input::Refused(&Oops), &mut |_, _| {
        Retry::After(secs(3))
    });
    let wait = step.deadline.expect("a wait") - now;
    assert_eq!(wait, draw.max(secs(3)), "After(3 s) at attempt 5");
    now += wait;
    m.step(now, Input::<Oops>::Fired, &mut |_, _| unreachable!());
    let longer = backoff.cap + secs(10);
    let step = m.step(now, Input::Refused(&Oops), &mut |_, _| Retry::After(longer));
    assert_eq!(
        step.deadline,
        Some(now + longer),
        "an After longer than any draw is waited out"
    );

    // `After` waits a day at most, at attempt 0 and past it.
    let day = Duration::from_hours(24);
    let mut m = Machine::new(&spec());
    start(&mut m);
    let mut now = t0;
    for attempt in [0, 1] {
        assert_eq!(m.state().attempt(), attempt);
        let step = m.step(now, Input::Refused(&Oops), &mut |_, _| {
            Retry::After(day * 2)
        });
        assert_eq!(step.deadline, Some(now + day), "attempt {attempt}");
        now += day;
        m.step(now, Input::<Oops>::Fired, &mut |_, _| unreachable!());
    }
}

/// F-597: `classify`'s context holds a copy of the link's jitter, which
/// the link takes back after it: two ends draw as one generator, the one
/// [`ClassifyCx::at`] with the link's seed draws from.
#[test]
fn the_jitter_draws_on_across_ends() {
    let t0 = Instant::now();
    let mut m = Machine::new(&Spec::default().seed(5).connect_timeout(None));
    m.step(t0, Input::<Oops>::Start, &mut |_, _| unreachable!());
    let wide = |cx: &mut ClassifyCx| cx.jitter(Duration::ZERO, secs(1_000_000));
    let mut draws = Vec::new();
    // At attempt 0 `Now` reconnects with no draw of the link's own; the
    // stop draws none either.
    for retry in [Retry::Now, Retry::Stop(1)] {
        m.step(t0, Input::Refused(&Oops), &mut |_, cx: &mut ClassifyCx| {
            draws.push(wide(cx));
            retry
        });
    }
    assert_eq!(m.state().phase(), Phase::Closed);
    let mut alone = ClassifyCx::at(t0, 0, Duration::ZERO, 5);
    assert_eq!(draws, [wide(&mut alone), wide(&mut alone)]);
    assert_ne!(draws[0], draws[1]);
}

// ---- 7. The packed word ----

#[test]
fn state_packs_every_field_into_one_word() {
    assert_eq!(size_of::<State>(), 8);
    assert_eq!(
        <State as Words>::WORDS,
        1,
        "a Latest<State> takes the one-word path"
    );
    let phases = [
        Phase::Connecting,
        Phase::Live,
        Phase::Stale,
        Phase::Reconnecting,
        Phase::Closed,
    ];
    let whys = [
        Why::None,
        Why::Start,
        Why::Ended,
        Why::Failed,
        Why::TimedOut,
        Why::Silent,
        Why::Paused,
        Why::Offline,
        Why::Asked,
        Why::Want,
        Why::Woke,
        Why::Stopped(0),
        Why::Stopped(1),
        Why::Stopped(u8::MAX),
        Why::Cancelled,
    ];
    let mut words = HashSet::new();
    for phase in phases {
        for why in whys {
            for attempt in [0, 1, 0x8000, u16::MAX] {
                for generation in [0, 1, 0x8000_0000, u32::MAX] {
                    let state = State::new(phase, why, attempt, Gen(generation));
                    let fields = (
                        state.phase(),
                        state.why(),
                        state.attempt(),
                        state.generation(),
                    );
                    assert_eq!(fields, (phase, why, attempt, Gen(generation)));
                    assert_eq!(State::from_word(state.to_word()), state);
                    assert_eq!(
                        state
                            .with_generation(Gen(7))
                            .with_generation(Gen(generation)),
                        state
                    );
                    assert_eq!(state.is_live(), phase == Phase::Live);
                    words.insert(state.to_word());
                }
            }
        }
    }
    assert_eq!(words.len(), 5 * 15 * 4 * 4, "every state its own word");
    let changes = Changes::new(4, || {});
    let (_cell, mut tx) = Latest::new(
        &changes,
        State::new(Phase::Connecting, Why::Start, 0, Gen(0)),
    );
    assert!(
        tx.store(State::new(Phase::Live, Why::None, 0, Gen(1))),
        "a Latest<State> stores"
    );
}

// ---- MT-3: the switch (make-before-break) ----

/// A switch's spec: an open timeout of 5 s, stale at 3 s, dead at 4 s.
fn switch_spec() -> Spec {
    Spec::default()
        .seed(11)
        .open_timeout(Some(secs(5)))
        .stale_after(Some(secs(3)))
        .dead_after(Some(secs(4)))
}

/// Live at generation 1 at t = 0, then a want at 1 s: the new open
/// connects while the old stream is held.
fn switching(r: &mut Rig) -> State {
    r.live();
    let live = r.m.state();
    r.at(secs(1)).go(Input::Want);
    live
}

#[test]
fn a_switch_keeps_the_old_stream_until_the_new_one_opens() {
    let mut r = Rig::new(&switch_spec());
    r.live();
    let live = r.m.state();
    let want = r.at(secs(1)).go(Input::Want);
    assert_eq!(
        (want.state, want.deliver, want.publish, want.action),
        (live, None, None, Action::Connect),
        "the want changes nothing the sink or the probe sees"
    );
    assert!(r.m.switching());
    // The old stream's clocks run: stale at 3 s past its last item.
    assert_eq!(want.deadline, Some(r.t0 + secs(3)));
    let item = r.item_at(secs(2));
    assert_eq!((item.state, item.deadline), (live, Some(r.t0 + secs(5))));
    // The new stream connects, then its open item switches at once.
    let connected = r.go(Input::Connected);
    assert_eq!((connected.action, connected.deliver), (Action::None, None));
    r.at(secs(3));
    let open = r.go(Input::Opened(r.now));
    let next = State::new(Phase::Live, Why::None, 0, Gen(2));
    assert_eq!(
        (open.action, open.deliver, r.m.published()),
        (Action::Switch, Some(next), next),
        "the old stream drops; Live{{2}} goes to the sink, then the probe"
    );
    assert!(!r.m.switching());
    // The new stream's clocks count from its open.
    assert_eq!(open.deadline, Some(r.t0 + secs(6)));

    // Without an open timeout the switch is at the connect.
    let mut r = Rig::new(&Spec::default().seed(11));
    r.live();
    assert_eq!(r.go(Input::Want).action, Action::Connect);
    let step = r.go(Input::Connected);
    assert_eq!(
        (step.action, step.state.generation()),
        (Action::Switch, Gen(2))
    );

    // Control: off, a want drops the stream at once.
    let mut r = Rig::new(&switch_spec().make_before_break(false));
    r.live();
    let step = r.go(Input::Want);
    assert_eq!(
        (step.action, step.state.phase(), step.state.why()),
        (Action::Reopen, Phase::Reconnecting, Why::Want)
    );
}

#[test]
fn every_mid_switch_case_lands_where_it_should() {
    let fresh = || {
        let mut r = Rig::new(&switch_spec());
        let live = switching(&mut r);
        (r, live)
    };

    // An old NewGen raises the generation; the new stream opens at the
    // next one.
    let (mut r, _) = fresh();
    let step = r.go(Input::NewGen);
    assert_eq!(step.state, State::new(Phase::Live, Why::None, 0, Gen(2)));
    assert!(r.m.switching());
    r.go(Input::Connected);
    let open = r.go(Input::Opened(r.now));
    assert_eq!(
        (open.action, open.state.generation()),
        (Action::Switch, Gen(3))
    );

    // An old stop closes the link and drops the new open.
    let (mut r, _) = fresh();
    let step = r.go(Input::OldEnded(Some(Retry::Stop(5))));
    assert_eq!(
        (step.state, step.action),
        (
            State::new(Phase::Closed, Why::Stopped(5), 0, Gen(1)),
            Action::Drop
        )
    );
    assert!(!r.m.switching());

    // Any other old end retires the old stream, with no classify: Live
    // stays, and the stale clock counts from its last item.
    for given in [None, Some(Retry::Now), Some(Retry::Backoff)] {
        let (mut r, live) = fresh();
        r.item_at(secs(2));
        let step = r.go(Input::OldEnded(given));
        assert_eq!(
            (step.state, step.action, step.deliver, r.seen),
            (live, Action::Retire, None, None),
            "{given:?}"
        );
        // Items of the retired stream no longer count.
        r.item_at(secs(3));
        assert_eq!(r.m.deadline(), Some(r.t0 + secs(5)), "{given:?}");
        let stale = r.fire();
        assert_eq!(
            stale.state,
            State::new(Phase::Stale, Why::Silent, 0, Gen(1)),
            "{given:?}"
        );
        r.go(Input::Connected);
        let open = r.go(Input::Opened(r.now));
        assert_eq!(
            (open.action, open.state.generation()),
            (Action::Switch, Gen(2))
        );
    }

    // The old stream's dead clock retires it the same way.
    let (mut r, live) = fresh();
    r.go(Input::Connected);
    let stale = r.fire();
    assert_eq!(stale.state.phase(), Phase::Stale);
    let dead = r.fire();
    assert_eq!(
        (dead.action, dead.state.phase(), r.seen, r.now - r.t0),
        (Action::Retire, Phase::Stale, None, secs(4))
    );
    let _ = live;

    // A kick, a restart and a want do nothing.
    for input in [Input::Kick, Input::Restart, Input::Want] {
        let (mut r, live) = fresh();
        let deadline = r.m.deadline();
        let step = r.go(input);
        assert_eq!(
            (step.state, step.action, step.deadline),
            (live, Action::None, deadline)
        );
        assert!(r.m.switching());
    }

    // A wake drops both streams and reconnects once, at attempt 0.
    let (mut r, _) = fresh();
    let step = r.go(Input::Woke);
    assert_eq!(
        (step.state, step.action, r.m.published().why()),
        (
            State::new(Phase::Reconnecting, Why::Woke, 0, Gen(1)),
            Action::Reopen,
            Why::Woke
        )
    );
    assert!(!r.m.switching());

    // A close drops both.
    let (mut r, _) = fresh();
    let step = r.go(Input::Close);
    assert_eq!(
        (step.state.why(), step.action),
        (Why::Cancelled, Action::Drop)
    );
    assert!(!r.m.switching());
}

#[test]
fn a_failed_new_open_drops_the_old_stream_and_is_classified() {
    type Fail = fn(&mut Rig) -> Step;
    let fails: [(&str, &str, Why, Fail); 6] = [
        ("refused", "Refused", Why::Failed, |r| {
            r.go(Input::Refused(&Oops))
        }),
        ("connect timeout", "TimedOut(Connect)", Why::TimedOut, |r| {
            r.go(Input::Item(r.now));
            r.item_at(secs(10));
            r.at(secs(11)).go(Input::Fired)
        }),
        ("open timeout", "TimedOut(Open)", Why::TimedOut, |r| {
            r.go(Input::Connected);
            r.item_at(secs(2));
            r.item_at(secs(5));
            r.at(secs(6)).go(Input::Fired)
        }),
        ("failed", "Failed", Why::Failed, |r| {
            r.go(Input::Connected);
            r.go(Input::Failed(&Oops))
        }),
        ("finished", "Finished", Why::Ended, |r| {
            r.go(Input::Connected);
            r.go(Input::Finished)
        }),
        ("ended by its opening", "", Why::Ended, |r| {
            r.go(Input::Connected);
            r.go(Input::Ended(Retry::Backoff))
        }),
    ];
    for (name, seen, why, fail) in fails {
        let mut r = Rig::new(&switch_spec());
        switching(&mut r);
        let step = fail(&mut r);
        assert_eq!(r.seen.unwrap_or(""), seen, "{name}");
        assert_eq!(
            (step.state.phase(), step.state.why(), step.state.attempt()),
            (Phase::Reconnecting, why, 1),
            "{name}"
        );
        assert_eq!(step.action, Action::Drop, "{name}: both dropped, a wait");
        assert!(!r.m.switching(), "{name}");
    }
    // The failure's own retry applies: `Now` at attempt 0 reopens at once.
    let mut r = Rig::new(&switch_spec());
    r.retry = Retry::Now;
    switching(&mut r);
    let step = r.go(Input::Refused(&Oops));
    assert_eq!(step.action, Action::Reopen);
}

/// R2-3 (MT-1 re-review), as ruled: the run counts from the first open
/// after the last judged end, and a want's reopen keeps it, either way.
/// Live at attempt 5, a want every 50 s (each reopen opening at once),
/// then a failure: past `reset_after` from the first open it is the first
/// end after a healthy run (attempt 0, `Now` honoured); a nanosecond short
/// it is not.
#[test]
fn a_want_keeps_the_run() {
    let reset_after = Backoff::default().reset_after;
    for switch in [false, true] {
        for (failed_at, reset) in [
            (reset_after, true),
            (reset_after - Duration::from_nanos(1), false),
        ] {
            let spec = Spec::default()
                .seed(9)
                .connect_timeout(None)
                .make_before_break(switch);
            let mut r = Rig::new(&spec);
            r.go(Input::Start);
            for _ in 0..5 {
                r.go(Input::Refused(&Oops));
                r.fire();
            }
            let open = r.go(Input::Connected);
            assert_eq!(open.state.attempt(), 5);
            let t = r.now - r.t0;
            for want_at in [secs(25), secs(50)] {
                r.at(t + want_at).go(Input::Want);
                let reopened = r.go(Input::Connected);
                assert!(reopened.state.is_live(), "switch {switch}");
            }
            r.retry = Retry::Now;
            let step = r.at(t + failed_at).go(Input::Failed(&Oops));
            let attempt = if reset { 1 } else { 6 };
            assert_eq!(
                (step.state.attempt(), step.action == Action::Reopen),
                (attempt, reset),
                "switch {switch}, failed {failed_at:?} after the first open"
            );
        }
    }
}

/// A want after a healthy run opens at attempt 0, switch or break: the
/// request and the new Live carry the run's reset; a nanosecond short,
/// the outage's attempt.
#[test]
fn a_want_after_a_healthy_run_opens_at_attempt_0() {
    let reset_after = Backoff::default().reset_after;
    for switch in [false, true] {
        for (want_at, attempt) in [(reset_after, 0), (reset_after - Duration::from_nanos(1), 5)] {
            let spec = Spec::default()
                .seed(9)
                .connect_timeout(None)
                .make_before_break(switch);
            let mut r = Rig::new(&spec);
            r.go(Input::Start);
            for _ in 0..5 {
                r.go(Input::Refused(&Oops));
                r.fire();
            }
            let open = r.go(Input::Connected);
            assert_eq!(open.state.attempt(), 5);
            let t = r.now - r.t0;
            r.at(t + want_at).go(Input::Want);
            let ctx = format!("switch {switch}, want at {want_at:?}");
            assert_eq!(r.m.attempt(), attempt, "the request's: {ctx}");
            let reopened = r.go(Input::Connected);
            assert!(reopened.state.is_live(), "{ctx}");
            assert_eq!(reopened.state.attempt(), attempt, "the Live's: {ctx}");
        }
    }
}
