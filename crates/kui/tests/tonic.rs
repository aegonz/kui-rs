//! The facade's `tonic` feature (F-606): an app that depends only on `kui`
//! names the gRPC adapter, kui-tokio's `adapt::tonic`, through
//! `kui::tokio`. Without the feature the paths below do not resolve, and
//! this file does not build (its `required-features` keep a default build
//! from trying).
//!
//! The adapter's behaviour and defaults are kui-tokio's
//! `tests/link_tonic.rs`; this only proves the facade reaches it, so
//! compiling is the check.

#[expect(
    unused_imports,
    reason = "generic over tonic's codec and request, which the facade does not name (it \
              takes no dev-dependency): its import resolving is the check"
)]
use kui::tokio::adapt::tonic::server_stream;
use kui::tokio::adapt::tonic::{Profile, ServerStream};

/// One instance of the transport, its type parameters filled with `()`.
type Stream = ServerStream<(), (), (), (), ()>;

/// The transport [`server_stream`] makes, and its [`Profile`], resolve
/// through the facade with the adapter's own signatures.
#[test]
fn the_facade_names_the_grpc_adapter() {
    let _: fn() -> Profile = Profile::default;
    let _: fn(Stream, Profile) -> Stream = Stream::profile;
}
