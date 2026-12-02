//! The link's state machine as pure code (MT-D1 §3.2, §6 "MT-1"), and the
//! values it is configured and answered with.
//!
//! [`Machine`] takes one [`Input`] at a time with the time it happened and
//! returns a [`Step`]: the next state, the word to publish, the state to
//! queue for the ordered sink, the [`Action`] and the next deadline. It
//! reads no clock, starts no task and holds no stream: the supervisor
//! (MT-2) does what the step says and feeds back what happened.
//!
//! **The published word** (the probe's and the `Latest`'s) follows §3.2: a
//! state that is not Live is published at once; a Live state only once the
//! ordered sink took it ([`Input::Delivered`]) and only while it is still
//! the machine's state, so a Live another state overtook while it waited
//! reaches the sink alone. Every published word carries the newest
//! generation the sink took, never one the sink has not seen.
//!
//! **The switch** (make-before-break, KA4, §3.2 "Want changes"): a want
//! on an open stream keeps that stream, the old one, read and delivered
//! while a new open connects; [`Doing`] is then the new open's connect or
//! open, and [`Old`] holds the old stream's clocks. At the new stream's
//! open the old one drops and the next generation is Live, all in one
//! step. While the switch runs, [`Input::Item`] and [`Input::NewGen`] are
//! the old stream's, and [`Input::OldEnded`] ends it: a stop closes the
//! link, any other end retires it with no `classify`, and the state keeps
//! its Live while the stale clock counts from the old stream's last item.
//! [`Input::Connected`], [`Input::Opened`], [`Input::Refused`] and the
//! stream ends are the new open's; any end of it drops both streams and is
//! judged as an end of the link's stream. Within a switch a kick, a
//! restart and a want do nothing (the supervisor holds the want until the
//! switch ends); a wake drops both streams and reconnects once.

use std::hash::{BuildHasher, RandomState};
use std::time::{Duration, Instant};

use kui_core::cells::LatestTx;

use super::state::{Gen, Phase, State, Why};

/// The longest wait a [`Retry::After`] gives: one day.
const LONGEST_WAIT: Duration = Duration::from_hours(24);

/// What follows an end. The protocol decides it; the link times it.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Retry {
    /// Wait a backoff draw, then open again.
    Backoff,
    /// Wait this long (at most a day), then open again. Taken as given
    /// only at attempt 0; past it the link waits the longer of this and the
    /// attempt's backoff draw.
    After(Duration),
    /// Open again at once. Only at attempt 0, the first end after a healthy
    /// run; past it the link waits the attempt's backoff draw.
    Now,
    /// Stop: the link is Closed with this code until it is restarted.
    Stop(u8),
}

/// Which part of an open took too long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The connect: the transport has not given a stream.
    Connect,
    /// The open: the stream gave no item the protocol took as open.
    Open,
}

/// How a stream, or an open, ended: what the protocol's `classify` judges.
#[derive(Debug)]
pub enum End<'a, E> {
    /// The connect failed with this error.
    Refused(&'a E),
    /// The stream failed with this error.
    Failed(&'a E),
    /// The stream finished.
    Finished,
    /// A connect or an open took longer than its timeout.
    TimedOut(Stage),
    /// No item was read for `dead_after` of reading.
    Silent,
}

/// What `classify` knows of an end besides the end itself. A link makes
/// one per end it classifies; [`Self::at`] makes one for testing a
/// protocol's `classify` without a link.
#[derive(Debug)]
pub struct ClassifyCx {
    now: Instant,
    attempt: u16,
    live_for: Duration,
    rng: Rng,
    offline: bool,
}

impl ClassifyCx {
    /// A context for an end at `now` of attempt `attempt`, after
    /// `live_for` open, its [`Self::jitter`] drawn from `seed` (as from
    /// [`Spec::seed`], though a link's draws also advance with its
    /// backoff), not marked offline.
    pub fn at(now: Instant, attempt: u16, live_for: Duration, seed: u64) -> Self {
        Self {
            now,
            attempt,
            live_for,
            rng: Rng(seed),
            offline: false,
        }
    }

    /// When the end happened.
    pub fn now(&self) -> Instant {
        self.now
    }

    /// The attempt that ended: 0 for the first end after a healthy run.
    pub fn attempt(&self) -> u16 {
        self.attempt
    }

    /// How long the ended stream was open; zero for an open that failed.
    pub fn live_for(&self) -> Duration {
        self.live_for
    }

    /// A duration drawn uniformly from `[lo, hi]` with the link's seed
    /// (`lo` when `hi` is below it), for a protocol's own spread.
    pub fn jitter(&mut self, lo: Duration, hi: Duration) -> Duration {
        lo + self.rng.up_to(hi.saturating_sub(lo))
    }

    /// The host looks offline: the link's next state says
    /// [`Why::Offline`]. The retry is timed as usual.
    pub fn offline(&mut self) {
        self.offline = true;
    }

    /// True once [`Self::offline`] marked the end.
    pub fn is_offline(&self) -> bool {
        self.offline
    }
}

/// The wait between opens: full jitter, `[0, min(cap, base·2^attempt)]`.
///
/// A zero `base` makes the first 32 retries immediate; past them the
/// ceiling is `cap`. A zero `reset_after` takes every end of an open
/// stream as the first after a healthy run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Backoff {
    /// The first attempt's ceiling, and the shortest time between two
    /// kicks that count.
    pub base: Duration,
    /// The largest ceiling.
    pub cap: Duration,
    /// How long a run must last for its end to count as the first after
    /// a healthy run (attempt 0). A run counts from its first open; a
    /// want's reopen keeps it.
    pub reset_after: Duration,
}

impl Backoff {
    /// The ceiling of attempt `attempt`'s draw: `min(cap, base·2^attempt)`.
    pub(crate) fn ceiling(&self, attempt: u16) -> Duration {
        1_u32
            .checked_shl(u32::from(attempt))
            .and_then(|factor| self.base.checked_mul(factor))
            .map_or(self.cap, |wait| wait.min(self.cap))
    }
}

impl Default for Backoff {
    /// 250 ms to 10 s, reset after 60 s of Live (k-design Q12).
    fn default() -> Self {
        Self {
            base: Duration::from_millis(250),
            cap: Duration::from_secs(10),
            reset_after: Duration::from_mins(1),
        }
    }
}

/// A link's limits and options. Each timeout and silence limit is per link
/// and off with `None`.
#[non_exhaustive]
#[derive(Debug)]
pub struct Spec {
    /// The wait between opens.
    pub backoff: Backoff,
    /// The seed of the link's jitter. The default draws one per spec, so
    /// two links (or two clients) do not retry in step.
    pub seed: u64,
    /// How long a connect may take. Default 10 s.
    pub connect_timeout: Option<Duration>,
    /// How long a connected stream may take, counting only while the link
    /// reads, to give an item the protocol takes as open. `None` (the
    /// default) counts the stream as open at connect.
    pub open_timeout: Option<Duration>,
    /// How long the link may go without reading an item before it is
    /// Stale, whether or not the read is paused. Also bounds Live while a
    /// full sink holds the read. Default off.
    pub stale_after: Option<Duration>,
    /// How long the link may read without an item before it drops the
    /// stream and reconnects. A paused read does not count. Default off: a
    /// half-open connection is then found only by the transport's
    /// keepalive.
    pub dead_after: Option<Duration>,
    /// How long the link's task has after its owner drops it before the
    /// runtime ends it. Default 250 ms.
    pub close_grace: Duration,
    /// A want on an open stream switches make-before-break: the old
    /// stream is still read and delivered while the new one opens, and
    /// drops at its open. Off, the old stream drops at the want
    /// (break-before-make), for a server that refuses a client's second
    /// stream. Default on.
    ///
    /// The sink sees no gap when the open is an item
    /// ([`Self::open_timeout`] set): the old stream is read until the new
    /// one's first item. Without an open timeout the new stream opens at
    /// its connect, the old one drops there, and the sink waits for the
    /// new stream's first item as after a break.
    ///
    /// If the old stream ends during the switch, the link stays Live with
    /// no stream until the new one opens or fails, and a press guard
    /// reading the probe passes meanwhile. The connect timeout bounds
    /// that, then the open timeout, which counts only while the new stream
    /// is read (not while a full sink holds the read). `stale_after` ends
    /// the Live sooner, though no stream is read until the open or its
    /// failure. With none of them set the wait is unbounded.
    pub make_before_break: bool,
    /// The optional `Latest` the published word is stored to as well as
    /// the probe: for lights, never for a press guard (it carries no wake
    /// mark). Set with [`Self::publish`].
    publish: Option<LatestTx<State>>,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            backoff: Backoff::default(),
            seed: RandomState::new().hash_one(0_u8),
            connect_timeout: Some(Duration::from_secs(10)),
            open_timeout: None,
            stale_after: None,
            dead_after: None,
            close_grace: Duration::from_millis(250),
            make_before_break: true,
            publish: None,
        }
    }
}

impl Spec {
    /// Sets [`Self::backoff`].
    pub fn backoff(mut self, backoff: Backoff) -> Self {
        self.backoff = backoff;
        self
    }

    /// Sets [`Self::seed`].
    pub fn seed(mut self, seed: u64) -> Self {
        self.seed = seed;
        self
    }

    /// Sets [`Self::connect_timeout`].
    pub fn connect_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.connect_timeout = timeout;
        self
    }

    /// Sets [`Self::open_timeout`].
    pub fn open_timeout(mut self, timeout: Option<Duration>) -> Self {
        self.open_timeout = timeout;
        self
    }

    /// Sets [`Self::stale_after`].
    pub fn stale_after(mut self, limit: Option<Duration>) -> Self {
        self.stale_after = limit;
        self
    }

    /// Sets [`Self::dead_after`].
    pub fn dead_after(mut self, limit: Option<Duration>) -> Self {
        self.dead_after = limit;
        self
    }

    /// Sets [`Self::close_grace`].
    pub fn close_grace(mut self, grace: Duration) -> Self {
        self.close_grace = grace;
        self
    }

    /// Sets [`Self::make_before_break`].
    pub fn make_before_break(mut self, on: bool) -> Self {
        self.make_before_break = on;
        self
    }

    /// Also stores the published word to `tx`. Create its `Latest` with
    /// [`State::START`].
    pub fn publish(mut self, tx: LatestTx<State>) -> Self {
        self.publish = Some(tx);
        self
    }

    /// The `Latest`'s end, for the link's task.
    pub(crate) fn take_publish(&mut self) -> Option<LatestTx<State>> {
        self.publish.take()
    }
}

/// The link's jitter: SplitMix64 from the spec's seed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A duration drawn uniformly from `[0, max]`, to the nanosecond.
    fn up_to(&mut self, max: Duration) -> Duration {
        let span = u128::from(u64::try_from(max.as_nanos()).unwrap_or(u64::MAX)) + 1;
        Duration::from_nanos(((u128::from(self.next()) * span) >> 64) as u64)
    }
}

/// What the supervisor does now, besides waiting for its timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    /// Nothing.
    None,
    /// Start an open: a request with the newest want, then a connect.
    Connect,
    /// Drop the stream, or the open in flight: a wait follows, or Closed.
    Drop,
    /// Drop the stream, or the open in flight, and start an open at once.
    Reopen,
    /// The switch's new stream opened: drop the old stream (if still
    /// held); the new one is the link's stream now.
    Switch,
    /// The switch's old stream ended: drop it; the new open goes on.
    Retire,
}

/// What one input did. The supervisor reads `publish`, `deliver` and
/// `action`, and the timer from [`Machine::deadline`]; `state` and
/// `deadline` are the tests'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Step {
    /// The machine's state after the input.
    #[cfg(test)]
    pub(crate) state: State,
    /// The word the probe and the `Latest` hold now, when it changed.
    pub(crate) publish: Option<State>,
    /// The state to queue for the ordered sink, when the state changed.
    pub(crate) deliver: Option<State>,
    /// What to do now.
    pub(crate) action: Action,
    /// When to feed [`Input::Fired`] next; `None`, never.
    #[cfg(test)]
    pub(crate) deadline: Option<Instant>,
}

/// What happened. Each comes with the time it happened (the step's `now`);
/// an input that does not apply where the machine is changes nothing.
#[derive(Debug)]
pub(crate) enum Input<'a, E> {
    /// The link starts: its first open.
    Start,
    /// The connect gave a stream.
    Connected,
    /// The connect failed.
    Refused(&'a E),
    /// The protocol took the item read at this time as the stream's open.
    Opened(Instant),
    /// The item read at this time was delivered: at once, or, while the
    /// read is paused, the pending one. Only an item of the current stream.
    Item(Instant),
    /// The stream failed.
    Failed(&'a E),
    /// The stream finished.
    Finished,
    /// The protocol ended the stream, with its own retry (no `classify`).
    Ended(Retry),
    /// The protocol started a new generation on the stream.
    NewGen,
    /// The read stopped: something waits for a sink.
    Paused,
    /// The read goes on: nothing waits. A pending item's `Item` comes
    /// before it: an `Item` with the read running makes a Stale link Live,
    /// which a pending item's delivery must not.
    Resumed,
    /// The timer fired.
    Fired,
    /// The app's kick: a wait ends now (at most once per backoff base).
    Kick,
    /// The host woke from sleep.
    Woke,
    /// The app restarts a Closed link.
    Restart,
    /// A new want: an open stream reopens. Elsewhere the next open takes
    /// it; the supervisor feeds a want that came during an open once the
    /// open ends.
    Want,
    /// The link's owner closed it.
    Close,
    /// The ordered sink took this state (or is gone).
    Delivered(State),
    /// During a switch, the old stream ended: `Some` with the protocol's
    /// retry when the protocol ended it, `None` when it failed or
    /// finished. A stop closes the link; any other end retires the old
    /// stream with no `classify`.
    OldEnded(Option<Retry>),
}

/// How the stream that ends was judged.
enum How<'a, E> {
    /// The protocol gave the retry.
    Given(Retry),
    /// `classify` judges this end.
    Classify(End<'a, E>),
}

/// What the machine is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Doing {
    /// Not started.
    Idle,
    /// A backoff wait, until this time.
    Wait { until: Instant },
    /// A connect is in flight, with its deadline.
    Connect { deadline: Option<Instant> },
    /// Connected; the open's clock counts from `base` while the read runs.
    Open { base: Instant },
    /// A stream is open (Live or Stale).
    Stream(Stream),
    /// Closed.
    Closed,
}

/// A switch's old stream: its clocks, kept after it ends for the stale
/// clock, and the attempt the new open requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Old {
    stream: Stream,
    /// The old stream is still held and read; false once it ended.
    held: bool,
    /// The attempt the switch's open requests and its Live carries.
    attempt: u16,
}

/// An open stream's clocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Stream {
    /// When it opened.
    opened: Instant,
    /// When its newest delivered item was read: the stale clock's base.
    read: Instant,
    /// The dead clock's base: `read`, moved later by every pause since.
    dead_base: Instant,
}

/// The [`Spec`]'s fields the machine reads.
#[derive(Clone, Copy, Debug)]
struct Limits {
    backoff: Backoff,
    make_before_break: bool,
    connect_timeout: Option<Duration>,
    open_timeout: Option<Duration>,
    stale_after: Option<Duration>,
    dead_after: Option<Duration>,
}

/// The link's state machine (MT-D1 §3.2): pure, one input at a time.
#[derive(Clone, Debug)]
pub(crate) struct Machine {
    limits: Limits,
    rng: Rng,
    /// The machine's state; its gen is the newest generation it made.
    state: State,
    /// The word the probe holds.
    published: State,
    /// The newest generation the ordered sink took.
    delivered: Gen,
    doing: Doing,
    /// During a switch, the old stream; `doing` is the new open's connect
    /// or open.
    old: Option<Old>,
    /// When the current run began: the first open after the last end the
    /// protocol or `classify` judged (or a wake or a close). A want's
    /// reopen, either way, keeps it, so the new stream inherits the run.
    run: Option<Instant>,
    /// Since when the read is paused.
    paused: Option<Instant>,
    /// The last kick that counted.
    last_kick: Option<Instant>,
}

impl Machine {
    /// A machine for `spec`, not started: `Connecting(Start)`, generation 0.
    pub(crate) fn new(spec: &Spec) -> Self {
        let start = State::new(Phase::Connecting, Why::Start, 0, Gen(0));
        Self {
            limits: Limits {
                backoff: spec.backoff,
                make_before_break: spec.make_before_break,
                connect_timeout: spec.connect_timeout,
                open_timeout: spec.open_timeout,
                stale_after: spec.stale_after,
                dead_after: spec.dead_after,
            },
            rng: Rng(spec.seed),
            state: start,
            published: start,
            delivered: Gen(0),
            doing: Doing::Idle,
            old: None,
            run: None,
            paused: None,
            last_kick: None,
        }
    }

    /// The machine's state.
    pub(crate) fn state(&self) -> State {
        self.state
    }

    /// The word the probe holds (the supervisor reads it off each step).
    #[cfg(test)]
    pub(crate) const fn published(&self) -> State {
        self.published
    }

    /// Takes `input`, which happened at `now`. `classify` judges an end
    /// the protocol did not judge itself.
    pub(crate) fn step<E>(
        &mut self,
        now: Instant,
        input: Input<'_, E>,
        classify: &mut impl FnMut(End<'_, E>, &mut ClassifyCx) -> Retry,
    ) -> Step {
        let before = self.state;
        let published = self.published;
        let action = match input {
            Input::Start | Input::Connected | Input::Opened(_) | Input::NewGen | Input::Item(_) => {
                self.stream_input(now, &input)
            }
            Input::Refused(error) if matches!(self.doing, Doing::Connect { .. }) => {
                let how = How::Classify(End::Refused(error));
                self.end(now, Why::Failed, how, classify)
            }
            Input::Failed(error) if self.reading() => self.end(
                now,
                Why::Failed,
                How::Classify(End::Failed(error)),
                classify,
            ),
            Input::Finished if self.reading() => {
                self.end(now, Why::Ended, How::Classify(End::Finished), classify)
            }
            Input::Ended(retry) if self.reading() => {
                self.end(now, Why::Ended, How::Given(retry), classify)
            }
            Input::Paused => {
                self.paused = self.paused.or(Some(now));
                Action::None
            }
            Input::Resumed => {
                self.resume(now);
                Action::None
            }
            Input::Fired => self.fire(now, classify),
            Input::Kick | Input::Woke | Input::Restart | Input::Want | Input::Close => {
                self.control(now, &input)
            }
            Input::Delivered(state) => {
                self.delivered(state);
                Action::None
            }
            Input::OldEnded(given) if self.old.is_some_and(|old| old.held) => match given {
                Some(retry @ Retry::Stop(_)) => {
                    self.end(now, Why::Ended, How::Given(retry), classify)
                }
                _ => self.retire(),
            },
            Input::Refused(_)
            | Input::Failed(_)
            | Input::Finished
            | Input::Ended(_)
            | Input::OldEnded(_) => Action::None,
        };
        let deliver = (self.state != before).then_some(self.state);
        if deliver.is_some() && !self.state.is_live() {
            self.published = self.state.with_generation(self.delivered);
        }
        Step {
            #[cfg(test)]
            state: self.state,
            publish: (self.published != published).then_some(self.published),
            deliver,
            action,
            #[cfg(test)]
            deadline: self.deadline(),
        }
    }

    /// `Start`, `Connected`, `Opened`, `NewGen` and `Item`.
    fn stream_input<E>(&mut self, now: Instant, input: &Input<'_, E>) -> Action {
        match (input, self.doing) {
            (Input::Start, Doing::Idle) => return self.connect(now),
            (Input::Connected, Doing::Connect { .. }) => match self.limits.open_timeout {
                Some(_) => self.doing = Doing::Open { base: now },
                None => return self.open(now),
            },
            (Input::Opened(at), Doing::Open { .. }) => return self.open(*at),
            (Input::NewGen, _) if self.delivering() => {
                self.state = self.with(Phase::Live, Why::None, self.state.generation().next());
            }
            (Input::Item(at), Doing::Stream(mut stream)) => {
                self.read(&mut stream, *at);
                self.doing = Doing::Stream(stream);
            }
            (Input::Item(at), _) => {
                if let Some(mut old) = self.old.filter(|old| old.held) {
                    self.read(&mut old.stream, *at);
                    self.old = Some(old);
                }
            }
            _ => {}
        }
        Action::None
    }

    /// The stream that delivers (the link's, or a switch's old one) read
    /// an item at `at`, now delivered.
    fn read(&mut self, stream: &mut Stream, at: Instant) {
        stream.read = at;
        stream.dead_base = at;
        // An item read with the read running makes a Stale link Live; a
        // pending one delivered after a pause does not.
        if self.paused.is_none() && self.state.phase() == Phase::Stale {
            self.state = self.with(Phase::Live, Why::None, self.state.generation());
        }
    }

    /// `Kick`, `Woke`, `Restart`, `Want` and `Close`.
    fn control<E>(&mut self, now: Instant, input: &Input<'_, E>) -> Action {
        let generation = self.state.generation();
        match (input, self.doing) {
            (Input::Kick, Doing::Wait { .. }) => {
                let base = self.limits.backoff.base;
                if self
                    .last_kick
                    .is_some_and(|last| now.saturating_duration_since(last) < base)
                {
                    return Action::None;
                }
                self.last_kick = Some(now);
                self.state = State::new(Phase::Reconnecting, Why::Asked, 0, generation);
                self.connect(now)
            }
            (Input::Woke, doing) if !matches!(doing, Doing::Idle | Doing::Closed) => {
                self.state = State::new(Phase::Reconnecting, Why::Woke, 0, generation);
                self.run = None;
                self.connect(now)
            }
            (Input::Restart, Doing::Closed) => {
                self.state = State::new(Phase::Connecting, Why::Asked, 0, generation);
                self.connect(now)
            }
            (Input::Want, Doing::Stream(stream)) if self.limits.make_before_break => {
                // The old stream stays held and read; the state keeps its
                // Live (or Stale) until the new stream opens.
                let attempt = self.attempt_at(now);
                self.doing = Doing::Connect {
                    deadline: after(now, self.limits.connect_timeout),
                };
                self.old = Some(Old {
                    stream,
                    held: true,
                    attempt,
                });
                Action::Connect
            }
            (Input::Want, Doing::Stream(_)) => {
                let attempt = self.attempt_at(now);
                self.state = State::new(Phase::Reconnecting, Why::Want, attempt, generation);
                self.connect(now)
            }
            (Input::Close, doing) if doing != Doing::Closed => {
                let action = if self.holds() {
                    Action::Drop
                } else {
                    Action::None
                };
                let attempt = self.attempt_at(now);
                self.state = State::new(Phase::Closed, Why::Cancelled, attempt, generation);
                self.doing = Doing::Closed;
                self.old = None;
                self.run = None;
                action
            }
            _ => Action::None,
        }
    }

    /// The state with this phase, why and gen, at the current attempt.
    fn with(&self, phase: Phase, why: Why, generation: Gen) -> State {
        State::new(phase, why, self.state.attempt(), generation)
    }

    /// True while a connect, an open or a stream is held.
    fn holds(&self) -> bool {
        matches!(
            self.doing,
            Doing::Connect { .. } | Doing::Open { .. } | Doing::Stream(_)
        )
    }

    /// True while the stream is open (Live or Stale) and no switch runs.
    pub(crate) const fn streaming(&self) -> bool {
        matches!(self.doing, Doing::Stream(_))
    }

    /// True while a switch runs: an old stream (held or retired) waits for
    /// the new one to open.
    pub(crate) const fn switching(&self) -> bool {
        self.old.is_some()
    }

    /// True while a connected stream waits for the item that opens it:
    /// the link's stream, or with `next` a switch's new stream.
    pub(crate) const fn opening(&self, next: bool) -> bool {
        matches!(self.doing, Doing::Open { .. }) && self.old.is_some() == next
    }

    /// True while a connected stream is read (opening or open); during a
    /// switch, the new one.
    pub(crate) const fn reading(&self) -> bool {
        matches!(self.doing, Doing::Open { .. } | Doing::Stream(_))
    }

    /// True while a stream delivers items: the open stream, or a switch's
    /// old stream still held.
    const fn delivering(&self) -> bool {
        match self.old {
            Some(old) => old.held,
            None => matches!(self.doing, Doing::Stream(_)),
        }
    }

    /// The attempt the next open requests: a switch's own, else the
    /// state's.
    pub(crate) const fn attempt(&self) -> u16 {
        match self.old {
            Some(old) => old.attempt,
            None => self.state.attempt(),
        }
    }

    /// Starts a connect: `Reopen` when something was held, else `Connect`.
    /// A switch's streams are dropped with the rest.
    fn connect(&mut self, now: Instant) -> Action {
        let held = self.holds();
        let deadline = after(now, self.limits.connect_timeout);
        self.doing = Doing::Connect { deadline };
        self.old = None;
        if held {
            Action::Reopen
        } else {
            Action::Connect
        }
    }

    /// The stream opened at `at`: the next generation is Live, at the
    /// attempt that opened it. A switch's old stream drops here.
    fn open(&mut self, at: Instant) -> Action {
        let attempt = self.attempt();
        self.doing = Doing::Stream(Stream {
            opened: at,
            read: at,
            dead_base: at,
        });
        self.run = self.run.or(Some(at));
        self.state = State::new(
            Phase::Live,
            Why::None,
            attempt,
            self.state.generation().next(),
        );
        if self.old.take().is_some() {
            Action::Switch
        } else {
            Action::None
        }
    }

    /// The switch's old stream ended: it drops with no `classify`, and its
    /// last read keeps the stale clock until the new stream opens or fails.
    fn retire(&mut self) -> Action {
        if let Some(old) = &mut self.old {
            old.held = false;
        }
        Action::Retire
    }

    /// The read goes on: the clocks that count only while it runs move
    /// their base past the pause.
    fn resume(&mut self, now: Instant) {
        let Some(since) = self.paused.take() else {
            return;
        };
        let shift = |base: &mut Instant| *base += now.saturating_duration_since(since.max(*base));
        if let Some(old) = &mut self.old {
            shift(&mut old.stream.dead_base);
        }
        match &mut self.doing {
            Doing::Open { base } => shift(base),
            Doing::Stream(stream) => shift(&mut stream.dead_base),
            _ => {}
        }
    }

    /// The timer fired at `now`: whatever is due.
    fn fire<E>(
        &mut self,
        now: Instant,
        classify: &mut impl FnMut(End<'_, E>, &mut ClassifyCx) -> Retry,
    ) -> Action {
        let due = |at: Option<Instant>| at.is_some_and(|at| now >= at);
        match self.doing {
            Doing::Wait { until } if now >= until => return self.connect(now),
            Doing::Connect { deadline } if due(deadline) => {
                let how = How::Classify(End::TimedOut(Stage::Connect));
                return self.end(now, Why::TimedOut, how, classify);
            }
            Doing::Open { .. } if due(self.own_deadline()) => {
                let how = How::Classify(End::TimedOut(Stage::Open));
                return self.end(now, Why::TimedOut, how, classify);
            }
            _ => {}
        }
        // The stream that delivers: the open one, or a switch's old one,
        // whose dead clock retires it with no `classify`.
        let (stream, switch) = match (self.doing, self.old) {
            (Doing::Stream(stream), _) => (stream, None),
            (_, Some(old)) => (old.stream, Some(old)),
            _ => return Action::None,
        };
        let held = switch.is_none_or(|old| old.held);
        if held && due(self.dead_at(stream)) {
            if switch.is_some() {
                return self.retire();
            }
            return self.end(now, Why::Silent, How::Classify(End::Silent), classify);
        }
        if due(self.stale_at(stream)) {
            let why = if self.paused.is_some() {
                Why::Paused
            } else {
                Why::Silent
            };
            self.state = self.with(Phase::Stale, why, self.state.generation());
        }
        Action::None
    }

    /// The stream, or the open, ended at `now`; `why` unless `classify`
    /// says offline.
    fn end<E>(
        &mut self,
        now: Instant,
        why: Why,
        how: How<'_, E>,
        classify: &mut impl FnMut(End<'_, E>, &mut ClassifyCx) -> Retry,
    ) -> Action {
        let live_for = match self.doing {
            Doing::Stream(stream) => now.saturating_duration_since(stream.opened),
            _ => Duration::ZERO,
        };
        let attempt = self.attempt_at(now);
        let (retry, offline) = match how {
            How::Given(retry) => (retry, false),
            How::Classify(end) => {
                let mut cx = ClassifyCx {
                    now,
                    attempt,
                    live_for,
                    rng: self.rng,
                    offline: false,
                };
                let retry = classify(end, &mut cx);
                self.rng = cx.rng;
                (retry, cx.offline)
            }
        };
        let generation = self.state.generation();
        // A switch's streams drop with the end, and the run ends.
        self.old = None;
        self.run = None;
        let wait = match retry {
            Retry::Stop(code) => {
                self.state = State::new(Phase::Closed, Why::Stopped(code), attempt, generation);
                self.doing = Doing::Closed;
                return Action::Drop;
            }
            Retry::Now if attempt == 0 => Duration::ZERO,
            Retry::After(wait) if attempt == 0 => wait,
            Retry::After(wait) => wait.max(self.draw(attempt)),
            Retry::Backoff | Retry::Now => self.draw(attempt),
        };
        let why = if offline { Why::Offline } else { why };
        self.state = State::new(
            Phase::Reconnecting,
            why,
            attempt.saturating_add(1),
            generation,
        );
        if wait.is_zero() {
            return self.connect(now);
        }
        let until = now.checked_add(wait.min(LONGEST_WAIT)).unwrap_or(now);
        self.doing = Doing::Wait { until };
        Action::Drop
    }

    /// The attempt an end, a want's reopen or a close at `now` counts from:
    /// 0 when the run has lasted `reset_after` since its first open, a
    /// healthy run; else the state's. A want's reopen keeps the run, so a
    /// desk that changes its want often still gets the reset back. Lazy: a
    /// Live word keeps the last outage's attempt.
    fn attempt_at(&self, now: Instant) -> u16 {
        match self.run {
            Some(run) if now.saturating_duration_since(run) >= self.limits.backoff.reset_after => 0,
            _ => self.state.attempt(),
        }
    }

    /// Attempt `attempt`'s backoff draw.
    fn draw(&mut self, attempt: u16) -> Duration {
        self.rng.up_to(self.limits.backoff.ceiling(attempt))
    }

    /// The ordered sink took `state`: the generation it carries is now
    /// the sink's, and a Live it took is published if it is still current.
    fn delivered(&mut self, state: State) {
        debug_assert!(
            state.generation() >= self.delivered,
            "the ordered sink took {state:?} after generation {}",
            self.delivered.0
        );
        let raised = state.generation() > self.delivered;
        self.delivered = self.delivered.max(state.generation());
        // Live with a stream: the open one, or within a switch the old one
        // (held, or retired within the switch's bound).
        let streams = matches!(self.doing, Doing::Stream(_)) || self.old.is_some();
        if state.is_live() && state == self.state && streams {
            self.published = state;
        } else if raised {
            self.published = self.published.with_generation(self.delivered);
        }
    }

    /// When the stale clock fires: `stale_after` past the newest item
    /// read, paused or not, while Live.
    fn stale_at(&self, stream: Stream) -> Option<Instant> {
        let live = self.state.phase() == Phase::Live;
        live.then(|| after(stream.read, self.limits.stale_after))
            .flatten()
    }

    /// When the dead clock fires: `dead_after` of reading past the newest
    /// item read; never while the read is paused.
    fn dead_at(&self, stream: Stream) -> Option<Instant> {
        let reading = self.paused.is_none();
        reading
            .then(|| after(stream.dead_base, self.limits.dead_after))
            .flatten()
    }

    /// When the timer should fire next.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let own = self.own_deadline();
        let Some(old) = self.old else {
            return own;
        };
        let dead = old.held.then(|| self.dead_at(old.stream)).flatten();
        [own, self.stale_at(old.stream), dead]
            .into_iter()
            .flatten()
            .min()
    }

    /// The deadline of what `doing` does: during a switch, the new open's.
    fn own_deadline(&self) -> Option<Instant> {
        match self.doing {
            Doing::Wait { until } => Some(until),
            Doing::Connect { deadline } => deadline,
            Doing::Open { base } => {
                let reading = self.paused.is_none();
                reading
                    .then(|| after(base, self.limits.open_timeout))
                    .flatten()
            }
            Doing::Stream(stream) => match (self.stale_at(stream), self.dead_at(stream)) {
                (Some(stale), Some(dead)) => Some(stale.min(dead)),
                (stale, dead) => stale.or(dead),
            },
            Doing::Idle | Doing::Closed => None,
        }
    }
}

/// `limit` past `base`; `None` with no limit (or one past the clock's
/// range).
fn after(base: Instant, limit: Option<Duration>) -> Option<Instant> {
    limit.and_then(|limit| base.checked_add(limit))
}

#[cfg(all(test, not(loom)))]
mod tests;
