//! Support for KUI's tests. Crates name it as a dev-dependency only: no
//! build that ships carries it.
//!
//! - [`child`]: a child process's output, read without a pipe.
//! - [`gpu_lock`]: one GPU-heavy test section at a time on the machine,
//!   across processes and checkouts.

pub mod child;
pub mod gpu_lock;
