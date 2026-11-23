//! KUI for apps: the one crate an app imports (F-212).
//!
//! - [`prelude`]: what an app names to open a window and keep its state,
//!   for `use kui::prelude::*`. It is curated, not a glob of the crates
//!   below, so no two of its names clash.
//! - [`body`]: what a widget writer names to write a [`body::Body`], its
//!   node's mount and its lane contexts.
//! - The crates it joins, whole: [`core`] (kui-core: the cells, the node
//!   table and the phases), [`app`] (kui-app: the window on screen),
//!   [`types`] (kui-types: geometry and colour), [`records`] (kui-records:
//!   what a frame draws) and [`text`] (kui-text: fonts and shaping).
//! - With the `testing` feature, `kui::testing`: kui-app's headless
//!   harness, a window stepped one refresh at a time on a scripted clock.
//!
//! The crate adds no code of its own: every item is a re-export, so an
//! app's frame costs what kui-core's and kui-app's do.

pub use kui_app as app;
pub use kui_core as core;
pub use kui_records as records;
pub use kui_text as text;
pub use kui_types as types;

/// Declare a state whose every field is a cell (kui-core's `state!`).
pub use kui_core::state;

/// kui-app's headless harness: a window stepped one refresh at a time
/// through kui-host's real window loop, on a scripted clock.
#[cfg(feature = "testing")]
pub use kui_app::testing;

/// What an app names: `use kui::prelude::*`.
pub mod prelude {
    // The window (kui-app).
    pub use kui_app::{RunError, Viewport, WindowOptions, run};
    // The cells an app's state is made of (kui-core).
    pub use kui_core::cells::{ByPtr, Latest, LatestTx, Local, Shared, SharedTx, Words};
    // The phases' settings, the window's state and its updates (kui-core).
    pub use kui_core::phase::{Action, Config, Lease, Marks, StateId, TextConfig};
    pub use kui_core::state;
    // Colour on the GPU's side: a record's paint and a palette slot
    // (kui-records).
    pub use kui_records::{Paint, PaletteEntry};
    // The fonts and the styles a label is shaped in (kui-text).
    pub use kui_text::{
        DeclaredStyles, FontLibrary, FontLibraryBuilder, StyleId, SystemFonts, TextStyle,
    };
    // Geometry and colour (kui-types), the window's size among them.
    pub use kui_types::{Color, Point, Size};
}

/// What a widget writer names: a body, its lane contexts, the input it
/// handles and the mount of its node.
pub mod body {
    // A node's code and the context of each lane it runs in.
    pub use kui_core::phase::{
        Body, BuildCx, EventCx, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, SemanticsCx, lane,
    };
    // What its event and cursor hooks take and give back.
    pub use kui_core::input::{CursorIcon, Event, Handled};
    // What its parent's layout gives it.
    pub use kui_core::layout::Constraints;
    // Its node: the mount, and where among its siblings it goes.
    pub use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve};
    pub use kui_core::slots::At;
}
