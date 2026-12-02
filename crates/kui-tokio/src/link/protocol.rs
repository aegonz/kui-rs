//! What a link is built from: the transport ([`Connect`]) and the app's
//! protocol ([`Protocol`]), and the values they exchange with the
//! supervisor (MT-D1 §3.1, KA3, KA5).

use std::future::Future;
use std::task::{Context, Poll};
use std::time::Instant;

use super::machine::{ClassifyCx, End, Retry};
use super::state::{Gen, State};

/// One item's facts: its generation, its index on this link, and when the
/// supervisor read it from the transport.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rx {
    /// The generation it belongs to: the link's at the read, or the next
    /// one when the protocol answered [`Delivery::NewGen`] for it.
    pub generation: Gen,
    /// Its index on this link: 1, 2, ... across every stream and
    /// generation, never reused.
    pub n: u64,
    /// When the supervisor read it, on the runtime's clock (the same
    /// monotonic clock as an input's timestamp).
    pub at: Instant,
}

/// One of the protocol's sinks, named by the protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SinkId(pub u8);

/// From [`Protocol::poll_space`] only: the sink's window closed. The entry
/// it refused counts as delivered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gone;

/// What became of a push into the protocol's sinks.
#[must_use]
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Delivered: into every sink it goes to, or none.
    Delivered,
    /// This sink is full; the protocol keeps what it refused, as
    /// [`crate::Sender::retry`] does, and pushes it again at
    /// [`Protocol::retry`]. Reading stops until it is delivered.
    Full(SinkId),
    /// The protocol ends the stream, with this retry. From
    /// [`Protocol::received`] the item is not delivered.
    End(Retry),
    /// From [`Protocol::received`] only: the item starts a new generation.
    /// The link queues `Live` at the next generation, then calls
    /// `received` again with the same item at that generation. Once per
    /// item (a second panics in debug). An item of a stream the link has
    /// already dropped (a wake, a new want) is not offered again: its
    /// generation can never be Live, so it is the one item read that no
    /// sink gets outside a cancel or [`Gone`].
    NewGen,
}

/// What [`Protocol::opening`] makes of an item read before the stream is
/// open.
#[must_use]
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// This item opens the stream: `Live` at the next generation is
    /// queued, then the item goes to [`Protocol::received`].
    Open,
    /// Not yet: the item is dropped (counted in [`super::Probe::received`],
    /// never in `last_rx`).
    Wait,
    /// The open failed: the stream ends with this retry.
    End(Retry),
}

/// What an open's request is built from.
#[non_exhaustive]
#[derive(Debug)]
pub struct Open<'a, W> {
    /// The attempt this open is: 0 for the first after a healthy run.
    pub attempt: u16,
    /// The newest want.
    pub want: &'a W,
}

/// The transport: one server stream per request (KA3). A gRPC adapter
/// implements it; tests implement it with a script.
pub trait Connect: Send + 'static {
    /// One open's request: the want and whatever the protocol adds.
    type Request: Send + 'static;
    /// One item of a stream.
    type Item: Send + 'static;
    /// A refused connect's, or a failed stream's, error.
    type Error: Send + 'static;
    /// An open stream.
    type Stream: futures_core::Stream<Item = Result<Self::Item, Self::Error>>
        + Send
        + Unpin
        + 'static;
    /// A connect in flight. It need not be `Unpin`: the supervisor boxes
    /// each one (one allocation per open).
    type Opening: Future<Output = Result<Self::Stream, Self::Error>> + Send + 'static;

    /// Starts a connect with `request`.
    fn connect(&mut self, request: Self::Request) -> Self::Opening;
}

/// The app's protocol, sans-IO. It holds its sinks' producer ends and runs
/// on the link's task; only these calls deliver a stream's items and the
/// link's [`State`] into sinks, in one order (MT-D1 §3.2).
pub trait Protocol<C: Connect>: Send + 'static {
    /// What the app asks the stream for. A new one reopens the stream.
    type Want: Send + 'static;

    /// Builds an open's request: the want, plus what the protocol learned
    /// (a lease to replace). Called once per open, with the newest want.
    fn request(&mut self, open: Open<'_, Self::Want>) -> C::Request;

    /// Judges an item read before the stream is open (only with an
    /// `open_timeout`). Delivers nothing: the open's state comes first.
    fn opening(&mut self, rx: Rx, item: &mut C::Item) -> Opening {
        let _ = (rx, item);
        Opening::Open
    }

    /// Delivers an item of the open stream.
    fn received(&mut self, rx: Rx, item: &mut C::Item) -> Delivery;

    /// Delivers a change of the link's state, in order with the items
    /// around it (KA5). The default delivers it nowhere.
    fn state(&mut self, state: State) -> Delivery {
        let _ = state;
        Delivery::Delivered
    }

    /// Ready when `sink` has room again, or has closed ([`Gone`]).
    fn poll_space(&mut self, sink: SinkId, cx: &mut Context<'_>) -> Poll<Result<(), Gone>>;

    /// Pushes again what `sink` refused: after a fan-out, only that sink's
    /// part.
    fn retry(&mut self, sink: SinkId) -> Delivery;

    /// Decides what follows an end (KA1). The default waits a backoff draw.
    fn classify(&mut self, end: End<'_, C::Error>, cx: &mut ClassifyCx<'_>) -> Retry {
        let _ = (end, cx);
        Retry::Backoff
    }
}
