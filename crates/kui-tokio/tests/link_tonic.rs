//! MT-4 (K3a): the tonic adapter. A fake gRPC server on loopback streams
//! through a link into an ordered `Inbox` and a `LatestMap`. Each open
//! carries a fresh request (KA3) on a connection of its own (D11), a switch
//! reads the old stream until the new one opens, unary calls share one
//! connection of their own, a message over the 4 MiB limit fails its
//! stream, a refused connect is `Unavailable`, and HTTP/2 keepalive finds a
//! half-open connection.
//!
//! Real sockets and real time: each wait polls, bounded in the test's own
//! counted time (`timing`), which a stop of the test run (a timing check's
//! freeze) barely moves (F-996).

use std::convert::Infallible;
use std::future::{Future, Ready, ready};
use std::marker::PhantomData;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use bytes::{Buf, BufMut};
use kui_core::cells::Changes;
use kui_core::inbox::{Budget, Inbox, Never, TryPushError};
use kui_core::latest_map::{LatestMap, LatestMapTx};
use kui_tokio::adapt::tonic::{Profile, server_stream};
use kui_tokio::link::{
    Backoff, ClassifyCx, Connect, Delivery, End, Gen, Gone, Link, Open, Opening, Phase, Protocol,
    Retry, Rx, SinkId, Spec, State, Why,
};
use kui_tokio::{Scope, Sender};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::runtime::Runtime;
use tokio::sync::{mpsc, oneshot};
use tonic::body::Body;
use tonic::codec::{Codec, DecodeBuf, Decoder, EncodeBuf, Encoder};
use tonic::codegen::Service;
use tonic::codegen::http;
use tonic::server::{Grpc, ServerStreamingService, UnaryService};
use tonic::transport::Endpoint;
use tonic::transport::server::TcpIncoming;
use tonic::{Code, Status};

mod timing;

const STREAM: &str = "/kui.test.Feed/Stream";
const ECHO: &str = "/kui.test.Feed/Echo";

const fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- The messages and their codec ----

/// An open's request: the want and the open's attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ask {
    want: u64,
    attempt: u16,
}

/// One item of the fake feed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    /// The stream's first item: it opens the stream, for this want.
    Open(u64),
    /// A key's newest value.
    Value(u16, u64),
    /// A message of this many bytes of padding (the decode limit).
    Blob(usize),
}

/// A message's bytes.
trait Wire: Sized {
    fn put(&self, dst: &mut EncodeBuf<'_>);
    fn get(src: &mut DecodeBuf<'_>) -> Result<Self, Status>;
}

impl Wire for Ask {
    fn put(&self, dst: &mut EncodeBuf<'_>) {
        dst.put_u64(self.want);
        dst.put_u16(self.attempt);
    }

    fn get(src: &mut DecodeBuf<'_>) -> Result<Self, Status> {
        if src.remaining() != 10 {
            return Err(Status::internal("an ask is 10 bytes"));
        }
        Ok(Self {
            want: src.get_u64(),
            attempt: src.get_u16(),
        })
    }
}

impl Wire for Item {
    fn put(&self, dst: &mut EncodeBuf<'_>) {
        match *self {
            Self::Open(want) => {
                dst.put_u8(1);
                dst.put_u64(want);
            }
            Self::Value(key, value) => {
                dst.put_u8(2);
                dst.put_u16(key);
                dst.put_u64(value);
            }
            Self::Blob(len) => {
                dst.put_u8(3);
                dst.put_bytes(0, len);
            }
        }
    }

    fn get(src: &mut DecodeBuf<'_>) -> Result<Self, Status> {
        let item = match src.get_u8() {
            1 => Self::Open(src.get_u64()),
            2 => Self::Value(src.get_u16(), src.get_u64()),
            3 => {
                let len = src.remaining();
                src.advance(len);
                Self::Blob(len)
            }
            _ => return Err(Status::internal("an unknown item")),
        };
        Ok(item)
    }
}

/// Encodes `E`, decodes `D`.
struct Fixed<E, D>(PhantomData<fn() -> (E, D)>);

impl<E, D> Default for Fixed<E, D> {
    fn default() -> Self {
        Self(PhantomData)
    }
}

impl<E, D> Clone for Fixed<E, D> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl<E: Wire + Send + 'static, D: Wire + Send + 'static> Codec for Fixed<E, D> {
    type Encode = E;
    type Decode = D;
    type Encoder = Self;
    type Decoder = Self;

    fn encoder(&mut self) -> Self {
        Self::default()
    }

    fn decoder(&mut self) -> Self {
        Self::default()
    }
}

impl<E: Wire, D> Encoder for Fixed<E, D> {
    type Item = E;
    type Error = Status;

    fn encode(&mut self, item: E, dst: &mut EncodeBuf<'_>) -> Result<(), Status> {
        item.put(dst);
        Ok(())
    }
}

impl<E, D: Wire> Decoder for Fixed<E, D> {
    type Item = D;
    type Error = Status;

    fn decode(&mut self, src: &mut DecodeBuf<'_>) -> Result<Option<D>, Status> {
        D::get(src).map(Some)
    }
}

// ---- The fake server ----

/// A stream call the server took.
struct Call {
    /// Its items: the test sends them.
    tx: mpsc::Sender<Result<Item, Status>>,
    ask: Ask,
    /// The `authorization` the request carried.
    token: String,
    /// The client's end of the connection.
    peer: Option<SocketAddr>,
}

#[derive(Clone, Default)]
struct Fake {
    calls: Arc<Mutex<Vec<Call>>>,
    /// The client's end of each unary call's connection.
    unary: Arc<Mutex<Vec<Option<SocketAddr>>>>,
}

impl Fake {
    /// The `i`th stream call's sender, once it came.
    fn call(&self, i: usize) -> Option<mpsc::Sender<Result<Item, Status>>> {
        lock(&self.calls).get(i).map(|call| call.tx.clone())
    }

    fn calls(&self) -> usize {
        lock(&self.calls).len()
    }
}

/// A call's items, as the test sends them.
struct Script(mpsc::Receiver<Result<Item, Status>>);

impl futures_core::Stream for Script {
    type Item = Result<Item, Status>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.0.poll_recv(cx)
    }
}

struct StreamCall(Fake);

impl ServerStreamingService<Ask> for StreamCall {
    type Response = Item;
    type ResponseStream = Script;
    type Future = Ready<Result<tonic::Response<Script>, Status>>;

    fn call(&mut self, request: tonic::Request<Ask>) -> Self::Future {
        let token = request
            .metadata()
            .get("authorization")
            .and_then(|token| token.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let peer = request.remote_addr();
        let (tx, rx) = mpsc::channel(1_024);
        lock(&self.0.calls).push(Call {
            tx,
            ask: request.into_inner(),
            token,
            peer,
        });
        ready(Ok(tonic::Response::new(Script(rx))))
    }
}

struct EchoCall(Fake);

impl UnaryService<Ask> for EchoCall {
    type Response = Ask;
    type Future = Ready<Result<tonic::Response<Ask>, Status>>;

    fn call(&mut self, request: tonic::Request<Ask>) -> Self::Future {
        lock(&self.0.unary).push(request.remote_addr());
        ready(Ok(tonic::Response::new(request.into_inner())))
    }
}

type Answer = Pin<Box<dyn Future<Output = Result<http::Response<Body>, Infallible>> + Send>>;

impl Service<http::Request<Body>> for Fake {
    type Response = http::Response<Body>;
    type Error = Infallible;
    type Future = Answer;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Infallible>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, request: http::Request<Body>) -> Answer {
        let fake = self.clone();
        match request.uri().path() {
            STREAM => Box::pin(async move {
                let mut grpc = Grpc::new(Fixed::<Item, Ask>::default());
                Ok(grpc.server_streaming(StreamCall(fake), request).await)
            }),
            ECHO => Box::pin(async move {
                let mut grpc = Grpc::new(Fixed::<Ask, Ask>::default());
                Ok(grpc.unary(EchoCall(fake), request).await)
            }),
            _ => Box::pin(ready(Ok(
                Status::unimplemented("no such method").into_http()
            ))),
        }
    }
}

/// The fake server, on a loopback port, until dropped.
struct Server {
    fake: Fake,
    addr: SocketAddr,
    _stop: oneshot::Sender<()>,
}

fn serve(rt: &Runtime) -> Server {
    let listener = rt
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("a port");
    let addr = listener.local_addr().expect("its address");
    let fake = Fake::default();
    let (stop, stopped) = oneshot::channel::<()>();
    let service = fake.clone();
    rt.spawn(async move {
        let incoming = TcpIncoming::from(listener);
        let _ = tonic::transport::Server::builder()
            .serve_with_incoming_shutdown(service, incoming, async {
                let _ = stopped.await;
            })
            .await;
    });
    Server {
        fake,
        addr,
        _stop: stop,
    }
}

// ---- The app's side: a protocol into an inbox and a latest map ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Ev {
    #[default]
    Filler,
    State(State),
    /// A stream's open item, at its generation.
    Opened(u64, Gen),
}

/// What the protocol saw end, by kind and code.
type Ends = Arc<Mutex<Vec<(&'static str, Code)>>>;

struct Desk {
    ordered: Sender<Ev>,
    values: LatestMapTx<u16, u64>,
    /// The bytes of padding delivered.
    padding: Arc<AtomicUsize>,
    ends: Ends,
}

impl Desk {
    fn push(&mut self, ev: Ev) -> Delivery {
        match self.ordered.try_send_with(|slot| *slot = ev) {
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => Delivery::Full(SinkId(0)),
        }
    }
}

impl<C> Protocol<C> for Desk
where
    C: Connect<Request = Ask, Item = Item, Error = Status>,
{
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Ask {
        Ask {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn opening(&mut self, _rx: Rx, item: &mut Item) -> Opening {
        if matches!(item, Item::Open(_)) {
            Opening::Open
        } else {
            Opening::Wait
        }
    }

    fn received(&mut self, rx: Rx, item: &mut Item) -> Delivery {
        match *item {
            Item::Open(want) => self.push(Ev::Opened(want, rx.generation)),
            Item::Value(key, value) => {
                let _ = self.values.set(key, value);
                Delivery::Delivered
            }
            Item::Blob(len) => {
                self.padding.fetch_add(len, Ordering::Relaxed);
                Delivery::Delivered
            }
        }
    }

    fn state(&mut self, state: State) -> Delivery {
        self.push(Ev::State(state))
    }

    fn poll_space(&mut self, _sink: SinkId, cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        self.ordered.poll_ready(cx).map_err(|_| Gone)
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        match self.ordered.retry() {
            Ok(()) | Err(TryPushError::Closed(())) => Delivery::Delivered,
            Err(TryPushError::Full(())) => Delivery::Full(SinkId(0)),
        }
    }

    fn classify(&mut self, end: End<'_, Status>, _cx: &mut ClassifyCx) -> Retry {
        let seen = match end {
            End::Refused(status) => ("refused", status.code()),
            End::Failed(status) => ("failed", status.code()),
            End::Finished => ("finished", Code::Ok),
            End::TimedOut(_) => ("timed out", Code::DeadlineExceeded),
            _ => ("other", Code::Unknown),
        };
        lock(&self.ends).push(seen);
        Retry::Backoff
    }
}

/// A link to the fake server through the adapter, and the window's ends of
/// its sinks, drained by the test.
struct App {
    link: Link<u64>,
    inbox: Inbox<Ev>,
    values: LatestMap<u16, u64>,
    seen: Vec<Ev>,
    /// Each key's newest value drained.
    rows: [u64; 16],
    padding: Arc<AtomicUsize>,
    ends: Ends,
    _scope: Scope,
}

impl App {
    fn open(rt: &Runtime, addr: SocketAddr, profile: Profile) -> Self {
        let changes = Changes::new(64, || {});
        let (inbox, ordered) = Inbox::new(&changes, 1_024, Never);
        let (values, values_tx) = LatestMap::new(&changes, 16, 0);
        let padding = Arc::default();
        let ends = Ends::default();
        let desk = Desk {
            ordered: Sender::new(ordered),
            values: values_tx,
            padding: Arc::clone(&padding),
            ends: Arc::clone(&ends),
        };
        let endpoint = Endpoint::from_shared(format!("http://{addr}")).expect("an endpoint");
        let mut opens = 0_u32;
        // A fresh request per open (KA3): its token counts the opens.
        let connect = server_stream(
            endpoint,
            STREAM,
            Fixed::<Ask, Item>::default(),
            move |ask: Ask| {
                opens += 1;
                let mut request = tonic::Request::new(ask);
                let token = format!("Bearer t{opens}").parse().expect("a token");
                request.metadata_mut().insert("authorization", token);
                request
            },
        )
        .profile(profile);
        let spec = Spec::default()
            .open_timeout(Some(Duration::from_secs(5)))
            .backoff(Backoff {
                base: ms(20),
                cap: ms(100),
                reset_after: Duration::from_mins(1),
            });
        let scope = Scope::new(rt.handle());
        let link = Link::open(&scope, connect, desk, 1, spec).expect("an open scope");
        Self {
            link,
            inbox,
            values,
            seen: Vec::new(),
            rows: [0; 16],
            padding,
            ends,
            _scope: scope,
        }
    }

    /// Drains both sinks into `seen` and `rows`.
    fn drain(&mut self) {
        let Self {
            inbox,
            values,
            seen,
            rows,
            ..
        } = self;
        inbox.drain(Budget::UNLIMITED, |ev| seen.push(*ev));
        values.drain(Budget::UNLIMITED, |key, value| {
            rows[usize::from(key)] = value;
        });
    }

    /// Drains until `done`, for up to a minute of the test's own counted
    /// time (`timing`); true if done.
    fn until(&mut self, rt: &Runtime, mut done: impl FnMut(&Self) -> bool) -> bool {
        let mut running = timing::Running::new();
        loop {
            self.drain();
            if done(self) {
                return true;
            }
            if running.poll() >= timing::MUST_COME {
                return false;
            }
            rt.block_on(async { tokio::time::sleep(ms(1)).await });
        }
    }

    fn states(&self) -> Vec<State> {
        self.seen
            .iter()
            .filter_map(|ev| match ev {
                Ev::State(state) => Some(*state),
                _ => None,
            })
            .collect()
    }

    fn ends(&self) -> Vec<(&'static str, Code)> {
        lock(&self.ends).clone()
    }
}

fn runtime() -> Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("a runtime")
}

/// Waits until `done`, for up to a minute of the test's own counted time
/// (`timing`: a stop of the test run, a timing check's freeze, counts
/// little of it); true if done.
fn wait(rt: &Runtime, mut done: impl FnMut() -> bool) -> bool {
    let mut running = timing::Running::new();
    while !done() {
        if running.poll() >= timing::MUST_COME {
            return false;
        }
        rt.block_on(async { tokio::time::sleep(ms(1)).await });
    }
    true
}

const fn live(generation: u32) -> State {
    State::new(Phase::Live, Why::None, 0, Gen(generation))
}

fn send(tx: &mpsc::Sender<Result<Item, Status>>, items: &[Item]) {
    for item in items {
        tx.try_send(Ok(*item)).expect("room in the call's queue");
    }
}

/// MT-4's exit: the fake server streams through the link into the inbox
/// and the latest map. A want switches make-before-break: the old stream
/// is still read until the new one's open, which comes on a connection of
/// its own with a fresh token. Two unary calls share one more connection.
#[test]
fn a_fake_server_streams_through_the_link_into_an_inbox_and_a_latest_map() {
    let rt = runtime();
    let server = serve(&rt);
    let fake = &server.fake;
    let mut app = App::open(&rt, server.addr, Profile::default());
    assert!(wait(&rt, || fake.calls() == 1), "the first call");
    let first = fake.call(0).expect("the first call");
    send(&first, &[Item::Value(3, 5), Item::Open(1)]);
    send(
        &first,
        &(0..8)
            .map(|key| Item::Value(key, 100 + u64::from(key)))
            .collect::<Vec<_>>(),
    );
    send(&first, &[Item::Value(3, 999)]);
    assert!(app.until(&rt, |app| app.rows[3] == 999 && app.rows[7] == 107));
    assert_eq!(app.seen, [Ev::State(live(1)), Ev::Opened(1, Gen(1))]);
    assert_eq!(app.rows[..8], [100, 101, 102, 999, 104, 105, 106, 107]);

    // The switch: the old stream is read until the new one opens.
    app.link.set_want(2).expect("the link runs");
    assert!(wait(&rt, || fake.calls() == 2), "the switch's call");
    send(&first, &[Item::Value(3, 1_000)]);
    assert!(
        app.until(&rt, |app| app.rows[3] == 1_000),
        "the old stream is still read"
    );
    let second = fake.call(1).expect("the second call");
    send(&second, &[Item::Open(2), Item::Value(3, 2_000)]);
    assert!(app.until(&rt, |app| app.rows[3] == 2_000));
    assert_eq!(
        app.seen,
        [
            Ev::State(live(1)),
            Ev::Opened(1, Gen(1)),
            Ev::State(live(2)),
            Ev::Opened(2, Gen(2))
        ]
    );
    assert!(
        wait(&rt, || first.is_closed()),
        "the old stream ends at the switch"
    );

    // Unary calls: one connection of their own.
    let unary = {
        let _runtime = rt.enter();
        Profile::default()
            .unary(Endpoint::from_shared(format!("http://{}", server.addr)).expect("an endpoint"))
    };
    for want in [7, 8] {
        let mut grpc = tonic::client::Grpc::new(unary.clone());
        let ask = Ask { want, attempt: 0 };
        let answer = rt.block_on(async {
            grpc.ready().await.expect("the unary connection");
            grpc.unary(
                tonic::Request::new(ask),
                http::uri::PathAndQuery::from_static(ECHO),
                Fixed::<Ask, Ask>::default(),
            )
            .await
        });
        assert_eq!(answer.expect("an echo").into_inner(), ask);
    }

    let calls: Vec<(u64, u16, String, Option<SocketAddr>)> = lock(&fake.calls)
        .iter()
        .map(|call| {
            (
                call.ask.want,
                call.ask.attempt,
                call.token.clone(),
                call.peer,
            )
        })
        .collect();
    let opens: Vec<_> = calls.iter().map(|c| (c.0, c.1, c.2.as_str())).collect();
    assert_eq!(
        opens,
        [(1, 0, "Bearer t1"), (2, 0, "Bearer t2")],
        "a fresh request per open"
    );
    let unary = lock(&fake.unary).clone();
    let peers = [calls[0].3, calls[1].3, unary[0]];
    assert!(peers.iter().all(Option::is_some), "{peers:?}");
    assert!(
        peers[0] != peers[1] && peers[0] != peers[2] && peers[1] != peers[2],
        "a connection per stream, one more for unary calls: {peers:?}"
    );
    assert_eq!(unary[0], unary[1], "the unary calls share theirs");
}

/// Under `profile`, a message at its decode limit is delivered; one byte
/// more fails the stream with `OutOfRange`, and the link reconnects.
fn over_the_limit(profile: Profile) {
    let rt = runtime();
    let server = serve(&rt);
    let fake = &server.fake;
    let mut app = App::open(&rt, server.addr, profile);
    assert!(wait(&rt, || fake.calls() == 1));
    let first = fake.call(0).expect("the first call");
    // The tag byte and the padding: the limit exactly, then one byte more.
    let limit = profile.decode_limit;
    send(&first, &[Item::Open(1), Item::Blob(limit - 1)]);
    assert!(app.until(&rt, |app| app.padding.load(Ordering::Relaxed) == limit - 1));
    assert!(app.ends().is_empty());
    send(&first, &[Item::Blob(limit)]);
    assert!(app.until(&rt, |app| !app.ends().is_empty()));
    assert_eq!(app.ends(), [("failed", Code::OutOfRange)]);
    assert_eq!(
        app.padding.load(Ordering::Relaxed),
        limit - 1,
        "not delivered"
    );
    assert!(wait(&rt, || fake.calls() == 2), "the link reconnects");
    assert_eq!(
        lock(&fake.calls)[1].ask,
        Ask {
            want: 1,
            attempt: 1
        }
    );
}

/// The default decode limit, 4 MiB, holds; a profile's own limit, above
/// tonic's default, is the one a stream gets.
#[test]
fn a_message_over_the_decode_limit_fails_its_stream() {
    assert_eq!(Profile::default().decode_limit, 4 << 20);
    over_the_limit(Profile::default());
    over_the_limit(Profile {
        decode_limit: 6 << 20,
        ..Profile::default()
    });
}

/// A connect to a port nothing listens on is refused, `Unavailable`.
#[test]
fn a_refused_connect_is_unavailable() {
    let rt = runtime();
    let addr = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("its address")
    };
    let mut app = App::open(&rt, addr, Profile::default());
    assert!(app.until(&rt, |app| !app.ends().is_empty()));
    assert_eq!(app.ends()[0], ("refused", Code::Unavailable));
    assert_eq!(app.link.state().phase(), Phase::Reconnecting);
}

// ---- Keepalive: a proxy whose path dies without a reset ----

/// A TCP proxy in front of the server. Frozen, it drops every byte both
/// ways and keeps both sockets open: a path that died with no reset.
/// `closed` counts the connections the client closed.
struct Proxy {
    addr: SocketAddr,
    frozen: Arc<AtomicBool>,
    closed: Arc<AtomicUsize>,
}

/// Copies `from` to `to` until `from` ends, counting that end in `ends`.
async fn pump(
    mut from: OwnedReadHalf,
    mut to: OwnedWriteHalf,
    frozen: Arc<AtomicBool>,
    ends: Option<Arc<AtomicUsize>>,
) {
    let mut buf = vec![0; 64 << 10];
    loop {
        let n = from.read(&mut buf).await.unwrap_or(0);
        if n == 0 {
            if let Some(ends) = ends {
                ends.fetch_add(1, Ordering::Relaxed);
            }
            return;
        }
        if frozen.load(Ordering::Relaxed) {
            continue;
        }
        if to.write_all(&buf[..n]).await.is_err() {
            return;
        }
    }
}

fn proxy(rt: &Runtime, to: SocketAddr) -> Proxy {
    let listener = rt
        .block_on(TcpListener::bind("127.0.0.1:0"))
        .expect("a port");
    let addr = listener.local_addr().expect("its address");
    let frozen = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicUsize::new(0));
    let (shared, ends) = (Arc::clone(&frozen), Arc::clone(&closed));
    rt.spawn(async move {
        while let Ok((inbound, _)) = listener.accept().await {
            let Ok(outbound) = tokio::net::TcpStream::connect(to).await else {
                continue;
            };
            let (in_read, in_write) = inbound.into_split();
            let (out_read, out_write) = outbound.into_split();
            let client_end = Some(Arc::clone(&ends));
            tokio::spawn(pump(in_read, out_write, Arc::clone(&shared), client_end));
            tokio::spawn(pump(out_read, in_write, Arc::clone(&shared), None));
        }
    });
    Proxy {
        addr,
        frozen,
        closed,
    }
}

/// How long a frozen path takes to fail the stream under `profile`, or
/// `None` within 1.5 s, both in the test's own counted time (`timing`): a
/// stop of the test run inside the window counts little of it, and the
/// keepalive's overdue ping goes out at the resume.
fn half_open(profile: Profile) -> Option<Duration> {
    let rt = runtime();
    let server = serve(&rt);
    let path = proxy(&rt, server.addr);
    let mut app = App::open(&rt, path.addr, profile);
    assert!(wait(&rt, || server.fake.calls() == 1));
    let first = server.fake.call(0).expect("the first call");
    send(&first, &[Item::Open(1)]);
    assert!(app.until(&rt, |app| app.states() == [live(1)]));
    path.frozen.store(true, Ordering::Relaxed);
    let mut running = timing::Running::new();
    let mut took = Duration::ZERO;
    let failed = wait(&rt, || {
        took = running.poll();
        !lock(&app.ends).is_empty() || took > ms(1_500)
    });
    (failed && !app.ends().is_empty()).then_some(took)
}

/// HTTP/2 keepalive finds a half-open connection: with pings every 100 ms
/// and a 200 ms timeout, the frozen path fails the stream within 1.5 s.
/// The control: with pings every hour the link stays Live (an hour, not a
/// minute: a timing check's freeze stops the test run for minutes, and an
/// overdue ping at the resume would end the stream).
#[test]
fn keepalive_finds_a_half_open_connection() {
    let quick = Profile {
        keepalive: ms(100),
        keepalive_timeout: ms(200),
        ..Profile::default()
    };
    let found = half_open(quick).expect("the frozen path fails the stream");
    eprintln!("keepalive: the frozen path failed the stream after {found:?}");
    let slow = Profile {
        keepalive: Duration::from_hours(1),
        ..quick
    };
    assert_eq!(half_open(slow), None, "control: no ping, no end");
}

/// A switch closes the old stream's connection, not only its call, and
/// the link's close closes the last one: a stream's connection lives
/// exactly as long as its stream.
#[test]
fn a_streams_connection_closes_with_its_stream() {
    let rt = runtime();
    let server = serve(&rt);
    let path = proxy(&rt, server.addr);
    let mut app = App::open(&rt, path.addr, Profile::default());
    assert!(wait(&rt, || server.fake.calls() == 1));
    let first = server.fake.call(0).expect("the first call");
    send(&first, &[Item::Open(1)]);
    assert!(app.until(&rt, |app| app.states() == [live(1)]));
    app.link.set_want(2).expect("the link runs");
    assert!(wait(&rt, || server.fake.calls() == 2));
    let second = server.fake.call(1).expect("the second call");
    send(&second, &[Item::Open(2)]);
    assert!(app.until(&rt, |app| app.states() == [live(1), live(2)]));
    assert!(
        wait(&rt, || path.closed.load(Ordering::Relaxed) == 1),
        "the old stream's connection closes at the switch"
    );
    drop(app);
    assert!(
        wait(&rt, || path.closed.load(Ordering::Relaxed) == 2),
        "the last connection closes with the link"
    );
    assert!(wait(&rt, || second.is_closed()), "and its call ends");
}

/// The profile turns `TCP_NODELAY` on, also for an endpoint that turned
/// it off; and a transport's types follow from its codec alone.
#[test]
fn the_profile_sets_tcp_nodelay_and_the_codec_names_the_types() {
    let off = Endpoint::from_static("http://127.0.0.1:1").tcp_nodelay(false);
    assert!(Profile::default().endpoint(off.clone()).get_tcp_nodelay());
    // No annotation: the codec gives M and T, the closure then R.
    let _transport = server_stream(
        off,
        STREAM,
        Fixed::<Ask, Item>::default(),
        tonic::Request::new,
    );
}

/// A method path with a query is refused where the transport is made.
#[test]
#[should_panic(expected = "a method is a path")]
fn a_method_with_a_query_panics() {
    let endpoint = Endpoint::from_static("http://127.0.0.1:1");
    let _transport = server_stream(
        endpoint,
        "/kui.test.Feed/Stream?x=1",
        Fixed::<Ask, Item>::default(),
        tonic::Request::new,
    );
}

// ---- F-598's reading ----

/// Counts the items; delivers them nowhere.
struct Count(Arc<AtomicUsize>);

impl<C> Protocol<C> for Count
where
    C: Connect<Request = Ask, Item = Item, Error = Status>,
{
    type Want = u64;

    fn request(&mut self, open: Open<'_, u64>) -> Ask {
        Ask {
            want: *open.want,
            attempt: open.attempt,
        }
    }

    fn received(&mut self, _rx: Rx, _item: &mut Item) -> Delivery {
        self.0.fetch_add(1, Ordering::Relaxed);
        Delivery::Delivered
    }

    fn poll_space(&mut self, _sink: SinkId, _cx: &mut Context<'_>) -> Poll<Result<(), Gone>> {
        Poll::Ready(Ok(()))
    }

    fn retry(&mut self, _sink: SinkId) -> Delivery {
        Delivery::Delivered
    }
}

/// This thread's CPU time.
#[cfg(target_os = "macos")]
fn thread_cpu() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid timespec for the call to fill.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut now) };
    assert_eq!(status, 0, "the thread's CPU clock");
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// F-598's reading, run by hand (`cargo test --release -p kui-tokio
/// --features tonic --test link_tonic -- --ignored --nocapture f598`): a
/// million small items through the adapter and a link on a current-thread
/// runtime, its connection's tasks on the same thread, the server on a
/// runtime of its own. Prints the client thread's CPU time per item and
/// the wall time per item, then what one clock read costs inside the
/// runtime: the link's (tokio's, with this build's `test-util`) and std's.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "a reading, run by hand"]
fn f598_reading() {
    const ITEMS: usize = 1_000_000;
    let server_rt = runtime();
    let server = serve(&server_rt);
    let client = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    let count = Arc::new(AtomicUsize::new(0));
    let endpoint = Endpoint::from_shared(format!("http://{}", server.addr)).expect("an endpoint");
    let connect = server_stream(
        endpoint,
        STREAM,
        Fixed::<Ask, Item>::default(),
        tonic::Request::new,
    );
    let scope = Scope::new(client.handle());
    let _link = Link::open(
        &scope,
        connect,
        Count(Arc::clone(&count)),
        1,
        Spec::default(),
    )
    .expect("an open scope");
    let opened = || server.fake.calls() == 1;
    client.block_on(async {
        while !opened() {
            tokio::time::sleep(ms(1)).await;
        }
    });
    let tx = server.fake.call(0).expect("the call");
    server_rt.spawn(async move {
        for i in 0..ITEMS {
            let item = Item::Value((i % 16) as u16, i as u64);
            if tx.send(Ok(item)).await.is_err() {
                return;
            }
        }
    });
    let (cpu, wall) = (thread_cpu(), Instant::now());
    client.block_on(async {
        while count.load(Ordering::Relaxed) < ITEMS {
            tokio::time::sleep(ms(1)).await;
        }
    });
    let (cpu, wall) = (thread_cpu() - cpu, wall.elapsed());
    let per = |d: Duration| d.as_nanos() / ITEMS as u128;
    println!(
        "f598: {ITEMS} items, client thread CPU {} ns/item, wall {} ns/item",
        per(cpu),
        per(wall)
    );
    let (tokio_read, std_read) = client.block_on(async {
        let start = Instant::now();
        for _ in 0..ITEMS {
            std::hint::black_box(tokio::time::Instant::now().into_std());
        }
        let tokio_read = start.elapsed();
        let start = Instant::now();
        for _ in 0..ITEMS {
            std::hint::black_box(Instant::now());
        }
        (tokio_read, start.elapsed())
    });
    println!(
        "f598: one clock read, tokio {} ns, std {} ns",
        per(tokio_read),
        per(std_read)
    );
}
