//! The atomics a store's change mark is built on ([`crate::mark`]): std's
//! in every build, loom's when the loom model compiles the mark's source
//! (`cfg(all(test, loom))`), as kui-data's and kui-tokio's `sync.rs` do.
//!
//! The model (`tests/loom_mark.rs`) includes `src/sync.rs` and
//! `src/mark.rs` by path, so loom explores the shipped protocol. The
//! library's own build, the one the model's crate links against, gets std's
//! types even with `--cfg loom`.

#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

#[cfg(all(test, loom))]
pub(crate) use loom::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
