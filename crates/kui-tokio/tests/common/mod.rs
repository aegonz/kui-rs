//! The stream link's fakes (MT-D1 §6, MT-2): a scripted transport
//! ([`Wire`]) whose streams the test feeds ([`Pipe`]), a protocol
//! ([`Feed`]) that pushes the link's states and items into one window
//! inbox, and a paused-time, current-thread runtime that runs the link on
//! the test's own thread ([`Rig`]).

#![allow(dead_code)] // each link test binary uses a subset

use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::task::{Context, Poll, Waker};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox, InboxTx, Never, TryPushError};
use kui_tokio::link::{
    Backoff, ClassifyCx, Connect, Delivery, End, Gen, Gone, Link, Open, Opening, Phase, Protocol,
    Retry, Rx, SinkId, Spec, Stage, State, Why,
};
use kui_tokio::{Scope, Sender};

/// Locks `mutex`, poisoned or not (a test's panic must not hide the next
/// assertion).
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An item on the fake wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Msg {
    /// A value: the protocol pushes it.
    Data(u64),
    /// A heartbeat: life, nothing to push; before the open, not the open.
    Beat,
    /// A new epoch: the protocol answers `NewGen`, then pushes it.
    Epoch(u64),
    /// The protocol ends the stream with this retry.
    Bye(Retry),
}

/// The fake transport's error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Oops(pub u32);

/// One open's request, as the protocol built it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Req {
    pub want: u64,
    pub attempt: u16,
}

#[derive(Default)]
struct PipeState {
    items: VecDeque<Result<Msg, Oops>>,
    finished: bool,
    waker: Option<Waker>,
    dropped: bool,
    /// Always ready: `Data(1)`, `Data(2)`, ... once `items` is empty.
    endless: Option<u64>,
    /// An endless pipe's hiccup: after every this many items, `Pending`
    /// once, with its waker woken at once.
    hiccup: Option<u64>,
    hiccuped: bool,
}

/// One stream's feed: the test sends, the link reads.
#[derive(Clone, Default)]
pub struct Pipe(Arc<Mutex<PipeState>>);

impl Pipe {
    /// A stream that gives what the test sends.
    pub fn new() -> Self {
        Self::default()
    }

    /// A stream that is always ready: `Data(1)`, `Data(2)`, ... forever,
    /// after anything sent.
    pub fn endless() -> Self {
        let pipe = Self::default();
        lock(&pipe.0).endless = Some(0);
        pipe
    }

    fn push(&self, item: Result<Msg, Oops>) {
        let waker = {
            let mut state = lock(&self.0);
            state.items.push_back(item);
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// The stream gives `msg`.
    pub fn send(&self, msg: Msg) {
        self.push(Ok(msg));
    }

    /// The stream gives `Data(v)` for each of `values`.
    pub fn data(&self, values: impl IntoIterator<Item = u64>) {
        for v in values {
            self.send(Msg::Data(v));
        }
    }

    /// The stream fails with `oops`.
    pub fn fail(&self, oops: Oops) {
        self.push(Err(oops));
    }

    /// The stream finishes once what was sent is read.
    pub fn finish(&self) {
        let waker = {
            let mut state = lock(&self.0);
            state.finished = true;
            state.waker.take()
        };
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    /// Whether the link dropped this stream.
    pub fn dropped(&self) -> bool {
        lock(&self.0).dropped
    }

    /// Items sent and not read yet.
    pub fn unread(&self) -> usize {
        lock(&self.0).items.len()
    }
}

/// The link's end of a [`Pipe`].
pub struct PipeStream(Pipe);

impl futures_core::Stream for PipeStream {
    type Item = Result<Msg, Oops>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut state = lock(&(self.0).0);
        if let Some(item) = state.items.pop_front() {
            return Poll::Ready(Some(item));
        }
        if let Some(n) = state.endless {
            if let Some(every) = state.hiccup
                && n % every == 0
                && !state.hiccuped
            {
                state.hiccuped = true;
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            state.hiccuped = false;
            state.endless = Some(n + 1);
            return Poll::Ready(Some(Ok(Msg::Data(n + 1))));
        }
        if state.finished {
            return Poll::Ready(None);
        }
        if !state
            .waker
            .as_ref()
            .is_some_and(|w| w.will_wake(cx.waker()))
        {
            state.waker = Some(cx.waker().clone());
        }
        Poll::Pending
    }
}

impl Drop for PipeStream {
    fn drop(&mut self) {
        lock(&(self.0).0).dropped = true;
    }
}

/// What the next connect does.
pub enum Plan {
    /// Refused at once.
    Refuse,
    /// Never answers.
    Hang,
    /// Connects at once to this pipe.
    Open(Pipe),
}

#[derive(Default)]
struct WireState {
    plans: VecDeque<Plan>,
    requests: Vec<Req>,
    /// With no plan left: connect to a new endless pipe (else hang).
    endless: bool,
    /// The endless pipes' hiccup.
    hiccup: Option<u64>,
}

/// The fake transport: each connect takes the next [`Plan`].
#[derive(Clone, Default)]
pub struct Wire(Arc<Mutex<WireState>>);

impl Wire {
    pub fn new() -> Self {
        Self::default()
    }

    /// With no plan left, each connect opens a new endless pipe.
    pub fn endless() -> Self {
        let wire = Self::default();
        lock(&wire.0).endless = true;
        wire
    }

    /// [`Self::endless`], each pipe `Pending` once after every `every`
    /// items (its waker woken at once).
    pub fn hiccups(every: u64) -> Self {
        let wire = Self::endless();
        lock(&wire.0).hiccup = Some(every);
        wire
    }

    /// The next connect does `plan`.
    pub fn plan(&self, plan: Plan) {
        lock(&self.0).plans.push_back(plan);
    }

    /// The next connect opens a new pipe, returned.
    pub fn open(&self) -> Pipe {
        let pipe = Pipe::new();
        self.plan(Plan::Open(pipe.clone()));
        pipe
    }

    /// Every request so far, in order.
    pub fn requests(&self) -> Vec<Req> {
        lock(&self.0).requests.clone()
    }

    /// How many connects so far.
    pub fn connects(&self) -> usize {
        lock(&self.0).requests.len()
    }

    /// Room for `n` more requests, so a connect's log allocates nothing.
    pub fn reserve(&self, n: usize) {
        lock(&self.0).requests.reserve(n);
    }
}

/// A connect: its answer, or none (a hang).
pub struct Dial(Option<Result<PipeStream, Oops>>);

impl Future for Dial {
    type Output = Result<PipeStream, Oops>;

    fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
        self.get_mut().0.take().map_or(Poll::Pending, Poll::Ready)
    }
}

impl Connect for Wire {
    type Request = Req;
    type Item = Msg;
    type Error = Oops;
    type Stream = PipeStream;
    type Opening = Dial;

    fn connect(&mut self, request: Req) -> Dial {
        let mut wire = lock(&self.0);
        wire.requests.push(request);
        match wire.plans.pop_front() {
            Some(Plan::Refuse) => Dial(Some(Err(Oops(1)))),
            Some(Plan::Open(pipe)) => Dial(Some(Ok(PipeStream(pipe)))),
            Some(Plan::Hang) => Dial(None),
            None if wire.endless => {
                let pipe = Pipe::endless();
                lock(&pipe.0).hiccup = wire.hiccup;
                Dial(Some(Ok(PipeStream(pipe))))
            }
            None => Dial(None),
        }
    }
}

/// One event of the ordered inbox.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ev {
    /// A filler the test pushed (or a payload never filled).
    #[default]
    Filler,
    /// The link's state, in order with the data.
    State(State),
    /// An item's value, with its facts.
    Data { v: u64, generation: Gen, n: u64 },
}

/// How an end was judged, for the log.
pub fn end_name(end: &End<'_, Oops>) -> &'static str {
    match end {
        End::Refused(_) => "refused",
        End::Failed(_) => "failed",
        End::Finished => "finished",
        End::TimedOut(Stage::Connect) => "timeout-connect",
        End::TimedOut(Stage::Open) => "timeout-open",
        End::Silent => "silent",
    }
}

/// The protocol's knobs.
#[derive(Clone, Copy)]
pub struct Knobs {
    /// Push items into the inbox (else deliver them nowhere).
    pub push_data: bool,
    /// Push states into the inbox (else deliver them nowhere).
    pub push_states: bool,
    /// Answer `NewGen` again for an item already renewed.
    pub newgen_twice: bool,
    /// Take every `Data` as an `Epoch`: a new generation per item.
    pub epochs: bool,
    /// The retry of every end `classify` judges.
    pub retry: fn(&End<'_, Oops>, &mut ClassifyCx<'_>) -> Retry,
    /// Box once in `received` for the item with this `n` (the
    /// allocation count's control).
    pub plant: Option<u64>,
    /// Box once in `received` for every item (MT-3's allocation control).
    pub plant_all: bool,
    /// Log each pushed value with the runtime's clock at its push
    /// ([`Rig::times`]).
    pub times: bool,
    /// Answer a Stale state with `End(Stop(9))` after pushing it.
    pub stop_at_stale: bool,
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            push_data: true,
            push_states: true,
            newgen_twice: false,
            epochs: false,
            retry: |_, _| Retry::Backoff,
            plant: None,
            plant_all: false,
            times: false,
            stop_at_stale: false,
        }
    }
}

/// The fake protocol: the ordered inbox is its one sink, `SinkId(0)`.
pub struct Feed {
    tx: Sender<Ev>,
    knobs: Knobs,
    /// The `n` of the item `NewGen` was answered for last.
    renewed: u64,
    /// The ends `classify` judged.
    ends: Arc<Mutex<Vec<&'static str>>>,
    /// The states the inbox took, in order.
    taken: Arc<Mutex<Vec<State>>>,
    /// The state the inbox refused last, which a retry pushes.
    refused: Option<State>,
    /// With `Knobs::times`: each pushed value and when it was pushed.
    times: Arc<Mutex<Vec<(u64, Instant)>>>,
}

impl Feed {
    pub fn new(tx: InboxTx<Ev>, knobs: Knobs, ends: Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self::logged(tx, knobs, ends, Arc::default())
    }

    /// A feed that logs the states the inbox took into `taken`.
    pub fn logged(
        tx: InboxTx<Ev>,
        knobs: Knobs,
        ends: Arc<Mutex<Vec<&'static str>>>,
        taken: Arc<Mutex<Vec<State>>>,
    ) -> Self {
        Self {
            tx: Sender::new(tx),
            knobs,
            renewed: 0,
            ends,
            taken,
            refused: None,
            times: Arc::default(),
        }
    }

    fn push(&mut self, ev: Ev) -> Delivery {
        self.refused = None;
        match self.tx.try_send_with(|slot| *slot = ev) {
            Ok(()) => {
                self.took(ev);
                Delivery::Delivered
            }
            Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => {
                if let Ev::State(state) = ev {
                    self.refused = Some(state);
                }
                Delivery::Full(SinkId(0))
            }
        }
    }

    fn took(&self, ev: Ev) {
        match ev {
            Ev::State(state) => lock(&self.taken).push(state),
            Ev::Data { v, .. } if self.knobs.times => {
                lock(&self.times).push((v, tokio::time::Instant::now().into_std()));
            }
            _ => {}
        }
    }
}

impl Protocol<Wire> for Feed {
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Req {
        Req {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn opening(&mut self, _rx: Rx, item: &mut Msg) -> Opening {
        match *item {
            Msg::Beat => Opening::Wait,
            Msg::Bye(retry) => Opening::End(retry),
            Msg::Data(_) | Msg::Epoch(_) => Opening::Open,
        }
    }

    fn received(&mut self, rx: Rx, item: &mut Msg) -> Delivery {
        if self.knobs.plant_all || self.knobs.plant == Some(rx.n) {
            drop(std::hint::black_box(Box::new(0_u8)));
        }
        let (v, epoch) = match *item {
            Msg::Beat => return Delivery::Delivered,
            Msg::Bye(retry) => return Delivery::End(retry),
            Msg::Data(v) => (v, self.knobs.epochs),
            Msg::Epoch(v) => (v, true),
        };
        if epoch && (self.knobs.newgen_twice || rx.n != self.renewed) {
            self.renewed = rx.n;
            return Delivery::NewGen;
        }
        if !self.knobs.push_data {
            return Delivery::Delivered;
        }
        self.push(Ev::Data {
            v,
            generation: rx.generation,
            n: rx.n,
        })
    }

    fn state(&mut self, state: State) -> Delivery {
        if self.knobs.stop_at_stale && state.phase() == Phase::Stale {
            let _ = self.push(Ev::State(state));
            return Delivery::End(Retry::Stop(9));
        }
        if self.knobs.push_states {
            self.push(Ev::State(state))
        } else {
            Delivery::Delivered
        }
    }

    fn poll_space(&mut self, _sink: SinkId, cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        match self.tx.poll_ready(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Ok(())),
            Poll::Ready(Err(_)) => Poll::Ready(Err(Gone)),
            Poll::Pending => Poll::Pending,
        }
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        match self.tx.retry() {
            Ok(()) => {
                if let Some(state) = self.refused.take() {
                    self.took(Ev::State(state));
                }
                Delivery::Delivered
            }
            Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => Delivery::Full(SinkId(0)),
        }
    }

    fn classify(&mut self, end: End<'_, Oops>, cx: &mut ClassifyCx<'_>) -> Retry {
        lock(&self.ends).push(end_name(&end));
        (self.knobs.retry)(&end, cx)
    }
}

/// A paused-time, current-thread runtime: the link runs on the test's
/// thread, only inside [`Rig::run`] and [`Rig::settle`].
pub fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .start_paused(true)
        .build()
        .expect("a runtime")
}

/// A test's spec: a fixed seed, backoff 1 s to 4 s, no connect timeout,
/// and a want's reopen break-before-make (MT-2's tests are of that path).
pub fn spec() -> Spec {
    Spec::default()
        .seed(7)
        .backoff(Backoff {
            base: Duration::from_secs(1),
            cap: Duration::from_secs(4),
            reset_after: Duration::from_mins(1),
        })
        .connect_timeout(None)
        .make_before_break(false)
}

/// [`spec`] with a want's reopen make-before-break (MT-3, the default).
pub fn switch_spec() -> Spec {
    spec().make_before_break(true)
}

/// A link on a [`Wire`] and a [`Feed`] into one inbox of the test's.
///
/// Fields drop in order: the link (its scope's cancel) before the runtime.
pub struct Rig {
    pub link: Option<Link<u64>>,
    pub inbox: Option<Inbox<Ev>>,
    /// Another producer of the inbox: fillers, a side producer.
    pub side: InboxTx<Ev>,
    pub scope: Scope,
    pub wire: Wire,
    pub changes: Changes,
    /// Every event drained, in order.
    pub seen: Vec<Ev>,
    /// The ends `classify` judged.
    pub ends: Arc<Mutex<Vec<&'static str>>>,
    /// The states the inbox took, in order.
    pub taken: Arc<Mutex<Vec<State>>>,
    /// With `Knobs::times`: each pushed value and when it was pushed.
    pub times: Arc<Mutex<Vec<(u64, Instant)>>>,
    pub rt: tokio::runtime::Runtime,
}

impl Rig {
    /// A link wanting 1, on `wire`, into an inbox of `cap` events.
    pub fn new(wire: Wire, spec: Spec, cap: usize, knobs: Knobs) -> Self {
        let changes = Changes::new(64, || {});
        let (inbox, tx) = Inbox::new(&changes, cap, Never);
        Self::with_inbox(wire, spec, Some(inbox), tx, changes, knobs)
    }

    /// A link wanting 1, on `wire`, into the inbox `tx` feeds (`inbox`, or
    /// one a window owns).
    pub fn with_inbox(
        wire: Wire,
        spec: Spec,
        inbox: Option<Inbox<Ev>>,
        tx: InboxTx<Ev>,
        changes: Changes,
        knobs: Knobs,
    ) -> Self {
        let rt = paused_runtime();
        let scope = Scope::new(rt.handle());
        let ends = Arc::default();
        let taken = Arc::default();
        let mut feed = Feed::logged(tx.clone(), knobs, Arc::clone(&ends), Arc::clone(&taken));
        let times = Arc::clone(&feed.times);
        if knobs.times {
            // Reserved, so the log allocates nothing on the link's task.
            lock(&times).reserve(4_096);
        }
        feed.times = Arc::clone(&times);
        let link = Link::open(&scope, wire.clone(), feed, 1, spec).expect("an open scope");
        Self {
            link: Some(link),
            inbox,
            side: tx,
            scope,
            wire,
            changes,
            seen: Vec::new(),
            ends,
            taken,
            times,
            rt,
        }
    }

    pub fn link(&mut self) -> &mut Link<u64> {
        self.link.as_mut().expect("the link")
    }

    /// The link's state, through its probe.
    pub fn state(&self) -> State {
        self.link.as_ref().expect("the link").state()
    }

    pub fn last_rx(&self) -> Option<Instant> {
        self.link.as_ref().expect("the link").last_rx()
    }

    pub fn received(&self) -> u64 {
        self.link.as_ref().expect("the link").probe().received()
    }

    /// The runtime's clock.
    pub fn now(&self) -> Instant {
        let _context = self.rt.enter();
        tokio::time::Instant::now().into_std()
    }

    /// Runs the runtime for `d` of paused time, then the ready tasks (a
    /// timer due at the end fires in the same turn as the sleep's).
    pub fn run(&self, d: Duration) {
        self.rt.block_on(async { tokio::time::sleep(d).await });
        self.settle();
    }

    /// Runs the ready tasks, with no time passing.
    pub fn settle(&self) {
        self.rt.block_on(async {
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
        });
    }

    /// Runs in steps of 1 ms until `done`, at most `limit`; true if done.
    pub fn until(&mut self, limit: Duration, mut done: impl FnMut(&mut Self) -> bool) -> bool {
        let end = self.now() + limit;
        loop {
            self.settle();
            if done(self) {
                return true;
            }
            if self.now() >= end {
                return false;
            }
            self.run(Duration::from_millis(1));
        }
    }

    /// Drains at most `events` from the inbox into `seen`, then lets the
    /// link run.
    pub fn drain_some(&mut self, events: usize) -> usize {
        let applied = self.drain_quiet(events);
        self.settle();
        applied
    }

    /// Drains at most `events` from the inbox into `seen`; the link does
    /// not run.
    pub fn drain_quiet(&mut self, events: usize) -> usize {
        let Self { inbox, seen, .. } = self;
        inbox
            .as_mut()
            .expect("the inbox")
            .drain(Budget::events(events), |ev| seen.push(*ev))
            .applied
    }

    /// Drains the inbox whole into `seen`, then lets the link run.
    pub fn drain(&mut self) -> usize {
        self.drain_some(usize::MAX)
    }

    /// Drains until the inbox stays empty.
    pub fn drain_all(&mut self) {
        while self.drain() > 0 {}
    }

    /// Fills the inbox with fillers from the side producer.
    pub fn fill(&self) {
        while self.side.try_push(Ev::Filler).is_ok() {}
    }

    /// The states drained, in order.
    pub fn states(&self) -> Vec<State> {
        self.seen
            .iter()
            .filter_map(|ev| match ev {
                Ev::State(state) => Some(*state),
                _ => None,
            })
            .collect()
    }

    /// The values drained, with their generations, in order.
    pub fn data(&self) -> Vec<(u64, Gen)> {
        self.seen
            .iter()
            .filter_map(|ev| match ev {
                Ev::Data { v, generation, .. } => Some((*v, *generation)),
                _ => None,
            })
            .collect()
    }

    pub fn ends(&self) -> Vec<&'static str> {
        lock(&self.ends).clone()
    }

    /// The states the inbox took so far, in order (drained or not).
    pub fn taken(&self) -> Vec<State> {
        lock(&self.taken).clone()
    }
}

/// A state's phase and why, with its attempt and generation.
pub fn st(phase: Phase, why: Why, attempt: u16, generation: u32) -> State {
    State::new(phase, why, attempt, Gen(generation))
}

/// The ordered inbox's KA5 rule: every value's generation is that of the
/// last `Live` before it, and generations never fall.
pub fn assert_ka5(seen: &[Ev]) {
    let mut desk = Gen(0);
    let mut live = None;
    for (at, ev) in seen.iter().enumerate() {
        match *ev {
            Ev::State(state) => {
                assert!(
                    state.generation() >= desk,
                    "event {at}: {state:?} after generation {}",
                    desk.0
                );
                desk = state.generation();
                if state.is_live() {
                    live = Some(state.generation());
                }
            }
            Ev::Data { v, generation, .. } => assert_eq!(
                Some(generation),
                live,
                "event {at}: value {v} of generation {} under the Live before it",
                generation.0
            ),
            Ev::Filler => {}
        }
    }
}

type Seen = Mutex<Vec<(ThreadId, String)>>;

fn panic_log() -> &'static Seen {
    static SEEN: Mutex<Vec<(ThreadId, String)>> = Mutex::new(Vec::new());
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let payload = info.payload();
            let message = payload
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                .unwrap_or_default();
            let at = info.location().map_or("", |at| at.file());
            lock(&SEEN).push((std::thread::current().id(), format!("{message} (at {at})")));
            previous(info);
        }));
    });
    &SEEN
}

/// The panics raised on this thread while `f` ran, each with the file
/// it was raised in: a task the current-thread runtime polls here panics
/// here, and tokio catches it.
pub fn panics_in(f: impl FnOnce()) -> Vec<String> {
    let log = panic_log();
    let me = std::thread::current().id();
    lock(log).retain(|(thread, _)| *thread != me);
    f();
    let mut log = lock(log);
    let mine = log
        .iter()
        .filter(|(thread, _)| *thread == me)
        .map(|(_, message)| message.clone())
        .collect();
    log.retain(|(thread, _)| *thread != me);
    mine
}

/// One turn: wake this task at the back of the run queue, at once (tokio's
/// `yield_now` defers its wake past the driver).
pub struct Turn(pub bool);

impl Future for Turn {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            return Poll::Ready(());
        }
        self.0 = true;
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}
