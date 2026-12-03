//! Transports for a [`link`](crate::link): each implements
//! [`Connect`](crate::link::Connect) over a real client, behind a feature
//! of its own.
//!
//! - [`tonic`] (feature `tonic`): gRPC server streams, one HTTP/2
//!   connection per stream (MT-D1 K3a, D11).

pub mod tonic;
