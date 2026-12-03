//! A link's transport over tonic: one gRPC server stream per open (KA3),
//! each on an HTTP/2 connection of its own (MT-D1 K3a, D11).
//!
//! [`server_stream`] makes the [`Connect`] a [`Link`](crate::link::Link)
//! opens with. Each connect dials a fresh connection to the endpoint, sends
//! the request the app's closure builds for that open (so its metadata,
//! such as an `authorization` token, is fresh: KA3) and gives the
//! response's [`Streaming`]. A stream whose read is paused (its sink full)
//! then fills only its own connection's HTTP/2 window: it never holds back
//! another stream, nor, during a switch, the new stream's open. Unary calls
//! take one connection of their own ([`Profile::unary`]).
//!
//! Every connection gets the [`Profile`]: `TCP_NODELAY`, HTTP/2 keepalive
//! pings (a half-open connection fails its stream within the keepalive's
//! interval plus its timeout of the last byte read, and the link
//! reconnects) and a 4 MiB limit on a decoded message (a larger one fails
//! the stream with `OutOfRange`).
//! Messages decode on the worker that polls the link's task, as it reads.
//!
//! A want's make-before-break switch leaves the sink no gap only when the
//! open is an item ([`Spec::open_timeout`](crate::link::Spec::open_timeout)
//! set): with none, the new stream opens, and the old one drops, when the
//! new response's headers arrive.
//!
//! **Costs.** Per open: a TCP handshake (and the endpoint's TLS one), and
//! two boxes of KUI's (the open's future here, and the supervisor's), beside
//! the client's own. Per item: tonic's decode into a `T`, then the link's
//! own costs; nothing more of KUI's.

use std::future::Future;
use std::marker::PhantomData;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use tonic::client::Grpc;
use tonic::codec::{Codec, Streaming};
use tonic::transport::{Channel, Endpoint, Uri};
use tonic::{Request, Status};

use crate::link::Connect;

/// What every connection of the adapter gets (MT-D1 §7).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Profile {
    /// How long a connection may read nothing before an HTTP/2 keepalive
    /// ping goes out: a busy stream sends none. A dead path is found
    /// within `keepalive + keepalive_timeout` of the last byte read (20 s
    /// at the defaults), the bound an app sizes [`Spec::stale_after`]
    /// against. Default 10 s. A server that polices pings must allow this
    /// rate (grpc-go's default allows one per 5 minutes), and the unary
    /// connection's pings while no call is open (grpc-go:
    /// `PermitWithoutStream`).
    ///
    /// [`Spec::stale_after`]: crate::link::Spec::stale_after
    pub keepalive: Duration,
    /// How long a ping may go unanswered before the connection closes and
    /// its stream fails. Default 10 s.
    pub keepalive_timeout: Duration,
    /// The largest message a stream decodes, in bytes. Default 4 MiB.
    pub decode_limit: usize,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            keepalive: Duration::from_secs(10),
            keepalive_timeout: Duration::from_secs(10),
            decode_limit: 4 << 20,
        }
    }
}

impl Profile {
    /// `endpoint` with this profile: `TCP_NODELAY` and HTTP/2 keepalive,
    /// also while no stream is open. The endpoint's own settings (TLS, a
    /// user agent) stay. `Endpoint::timeout` bounds only the wait for a
    /// response's headers (a stream's open, which the link's
    /// [`Spec::connect_timeout`] bounds already). A deadline on the
    /// request itself (`Request::set_timeout`) goes to the server, which
    /// ends the stream at it: a stream's request closure sets none.
    ///
    /// [`Spec::connect_timeout`]: crate::link::Spec::connect_timeout
    #[must_use]
    pub fn endpoint(&self, endpoint: Endpoint) -> Endpoint {
        endpoint
            .tcp_nodelay(true)
            .http2_keep_alive_interval(self.keepalive)
            .keep_alive_timeout(self.keepalive_timeout)
            .keep_alive_while_idle(true)
    }

    /// The one connection for unary calls (D11): `endpoint` with this
    /// profile, connected at its first call and again after a failure.
    /// Unary calls share it; a stream never does. Its decode limit is the
    /// client's (tonic's default is 4 MiB too). Call it inside the
    /// runtime: the channel spawns its worker there.
    #[must_use]
    pub fn unary(&self, endpoint: Endpoint) -> Channel {
        self.endpoint(endpoint).connect_lazy()
    }
}

/// One open in flight: a fresh connection, then the call. Boxed, as an
/// `async` block cannot be named in an associated type on stable Rust.
pub type Dial<T> = Pin<Box<dyn Future<Output = Result<Streaming<T>, Status>> + Send>>;

/// A [`Connect`] over tonic (see the module): made by [`server_stream`].
pub struct ServerStream<R, M, T, C, F> {
    /// The endpoint with the profile applied.
    endpoint: Endpoint,
    /// The method's path, `/package.Service/Method`.
    method: Uri,
    codec: C,
    request: F,
    profile: Profile,
    types: PhantomData<fn(R) -> (M, T)>,
}

/// A link's transport for the server-streaming `method` at `endpoint`.
///
/// `method` is its path, `"/package.Service/Method"`; the [`Profile`] is
/// the default. `request` builds each open's `tonic::Request` from the
/// protocol's request, with fresh metadata (KA3); `codec` encodes it and
/// decodes the stream's items (the codec an app's generated client names,
/// such as `tonic_prost::ProstCodec`).
///
/// # Panics
///
/// If `method` is not a path with no query, or not a valid URI.
pub fn server_stream<R, M, T, C, F>(
    endpoint: Endpoint,
    method: &'static str,
    codec: C,
    request: F,
) -> ServerStream<R, M, T, C, F>
where
    C: Codec<Encode = M, Decode = T>,
    F: FnMut(R) -> Request<M>,
{
    let method = Uri::from_static(method);
    assert!(
        method.authority().is_none() && method.path().starts_with('/') && method.query().is_none(),
        "a method is a path: /package.Service/Method"
    );
    ServerStream {
        endpoint,
        method,
        codec,
        request,
        profile: Profile::default(),
        types: PhantomData,
    }
    .profile(Profile::default())
}

impl<R, M, T, C, F> ServerStream<R, M, T, C, F> {
    /// This transport with `profile` in place of the default.
    #[must_use]
    pub fn profile(mut self, profile: Profile) -> Self {
        // Each setter replaces the value an earlier profile set.
        self.endpoint = profile.endpoint(self.endpoint);
        self.profile = profile;
        self
    }
}

impl<R, M, T, C, F> Connect for ServerStream<R, M, T, C, F>
where
    R: Send + 'static,
    M: Send + Sync + 'static,
    T: Send + Sync + 'static,
    C: Codec<Encode = M, Decode = T> + Clone + Send + 'static,
    F: FnMut(R) -> Request<M> + Send + 'static,
{
    type Request = R;
    type Item = T;
    type Error = Status;
    type Stream = Streaming<T>;
    type Opening = Dial<T>;

    fn connect(&mut self, request: R) -> Dial<T> {
        let request = (self.request)(request);
        let endpoint = self.endpoint.clone();
        // Always a path: `server_stream` checked it. Kept as a `Uri`, as
        // kui-tokio names no `http` crate to store its `PathAndQuery`.
        let method = self.method.path_and_query().cloned();
        let codec = self.codec.clone();
        let limit = self.profile.decode_limit;
        Box::pin(async move {
            let method = method.ok_or_else(|| Status::internal("the method has no path"))?;
            // A connection of its own (D11).
            let channel = endpoint.connect().await.map_err(unavailable)?;
            let mut grpc = Grpc::new(channel).max_decoding_message_size(limit);
            grpc.ready().await.map_err(unavailable)?;
            let response = grpc.server_streaming(request, method, codec).await?;
            Ok(response.into_inner())
        })
    }
}

/// A connection that could not be made, or broke before the call:
/// `Unavailable`, with the transport's error as its source.
fn unavailable(error: tonic::transport::Error) -> Status {
    let mut status = Status::unavailable(format!("connect: {error}"));
    status.set_source(Arc::new(error));
    status
}
