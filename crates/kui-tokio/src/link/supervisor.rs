//! [`Link`], the UI's end, and the supervisor: the one task that holds a
//! link's stream, runs its machine and delivers its items and states in
//! one order (MT-D1 §3.2, server-stream mode).
//!
//! During a switch (make-before-break, KA4) it holds two streams: the old
//! one, still read and delivered, and the new one, read only until the
//! protocol takes an item as its open. The new one is read first in each
//! round, so an old stream that is always ready cannot starve the open.

use std::fmt;
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::task::{Context, Poll};
use std::time::Instant;

use futures_core::Stream;
use kui_core::cells::LatestTx;
use tokio::time::Sleep;

use super::machine::{Action, Input, Machine, Spec, Step};
use super::probe::Probe;
use super::protocol::{Connect, Delivery, Open, Opening, Protocol, Rx, SinkId};
use super::state::{Phase, State, Why};
use crate::outbox::{self, Closed, Newest, NewestRx};
use crate::{Cancel, Cancelled, Scope};

/// Items one poll reads before the task yields its worker.
const READS: usize = 32;
/// Rounds of the arms one poll runs before it yields its worker (a
/// protocol that ends every open at once, with a zero backoff).
const ROUNDS: usize = 8;
/// Turns of the pending FIFO one poll takes, over all its rounds, before
/// the task yields its worker (a protocol whose `poll_space` says ready
/// and whose `retry` says full, over and over).
const TURNS: usize = 32;

/// The UI's controls, as counters: newest-wins loses none, as the
/// supervisor compares them with the last it saw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Control {
    kick: u32,
    woke: u32,
    restart: u32,
}

/// A link: one server stream held open for a want and reopened when it
/// ends, by one task in its own scope (MT-D1).
///
/// The UI's end: keep it in the state that owns the link's sinks
/// (`Untracked<Link<W>>`); its drop ends the task, after the scope's grace.
///
/// Every method returns at once and none waits for the task. A press reads
/// the [`Probe`] (or [`Self::state`] and [`Self::last_rx`]), never a
/// `Latest`.
pub struct Link<W> {
    want: Newest<W>,
    control: Newest<Control>,
    /// The counters last set.
    sent: Control,
    probe: Probe,
    scope: Scope,
}

impl<W: Send + 'static> Link<W> {
    /// Opens a link under `parent`: a child scope with `spec.close_grace`
    /// and one task, which connects at once with `want`. Fails once
    /// `parent` has been cancelled: then no `protocol` method runs, and a
    /// `Latest` set with [`Spec::publish`] reads Closed(Cancelled).
    ///
    /// Allocates the task, the probe and the two slots; each open later
    /// boxes its connect.
    pub fn open<C, P>(
        parent: &Scope,
        connect: C,
        protocol: P,
        want: W,
        spec: Spec,
    ) -> Result<Self, Cancelled>
    where
        C: Connect,
        P: Protocol<C, Want = W>,
    {
        let (want, want_rx) = outbox::newest(want);
        let (control, control_rx) = outbox::newest(Control::default());
        let mut scope = parent.child().with_grace(spec.close_grace);
        let probe = Probe::new(scope.now());
        let supervisor =
            Supervisor::new(connect, protocol, spec, want_rx, control_rx, probe.clone());
        scope.spawn(move |cancel| supervisor.run(cancel))?;
        Ok(Self {
            want,
            control: control.direct_wake(),
            sent: Control::default(),
            probe,
            scope,
        })
    }

    /// A new want: the stream reopens with it, even when it equals the
    /// last. By default the old stream is still read and delivered until
    /// the new one opens, then drops, so the sink sees no gap when the
    /// open is an item ([`Spec::make_before_break`]); off, it drops before
    /// the new one opens. While an open or a switch is in flight the next open takes
    /// the newest want. The task's wake waits until the frame is out of the
    /// way.
    pub fn set_want(&mut self, want: W) -> Result<(), Closed<W>> {
        self.want.set(want)
    }

    /// [`Self::set_want`], filled in place.
    pub fn set_want_with(&mut self, fill: impl FnOnce(&mut W)) -> Result<(), Closed<()>>
    where
        W: Default,
    {
        self.want.set_with(fill)
    }

    /// Try now: a backoff wait ends at once with attempt 0 (at most once
    /// per backoff base). Does nothing while Live, connecting or opening.
    pub fn kick(&mut self) {
        self.sent.kick = self.sent.kick.wrapping_add(1);
        self.send_control();
    }

    /// The host woke from sleep: before this returns, the probe reads
    /// `Stale(Woke)` and no `last_rx`, on every thread; the task then
    /// drops the stream and reconnects with no wait.
    pub fn woke(&mut self) {
        self.sent.woke = self.sent.woke.wrapping_add(1);
        self.probe.woke(self.sent.woke);
        self.send_control();
    }

    /// Opens a Closed link again; the generation keeps rising. Does
    /// nothing unless Closed.
    pub fn restart(&mut self) {
        self.sent.restart = self.sent.restart.wrapping_add(1);
        self.send_control();
    }

    fn send_control(&mut self) {
        // Closed only once the task has ended: nothing is left to tell.
        let _ = self.control.set(self.sent);
    }

    /// The link's probe, to clone into a handler or another thread.
    pub const fn probe(&self) -> &Probe {
        &self.probe
    }

    /// The probe's [`Probe::state`].
    pub fn state(&self) -> State {
        self.probe.state()
    }

    /// The probe's [`Probe::last_rx`].
    pub fn last_rx(&self) -> Option<Instant> {
        self.probe.last_rx()
    }
}

impl<W> fmt::Debug for Link<W> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Link")
            .field("probe", &self.probe)
            .field("scope", &self.scope)
            .finish_non_exhaustive()
    }
}

/// An entry of the pending FIFO (MT-D1 §3.2, at most four).
enum Entry<I> {
    /// Refused by `sink`; the protocol keeps it. Always the front.
    Held { sink: SinkId, what: Held },
    /// A state not offered yet.
    State(State),
    /// An item not offered yet: an open's or a new generation's first,
    /// behind its `Live`.
    Item {
        rx: Rx,
        item: I,
        stream: u32,
        renewed: bool,
    },
}

/// What a refused entry was.
#[derive(Clone, Copy)]
enum Held {
    State(State),
    Item { at: Instant, stream: u32 },
}

/// The pending FIFO, packed to the front: the refused entry, an item
/// behind its `Live`, then at most two states not offered yet. Four slots:
/// `[held, item, Live{g}, later state of g]` is reachable (a reopen goes
/// Live at once behind a held item and an opening item, then the stale
/// clock fires before the sink drains).
struct Fifo<I> {
    slots: [Option<Entry<I>>; 4],
}

impl<I> Fifo<I> {
    const fn new() -> Self {
        Self {
            slots: [None, None, None, None],
        }
    }

    const fn is_empty(&self) -> bool {
        self.slots[0].is_none()
    }

    fn len(&self) -> usize {
        self.slots.iter().take_while(|slot| slot.is_some()).count()
    }

    fn push(&mut self, entry: Entry<I>) {
        let len = self.len();
        assert!(len < self.slots.len(), "the link's pending FIFO overflowed");
        self.slots[len] = Some(entry);
    }

    fn push_front(&mut self, entry: Entry<I>) {
        assert!(
            self.slots[self.slots.len() - 1].is_none(),
            "the link's pending FIFO overflowed"
        );
        self.slots.rotate_right(1);
        self.slots[0] = Some(entry);
    }

    fn pop(&mut self) -> Option<Entry<I>> {
        let entry = self.slots[0].take();
        self.slots.rotate_left(1);
        entry
    }

    /// A state at the tail. The states not offered yet at the tail are at
    /// most two, `[Live{g}, s]`: a state replaces the last of them, never
    /// passes an item, and never replaces a `Live{g}` with a later state of
    /// g (g's items come after its `Live`, KA5); a newer generation's
    /// state replaces both.
    fn push_state(&mut self, state: State) {
        let len = self.len();
        let run = self.slots[..len]
            .iter()
            .rev()
            .take_while(|slot| matches!(slot, Some(Entry::State(_))))
            .count();
        debug_assert!(run <= 2, "{run} states not offered at the tail");
        let first = len - run;
        let keeps_live = matches!(
            self.slots.get(first),
            Some(Some(Entry::State(live))) if live.is_live()
                && !state.is_live()
                && live.generation() == state.generation()
        );
        if run == 0 || (keeps_live && run == 1) {
            self.push(Entry::State(state));
        } else if keeps_live {
            self.slots[first + 1] = Some(Entry::State(state));
        } else {
            self.slots[first] = Some(Entry::State(state));
            if run == 2 {
                self.slots[first + 1] = None;
            }
        }
    }
}

/// What one read did.
#[derive(Clone, Copy)]
enum Read {
    /// Nothing to read, or nothing ready.
    Idle,
    /// Something was read.
    Busy,
    /// The cap or tokio's budget was reached: yield.
    Yield,
}

impl Read {
    /// This read, or `other` when this one read nothing.
    const fn or(self, other: Self) -> Self {
        match self {
            Self::Idle => other,
            read => read,
        }
    }
}

/// The link's task.
struct Supervisor<C: Connect, P: Protocol<C>> {
    connect: C,
    protocol: P,
    machine: Machine,
    publish: Option<LatestTx<State>>,
    probe: Probe,
    want: NewestRx<P::Want>,
    /// A want newer than the last request.
    want_new: bool,
    want_gone: bool,
    control: NewestRx<Control>,
    /// The counters handled.
    seen: Control,
    control_gone: bool,
    /// The connect in flight.
    opening: Option<Pin<Box<C::Opening>>>,
    /// The stream, opening or open; during a switch, the old one.
    stream: Option<C::Stream>,
    /// The number of the open `stream` came from.
    stream_id: u32,
    /// During a switch, the new stream, until its open.
    next: Option<C::Stream>,
    /// The number of the latest open: its connect, then its stream.
    next_id: u32,
    /// Items read on this link.
    n: u64,
    fifo: Fifo<C::Item>,
    /// When the timer is set to fire.
    armed: Option<Instant>,
    started: bool,
}

/// A task ended by a hard cancel (no grace, or an ancestor's) is dropped
/// without another poll: the probe and the `Latest` still read
/// Closed(Cancelled).
///
/// Two drops store only the word, leaving the FIFO, the stream and the
/// protocol alone:
/// - a task that panicked, dropped while the panic unwinds (tokio drops
///   the future inside its poll), so a second panic cannot abort the
///   process, and the press guard still refuses;
/// - a task never polled (`Link::open` under a cancelled parent drops it
///   on the caller's thread), so the protocol runs only on the task.
impl<C: Connect, P: Protocol<C>> Drop for Supervisor<C, P> {
    fn drop(&mut self) {
        if self.started && !std::thread::panicking() {
            self.close();
            return;
        }
        let word = self.probe.state();
        if word.phase() != Phase::Closed {
            let closed = State::new(
                Phase::Closed,
                Why::Cancelled,
                word.attempt(),
                word.generation(),
            );
            self.probe.store_word(closed);
            if let Some(publish) = &mut self.publish {
                publish.store(closed);
            }
        }
    }
}

/// The runtime's clock, as a `std` instant (paused time moves it in tests).
fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

impl<C: Connect, P: Protocol<C>> Supervisor<C, P> {
    fn new(
        connect: C,
        protocol: P,
        mut spec: Spec,
        want: NewestRx<P::Want>,
        control: NewestRx<Control>,
        probe: Probe,
    ) -> Self {
        Self {
            connect,
            protocol,
            machine: Machine::new(&spec),
            publish: spec.take_publish(),
            probe,
            want,
            want_new: false,
            want_gone: false,
            control,
            seen: Control::default(),
            control_gone: false,
            opening: None,
            stream: None,
            stream_id: 0,
            next: None,
            next_id: 0,
            n: 0,
            fifo: Fifo::new(),
            armed: None,
            started: false,
        }
    }

    async fn run(mut self, cancel: Cancel) {
        let mut cancelled = pin!(cancel.owned());
        let mut timer = pin!(tokio::time::sleep_until(tokio::time::Instant::now()));
        poll_fn(|cx| {
            if cancelled.as_mut().poll(cx).is_ready() {
                self.close();
                return Poll::Ready(());
            }
            self.poll(cx, timer.as_mut(), &cancel)
        })
        .await;
    }

    /// The link's owner is gone: Closed(Cancelled) for every probe clone.
    /// Once Closed, it does nothing.
    fn close(&mut self) {
        self.feed(now(), Input::Close);
    }

    fn poll(
        &mut self,
        cx: &mut Context<'_>,
        mut timer: Pin<&mut Sleep>,
        cancel: &Cancel,
    ) -> Poll<()> {
        crate::off_frame_path();
        if !self.started {
            self.started = true;
            // A wake or a want set before this poll is taken first, so the
            // first open is the only one (the machine ignores both while
            // idle; the wake is still answered).
            self.poll_control(cx);
            self.feed(now(), Input::Start);
        }
        let (mut reads, mut turns) = (READS, TURNS);
        for _ in 0..ROUNDS {
            let mut busy = self.poll_control(cx);
            busy |= self.drain(cx, &mut turns);
            busy |= self.poll_connect(cx);
            // A switch's new stream first, so an old stream that is always
            // ready cannot hold its open back. While the old one is still
            // held the new one reads at most half of what is left, so a new
            // stream with items before its open cannot hold the old one
            // back either.
            let share = if self.stream.is_some() && self.machine.switching() {
                reads.div_ceil(2)
            } else {
                reads
            };
            let read = match self.read::<true>(cx, cancel, &mut reads, share) {
                Read::Yield => Read::Yield,
                first => self
                    .read::<false>(cx, cancel, &mut reads, usize::MAX)
                    .or(first),
            };
            match read {
                Read::Yield => {
                    // The task is woken already; a deadline still fires
                    // under a stream that is always ready.
                    self.poll_timer(cx, timer.as_mut());
                    return Poll::Pending;
                }
                Read::Busy => busy = true,
                Read::Idle => {}
            }
            busy |= self.poll_timer(cx, timer.as_mut());
            if !busy {
                return Poll::Pending;
            }
        }
        cx.waker().wake_by_ref();
        Poll::Pending
    }

    /// The control word, then the want: one check each.
    fn poll_control(&mut self, cx: &mut Context<'_>) -> bool {
        let mut busy = false;
        if !self.control_gone {
            match self.control.poll_changed(cx) {
                Poll::Ready(Some(control)) => {
                    let control = *control;
                    self.on_control(control);
                    busy = true;
                }
                Poll::Ready(None) => self.control_gone = true,
                Poll::Pending => {}
            }
        }
        if !self.want_gone {
            match self.want.poll_changed(cx) {
                Poll::Ready(Some(_)) => {
                    self.want_new = true;
                    self.feed(now(), Input::Want);
                    busy = true;
                }
                Poll::Ready(None) => self.want_gone = true,
                Poll::Pending => {}
            }
        }
        busy
    }

    fn on_control(&mut self, control: Control) {
        if control.woke != self.seen.woke {
            // The stream drops, `last_rx` clears and the state is stored
            // and queued; only then the ack (§3.2).
            self.feed(now(), Input::Woke);
            self.probe.clear_last_rx();
            self.probe.ack(control.woke);
        }
        if control.restart != self.seen.restart {
            self.feed(now(), Input::Restart);
        }
        if control.kick != self.seen.kick {
            self.feed(now(), Input::Kick);
        }
        self.seen = control;
    }

    /// The pending FIFO, through `poll_space` and `retry`, while the
    /// poll's `turns` last. Once they run out with the FIFO not empty, the
    /// task is woken and the other arms still run this round.
    fn drain(&mut self, cx: &mut Context<'_>, turns: &mut usize) -> bool {
        let mut busy = false;
        while !self.fifo.is_empty() {
            if *turns == 0 {
                cx.waker().wake_by_ref();
                break;
            }
            *turns -= 1;
            let sink = match self.fifo.slots[0] {
                None => break,
                Some(Entry::Held { sink, .. }) => sink,
                Some(_) => {
                    self.offer_front();
                    busy = true;
                    continue;
                }
            };
            match self.protocol.poll_space(sink, cx) {
                Poll::Pending => break,
                // A closed sink: the entry counts as delivered.
                Poll::Ready(Err(_)) => self.held_delivered(None),
                Poll::Ready(Ok(())) => match self.protocol.retry(sink) {
                    Delivery::Full(next) => {
                        if let Some(Entry::Held { sink, .. }) = &mut self.fifo.slots[0] {
                            *sink = next;
                        }
                    }
                    answer => self.held_delivered(Some(answer)),
                },
            }
            busy = true;
        }
        if busy && self.fifo.is_empty() {
            self.feed(now(), Input::Resumed);
        }
        busy
    }

    /// The front entry was delivered (or its sink is gone).
    fn held_delivered(&mut self, answer: Option<Delivery>) {
        let Some(Entry::Held { what, .. }) = self.fifo.pop() else {
            return;
        };
        match what {
            Held::State(state) => {
                self.feed(now(), Input::Delivered(state));
                if let Some(Delivery::End(retry)) = answer {
                    self.ended(now(), Input::Ended(retry));
                }
            }
            Held::Item { at, stream } => {
                if let Some(Delivery::End(retry)) = answer {
                    if self.current(stream) {
                        self.ended(now(), Input::Ended(retry));
                    }
                    return;
                }
                self.item_delivered(at, stream);
            }
        }
    }

    /// Offers the front entry, not offered yet, to the protocol.
    fn offer_front(&mut self) {
        match self.fifo.pop() {
            Some(Entry::State(state)) => self.offer_state(state),
            Some(Entry::Item {
                rx,
                item,
                stream,
                renewed,
            }) => self.offer_item(rx, item, stream, renewed),
            Some(held @ Entry::Held { .. }) => self.fifo.push_front(held),
            None => {}
        }
    }

    /// Queues `state` for the ordered sink: at once with nothing pending,
    /// else at the tail.
    fn deliver_state(&mut self, state: State) {
        if self.fifo.is_empty() {
            self.offer_state(state);
        } else {
            self.fifo.push_state(state);
        }
    }

    fn offer_state(&mut self, state: State) {
        match self.protocol.state(state) {
            Delivery::Full(sink) => self.hold(sink, Held::State(state)),
            Delivery::End(retry) => {
                self.feed(now(), Input::Delivered(state));
                self.ended(now(), Input::Ended(retry));
            }
            _ => self.feed(now(), Input::Delivered(state)),
        }
    }

    /// Queues an item for its sinks: at once with nothing pending, else at
    /// the tail.
    fn deliver_item(&mut self, rx: Rx, item: C::Item, stream: u32, renewed: bool) {
        if self.fifo.is_empty() {
            self.offer_item(rx, item, stream, renewed);
        } else {
            self.fifo.push(Entry::Item {
                rx,
                item,
                stream,
                renewed,
            });
        }
    }

    fn offer_item(&mut self, rx: Rx, mut item: C::Item, stream: u32, renewed: bool) {
        let current = self.current(stream);
        match self.protocol.received(rx, &mut item) {
            Delivery::Full(sink) => {
                self.hold(sink, Held::Item { at: rx.at, stream });
            }
            Delivery::End(retry) => {
                // Now, not when it was read: an item offered from the FIFO
                // may have waited.
                if current {
                    self.ended(now(), Input::Ended(retry));
                }
            }
            Delivery::NewGen if current => {
                debug_assert!(!renewed, "a second NewGen for item {}", rx.n);
                if renewed {
                    self.item_delivered(rx.at, stream);
                    return;
                }
                self.feed(rx.at, Input::NewGen);
                let generation = self.machine.state().generation();
                self.deliver_item(Rx { generation, ..rx }, item, stream, true);
            }
            // Delivered; or `NewGen` for an item of a dropped stream, which
            // is dropped: the protocol pushed nothing, and its generation
            // can never be Live.
            _ => self.item_delivered(rx.at, stream),
        }
    }

    /// A refused entry waits at the front; the read pauses.
    fn hold(&mut self, sink: SinkId, what: Held) {
        let was_empty = self.fifo.is_empty();
        self.fifo.push_front(Entry::Held { sink, what });
        if was_empty {
            self.feed(now(), Input::Paused);
        }
    }

    /// An item read at `at` was delivered: it counts only for the stream
    /// still held.
    fn item_delivered(&mut self, at: Instant, stream: u32) {
        if self.current(stream) {
            self.probe.store_last_rx(at);
            self.feed(at, Input::Item(at));
        }
    }

    /// Whether `stream` is the stream held now.
    const fn current(&self, stream: u32) -> bool {
        self.stream.is_some() && stream == self.stream_id
    }

    /// The connect in flight.
    fn poll_connect(&mut self, cx: &mut Context<'_>) -> bool {
        let Some(opening) = self.opening.as_mut() else {
            return false;
        };
        let Poll::Ready(result) = opening.as_mut().poll(cx) else {
            return false;
        };
        self.opening = None;
        match result {
            Ok(stream) => {
                if self.machine.switching() {
                    self.next = Some(stream);
                } else {
                    self.stream = Some(stream);
                    self.stream_id = self.next_id;
                }
                self.feed(now(), Input::Connected);
                self.take_want();
            }
            Err(error) => self.feed(now(), Input::Refused(&error)),
        }
        true
    }

    /// A want set during an open is taken once the open ends.
    fn take_want(&mut self) {
        if self.want_new && self.machine.streaming() {
            self.feed(now(), Input::Want);
        }
    }

    /// A read arm, only while nothing is pending: at most `share` of the
    /// poll's `reads` left (at most [`READS`] items a poll, over both
    /// arms), each spending tokio's budget, the cancel checked per item.
    /// `NEXT` reads a switch's new stream, only until its open; else the
    /// link's stream (during a switch, the old one).
    fn read<const NEXT: bool>(
        &mut self,
        cx: &mut Context<'_>,
        cancel: &Cancel,
        reads: &mut usize,
        share: usize,
    ) -> Read {
        let mut read = Read::Idle;
        let stop = reads.saturating_sub(share);
        while *reads > stop {
            if !self.fifo.is_empty() || (NEXT && !self.machine.opening(true)) {
                return read;
            }
            if cancel.is_cancelled() {
                return read;
            }
            let held = if NEXT {
                self.next.as_mut()
            } else {
                self.stream.as_mut()
            };
            let Some(stream) = held else {
                return read;
            };
            let Poll::Ready(coop) = tokio::task::coop::poll_proceed(cx) else {
                return Read::Yield;
            };
            let polled = Pin::new(stream).poll_next(cx);
            if polled.is_ready() {
                coop.made_progress();
                read = Read::Busy;
                *reads -= 1;
            }
            match polled {
                Poll::Pending => return read,
                // The new stream's ends are the open's (no switch yet).
                Poll::Ready(None) if NEXT => self.feed(now(), Input::Finished),
                Poll::Ready(Some(Err(error))) if NEXT => self.feed(now(), Input::Failed(&error)),
                Poll::Ready(None) => self.ended(now(), Input::Finished),
                Poll::Ready(Some(Err(error))) => self.ended(now(), Input::Failed(&error)),
                Poll::Ready(Some(Ok(item))) => {
                    let opening = NEXT || self.machine.opening(false);
                    self.on_item(item, opening);
                }
            }
        }
        if *reads > 0 {
            // This arm's share is spent; the other arm reads the rest.
            return read;
        }
        cx.waker().wake_by_ref();
        Read::Yield
    }

    /// The link's stream ended (`Finished`, `Failed` or the protocol's
    /// `Ended`). While a switch's old stream is held that is the old
    /// stream: a stop closes the link, any other end retires it. Once it
    /// retired, an end the protocol gives is the new open's.
    fn ended(&mut self, at: Instant, end: Input<'_, C::Error>) {
        let input = if self.stream.is_none() || !self.machine.switching() {
            end
        } else if let Input::Ended(retry) = end {
            Input::OldEnded(Some(retry))
        } else {
            Input::OldEnded(None)
        };
        self.feed(at, input);
    }

    /// One item read: before its stream's open (`opening`), to
    /// `opening()`; after it, delivered.
    fn on_item(&mut self, mut item: C::Item, opening: bool) {
        let at = now();
        self.n += 1;
        self.probe.store_received(self.n);
        let rx = Rx {
            generation: self.machine.state().generation(),
            n: self.n,
            at,
        };
        if !opening {
            self.deliver_item(rx, item, self.stream_id, false);
            return;
        }
        match self.protocol.opening(rx, &mut item) {
            Opening::Open => {
                // A switch's new stream is the link's stream from here.
                self.feed(at, Input::Opened(at));
                let generation = self.machine.state().generation();
                self.deliver_item(Rx { generation, ..rx }, item, self.stream_id, false);
                self.take_want();
            }
            Opening::Wait => {}
            Opening::End(retry) => self.feed(at, Input::Ended(retry)),
        }
    }

    /// The one timer: re-set only when the deadline moved earlier than the
    /// one it is set for. A later deadline lets it fire early, and the
    /// machine takes an early `Fired` as nothing.
    fn poll_timer(&mut self, cx: &mut Context<'_>, mut timer: Pin<&mut Sleep>) -> bool {
        let Some(deadline) = self.machine.deadline() else {
            return false;
        };
        if self.armed.is_none_or(|armed| deadline < armed) {
            timer
                .as_mut()
                .reset(tokio::time::Instant::from_std(deadline));
            self.armed = Some(deadline);
        }
        if timer.as_mut().poll(cx).is_pending() {
            return false;
        }
        self.armed = None;
        self.feed(now(), Input::Fired);
        true
    }

    /// Feeds `input` to the machine, `classify` answered by the protocol,
    /// and does what the step says.
    fn feed(&mut self, now: Instant, input: Input<'_, C::Error>) {
        let protocol = &mut self.protocol;
        let step = self
            .machine
            .step(now, input, &mut |end, cx| protocol.classify(end, cx));
        self.apply(step);
    }

    fn apply(&mut self, step: Step) {
        if let Some(word) = step.publish {
            self.probe.store_word(word);
            if let Some(publish) = &mut self.publish {
                publish.store(word);
            }
        }
        match step.action {
            Action::None => {}
            Action::Connect => self.start_open(),
            Action::Drop => self.drop_stream(),
            Action::Reopen => {
                self.drop_stream();
                self.start_open();
            }
            Action::Switch => {
                self.stream = self.next.take();
                self.stream_id = self.next_id;
            }
            Action::Retire => self.stream = None,
        }
        if let Some(state) = step.deliver {
            self.deliver_state(state);
        }
    }

    /// The request with the newest want and the attempt, then the
    /// connect, boxed. A switch's stream stays held.
    fn start_open(&mut self) {
        self.want_new = false;
        let attempt = self.machine.attempt();
        let request = self.protocol.request(Open {
            attempt,
            want: self.want.take_latest(),
        });
        self.opening = Some(Box::pin(self.connect.connect(request)));
        self.next_id = self.next_id.wrapping_add(1);
    }

    /// Drops the stream, the connect in flight and a switch's new stream.
    fn drop_stream(&mut self) {
        self.opening = None;
        self.stream = None;
        self.next = None;
    }
}
