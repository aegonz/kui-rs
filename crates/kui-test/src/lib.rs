//! Headless testing framework for the KUI UI framework.
//!
//! `kui-test` is a dev-dependency crate that lets consumers exercise their
//! views, widgets, focus behavior, state flows, and visual output **without
//! spinning up a real window or GPU**.
//!
//! The framework is built on top of `kui::view_host::ViewContainer`, which is
//! already wgpu-free: it produces a `Vec<kui::render::Primitive>` per frame
//! that we inspect directly. Tests drive the production frame loop
//! deterministically through [`Harness`] (one native slot per `pump`),
//! dispatch synthetic input via `harness.click(...)` /
//! `harness.type_text(...)`, and assert on the accessibility tree, dirty
//! flags, layout bounds, or primitive list.
//!
//! ## Quick start
//!
//! ```ignore
//! use kui_test::*;
//!
//! let mut h = Harness::new(|| {
//!     // ... build the root view
//!     # unimplemented!()
//! });
//! h.pump_until_idle();
//!
//! let button = h.find_by_label("Submit buy order");
//! h.click_handle(&button);
//! h.pump_until_idle();
//!
//! h.snapshot().assert_contains_text("Order submitted");
//! ```
//!
//! ## Zero production cost
//!
//! `kui-test` is a dev-dependency: it is never linked into release binaries.
//! `cargo` enforces this at the build-graph level. The only production-side
//! change required by the testing framework is the `Key` system (a Flutter-
//! style reconciliation primitive that earns its keep through correctness,
//! not testing), which is always-on but only allocates when explicitly used.

#![doc(test(no_crate_inject))]

pub mod harness;
pub mod input;
pub mod query;
pub mod snapshot;
pub mod state;

#[cfg(feature = "pixels")]
pub mod pixels;

#[cfg(feature = "pixels")]
pub mod golden_corpus;
#[cfg(feature = "pixels")]
pub mod goldens;
#[cfg(feature = "pixels")]
pub mod oracle;

pub mod fonts;
mod internal;

pub use crate::harness::{
    DispatchChannel, DispatchRecord, Harness, HarnessBuilder, PumpTiming, RealizedGridCell,
};
pub use crate::query::{ElementHandle, Query};
pub use crate::snapshot::PrimitiveSnapshot;
pub use crate::state::DirtyObserver;
/// The display link a frame-loop harness runs (`HarnessBuilder::link`).
pub use kui::app::testing::HeadlessLink;
/// A scripted link's misbehaviour (`HeadlessLink::Script`).
pub use kui_frame::LinkScript;
