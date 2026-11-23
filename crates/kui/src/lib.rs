//! KUI for apps: the one crate an app imports (F-212).
//!
//! - [`prelude`]: what an app names to open a window and keep its state,
//!   for `use kui::prelude::*`. It is curated, not a glob of the crates
//!   below, so no two of its names clash.
//! - [`body`]: what a widget writer names to write a [`body::Body`], its
//!   node's mount and its lane contexts, for `use kui::body::*`.
//! - The crates it joins, whole: [`core`] (kui-core: the cells, the node
//!   table and the phases), [`app`] (kui-app: the window on screen),
//!   [`types`] (kui-types: geometry and colour), [`records`] (kui-records:
//!   what a frame draws) and [`text`] (kui-text: fonts and shaping).
//! - With the `testing` feature, `kui::testing`: kui-app's headless
//!   harness, a window stepped one refresh at a time on a scripted clock.
//!
//! Glob the two modules, never `kui::*`: that would bring [`core`] into
//! scope, and a path that starts `core::` would then mean kui-core rather
//! than Rust's `core` crate.
//!
//! The crate adds no code of its own: every item is a re-export, so an
//! app's frame costs what kui-core's and kui-app's do.
//!
//! A state, an action and its reducer, from the prelude alone (an app's
//! lease comes from [`prelude::run`]'s setup; here the phases stand
//! alone):
//!
//! ```
//! use kui::prelude::*;
//!
//! state! {
//!     /// A counter and a note no phase reads.
//!     struct Counter { count: Local<u32>, note: Untracked<String> }
//! }
//!
//! fn add(cx: &mut ActionCx<'_>, st: StateId<Counter>, by: u32, (): ()) {
//!     cx.update(st, |counter, marks: &mut Marks| {
//!         counter.count.edit(marks, |count| *count += by);
//!     });
//! }
//!
//! let mut phases = kui::core::phase::Phases::new(Config::default(), || {}, ());
//! let mut lease: Lease<'_> = phases.lease();
//! let st = lease.insert_state(|cx| Counter {
//!     count: cx.local(0),
//!     note: Untracked::new(String::new()),
//! });
//! lease.fire(&Action::new(st, 2, add), ());
//! assert_eq!(*lease.state(st).expect("inserted").count.get(&lease), 2);
//!
//! // Every other name the prelude holds.
//! fn _names(
//!     _: (Latest<u64>, LatestTx<u64>, Shared<u64>, SharedTx<u64>, ByPtr<std::sync::Arc<str>>),
//!     _: (Memo<u32>, TextConfig, FontLibrary, FontLibraryBuilder, DeclaredStyles),
//!     _: (StyleId, TextStyle, SystemFonts, Paint, PaletteEntry, Color, Point, Size),
//!     _: (WindowOptions, RunError, Viewport),
//! ) {
//! }
//! fn _words<T: Words>() {}
//! let _ = run::<(), fn(Viewport), fn(&mut kui::app::CoreWindow)>;
//! ```
//!
//! A body with every hook, from `kui::body` alone:
//!
//! ```
//! use kui::body::*;
//!
//! struct Every;
//!
//! impl Body for Every {
//!     fn build(&mut self, _rd: &Rd<'_, lane::Build>, _cx: &mut BuildCx<'_>) {}
//!     fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
//!         cx.stack()
//!     }
//!     fn place(&mut self, _rd: &Rd<'_, lane::Place>, _cx: &mut PlaceCx<'_>) {}
//!     fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {}
//!     fn props(&mut self, _rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {}
//!     fn semantics(&mut self, _rd: &Rd<'_, lane::Semantics>, _cx: &mut SemanticsCx) {}
//!     fn event(&mut self, _cx: &mut EventCx<'_>, _event: &Event<'_>) -> Handled {
//!         Handled::No
//!     }
//!     fn cursor(&self, _cx: &CursorCx<'_>) -> Option<CursorIcon> {
//!         None
//!     }
//! }
//!
//! let spec = MountSpec {
//!     flags: NodeFlags::NONE,
//!     reserve: RecordReserve::NONE,
//!     ..MountSpec::new(NodeKind::new(1))
//! };
//! let _: (MountSpec, At, Option<NodeId>, Option<Constraints>, Option<LaneBits>) =
//!     (spec, At::End, None, None, None);
//! let _: TextSize = TextSize::NONE;
//!
//! // The macro at the crate's root, and the crates whole.
//! kui::state! { struct Unit { n: kui::core::cells::Local<u8> } }
//! let _ = (kui::types::Color::rgb(0, 0, 0), kui::records::AA_PAD_PX, kui::text::MAX_EXACT_PX);
//! let _: Option<kui::app::Viewport> = None;
//! ```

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
    // The phases' settings, the window's state, its fields that are not
    // cells, and its updates (kui-core).
    pub use kui_core::phase::{
        Action, ActionCx, Config, Lease, Marks, Memo, StateId, TextConfig, Untracked,
    };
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
    // A node's code and the context of each lane it runs in, and the size
    // Measure's text verbs report.
    pub use kui_core::phase::{
        Body, BuildCx, CursorCx, EventCx, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, SemanticsCx,
        TextSize, lane,
    };
    // What its event and cursor hooks take and give back.
    pub use kui_core::input::{CursorIcon, Event, FocusCause, Handled};
    // The key an event names, and the editing command it asks a text
    // field for.
    pub use kui_core::input::{
        EditDirection, EditUnit, Key, Modifiers, NamedKey, TextCommand, text_command,
    };
    // What its parent's layout gives it, and its size and points (the
    // prelude's own, so the two globs do not clash).
    pub use kui_core::layout::Constraints;
    pub use kui_types::{Point, Size};
    // Its node: the mount, and where among its siblings it goes.
    pub use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve};
    pub use kui_core::slots::At;
}
