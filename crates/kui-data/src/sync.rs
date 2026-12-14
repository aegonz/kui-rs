//! The atomics the link between the worker and the UI thread is built on
//! ([`crate::link`]): std's in every build, loom's when the loom model
//! compiles the link's source (`cfg(all(test, loom))`), as kui-core's
//! `cells/sync.rs` and kui-tokio's `sync.rs` do.
//!
//! The model (`tests/loom_link.rs`) includes `src/sync.rs` and
//! `src/link.rs` by path, so loom explores the shipped protocol. The
//! library's own build, the one the model's crate links against, gets std's
//! types even with `--cfg loom`.

#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[cfg(all(test, loom))]
pub(crate) use loom::sync::atomic::{AtomicBool, AtomicU64, Ordering};
