//! KUI's new UI core (ADR-048, ADR-049): the state the app writes, the tree
//! of nodes that read it, and the work each frame does, in proportion to
//! what changed.
//!
//! This crate names no window, GPU or AppKit crate, and `kui-host` names no
//! core crate; `tests/dependency_gate.rs` holds both lines.
//!
//! Its modules land in the state-model stage, one PR each:
//! - [`cells`] and [`inbox`]: the write primitives (S1, S2), and
//!   [`latest_map`], the inbox's keyed latest-wins sibling (F-272);
//! - [`node`], [`handle`] and [`slots`]: the node table, handles and child
//!   slots (S3);
//! - [`visits`]: the visit counts the headless harness holds a frame's
//!   work to;
//! - [`phase`]: the lanes, read edges and phase contexts, and the phase
//!   runner a window's frame is;
//! - [`layout`]: layout's units, sizes and constraints on the device
//!   grid, and its containers;
//! - [`input`]: the input vocabulary and the queue that coalesces it
//!   until the phases dispatch it (S9a);
//! - [`paint`]: paint to records: the store, the cutoff and publish (S7);
//! - [`remote`]: one request's state as plain data, which a view reads and
//!   kui-tokio's calls drive (K1r), and the pooled reply and fold of the
//!   one-reply inbox that settles it (B0);
//! - [`host`]: a window's requests to the OS, started like kui-tokio's
//!   calls and answered into a `Remote` (host-seam note, B1a);
//! - [`overlay`]: pop-ups drawn in the window: today the pure placement
//!   beside an anchor (1.3 P2p);
//! - [`undo`]: the edits an app pushes onto its window's undo hub, and
//!   what a text field's history shares with it (roadmap 1.10).

// On here though the workspace allows it (ADR-056 F-431): a value a caller
// builds and drops by mistake is a compile error, not a silent no-op.
#![deny(clippy::must_use_candidate)]

// The frames of the timing check's `core/` workloads, which base's copy of
// the tool calls on head's crate (not API).
#[doc(hidden)]
#[cfg(not(all(test, loom)))]
pub mod ab;
#[cfg(not(all(test, loom)))]
pub mod anim;
#[cfg(not(all(test, loom)))]
pub mod band;
pub mod cells;
pub mod handle;
#[cfg(not(all(test, loom)))]
pub mod host;
pub mod inbox;
pub mod input;
pub mod latest_map;
pub mod layout;
pub mod node;
#[cfg(not(all(test, loom)))]
pub mod numeric;
pub mod overlay;
#[cfg(not(all(test, loom)))]
pub mod paint;
#[cfg(not(all(test, loom)))]
pub mod phase;
#[cfg(not(all(test, loom)))]
pub mod range;
pub mod remote;
pub mod slots;
pub mod time;
#[cfg(not(all(test, loom)))]
pub mod undo;
pub mod visits;

#[cfg(not(all(test, loom)))]
pub use numeric::{Fixed, Num, NumBuf, Snap, Step, Steps, StepsError};

/// Whether this crate was built with its test-only `mutants` feature.
pub const MUTANTS_ENABLED: bool = cfg!(feature = "mutants");
