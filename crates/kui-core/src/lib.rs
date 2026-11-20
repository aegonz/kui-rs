//! KUI's new UI core (ADR-048, ADR-049): the state the app writes, the tree
//! of nodes that read it, and the work each frame does, in proportion to
//! what changed.
//!
//! This crate names no window, GPU or AppKit crate, and `kui-host` names no
//! core crate; `tests/dependency_gate.rs` holds both lines.
//!
//! Its modules land in the state-model stage, one PR each:
//! - [`cells`] and [`inbox`]: the write primitives (S1, S2);
//! - [`node`], [`handle`] and [`slots`]: the node table, handles and child
//!   slots (S3);
//! - [`visits`]: the visit counts the headless harness holds a frame's
//!   work to (S-H).

pub mod cells;
pub mod handle;
pub mod inbox;
pub mod node;
pub mod slots;
pub mod visits;
