//! KUI's new core in a window (ADR-048, ADR-049).
//!
//! [`CoreWindow`] is the UI core a kui-host window loop drives for a
//! kui-core window: it owns the window's node table, its change set and
//! cell reads, its visit counts and the frame's records, and, when it
//! draws, a kui-render window and its retained target. A frame drains the
//! window's changed cells into its cell rows, runs the window's
//! [`Content`] (the stand-in for the state model's phase runner), and
//! applies and renders the records it wrote, all on the window's one UI
//! thread; the encode copies the retained target onto the drawable. It
//! reads no clock.
//!
//! With `testing`, [`testing`] steps a `CoreWindow` headless through
//! kui-host's real window loop on a scripted clock, at production scale,
//! with a deterministic font: the floors and the incremental oracle run on
//! it.
//!
//! kui-core and kui-host name no part of this crate
//! (kui-core's `tests/dependency_gate.rs`).

mod window;

pub use window::{
    Blit, Build, CELLS, Content, CoreWindow, Drawing, RESYNC_ASKS, Viewport, content,
};

#[cfg(feature = "testing")]
pub mod testing;
