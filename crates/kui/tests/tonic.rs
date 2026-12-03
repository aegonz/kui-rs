//! The facade's `tonic` feature (F-606): an app that depends only on `kui`
//! names the gRPC adapter, kui-tokio's `adapt::tonic`, through
//! `kui::tokio`. Without the feature the paths below do not resolve, and
//! this file does not build (its `required-features` keep a default build
//! from trying).
//!
//! The adapter's behaviour is kui-tokio's `tests/link_tonic.rs`; this only
//! proves the facade reaches it.

use std::time::Duration;

#[expect(
    unused_imports,
    reason = "generic over tonic's codec and request, which the facade does not name (it \
              takes no dev-dependency): its import resolving is the check"
)]
use kui::tokio::adapt::tonic::server_stream;
use kui::tokio::adapt::tonic::{Profile, ServerStream};

/// The transport [`server_stream`] makes, and its [`Profile`], resolve
/// through the facade, and the profile is the adapter's own: its
/// documented defaults.
#[test]
fn the_facade_names_the_grpc_adapter() {
    let profile = Profile::default();
    assert_eq!(profile.keepalive, Duration::from_secs(10));
    assert_eq!(profile.keepalive_timeout, Duration::from_secs(10));
    assert_eq!(profile.decode_limit, 4 << 20);
    let profiled: fn(ServerStream<(), (), (), (), ()>, Profile) -> _ = ServerStream::profile;
    assert!(
        std::any::type_name_of_val(&profiled).contains("ServerStream"),
        "{}",
        std::any::type_name_of_val(&profiled)
    );
}
