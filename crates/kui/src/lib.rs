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
//!   what a frame draws), [`text`] (kui-text: fonts and shaping) and
//!   [`widgets`] (kui-widgets: the view builder, components and the
//!   containers).
//! - With the `testing` feature, `kui::testing`: kui-app's headless
//!   harness, a window stepped one refresh at a time on a scripted clock.
//! - With the `metrics` feature, `kui::widgets::metrics`: the count of the
//!   node table's refusals of the builder, which a release build goes on
//!   past. It turns on nothing else (kui-app's and kui-text's own
//!   `metrics` stay off).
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
//!     _: (StyleId, TextStyle, FontWeight, SystemFonts, Paint, PaletteEntry, Color, Point, Size),
//!     _: (WindowOptions, RunError, Viewport, Track, Lens<Counter, Local<u32>>),
//!     _: (Divider, Elevation, FieldState, FieldValue, GridLayout, InlineText),
//!     _: (Scroll, ScrollAxes, ScrollState, Spacer, Surface, Text, Toggle, Token, Tracks),
//! ) {
//! }
//! fn _traits<W: Words>() {}
//! let _ = run::<(), fn(&mut SetupCx<'_>)>;
//! ```
//!
//! `CoreWindow` stays on [`app`] rather than in [`prelude`]:
//!
//! ```compile_fail,E0412
//! use kui::prelude::*;
//!
//! fn _no_core_window(_: &CoreWindow) {}
//! ```
//!
//! A view, from the prelude alone: a component names its nodes with the
//! builder, and a window's root shows it.
//!
//! ```
//! use kui::prelude::*;
//!
//! /// A title bar: its own component, so an equal one is skipped whole.
//! #[derive(PartialEq)]
//! struct Bar;
//!
//! impl Component for Bar {
//!     fn view(&self, _rd: &Rd<'_, lane::Build>, _ui: &mut Ui<'_>) {}
//! }
//!
//! #[derive(PartialEq)]
//! struct Screen {
//!     rows: Vec<u64>,
//! }
//!
//! impl Component for Screen {
//!     fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
//!         ui.padding(EdgeInsets::all(8.0), |ui| {
//!             let column = Flex::column().main(Main::Center).cross(Cross::Stretch);
//!             ui.column(column.main_size(MainSize::Max), |ui| {
//!                 ui.add(Bar);
//!                 let fit = Stack { fit: StackFit::Expand, ..Stack::default() };
//!                 ui.flex(1).stack(fit, |ui| {
//!                     for &id in &self.rows {
//!                         ui.keyed(id, |ui| {
//!                             ui.sized(SizedBox::height(20.0), |_| {});
//!                         });
//!                     }
//!                 });
//!                 let top = Align2::new(Align::Center, Align::Min);
//!                 ui.data(ParentData::NONE).align(top, |_| {});
//!             });
//!         });
//!     }
//! }
//!
//! let root = Root::new(Screen { rows: vec![1, 2] });
//! let _ = kui::core::phase::Phases::new(Config::default(), || {}, root);
//! let _ = run::<Root<Screen>, fn(&mut SetupCx<'_>) -> Root<Screen>>;
//! ```
//!
//! A widget and a component in one file, with both globs: no name clashes
//! between them.
//!
//! ```
//! use kui::body::*;
//! use kui::prelude::*;
//!
//! /// A dot at `.0`: a widget, its body measured 4 points square.
//! #[derive(PartialEq)]
//! struct Dot(Point);
//!
//! struct DotBody;
//!
//! impl Body for DotBody {
//!     fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
//!         cx.constraints().constrain(Size::new(4.0, 4.0))
//!     }
//! }
//!
//! impl Widget for Dot {
//!     type Body = DotBody;
//!
//!     fn make() -> DotBody {
//!         DotBody
//!     }
//! }
//!
//! #[derive(PartialEq)]
//! struct Dots;
//!
//! impl Component for Dots {
//!     fn view(&self, _rd: &Rd<'_, lane::Build>, ui: &mut Ui<'_>) {
//!         ui.add(Dot(Point::new(1.0, 2.0)));
//!     }
//! }
//!
//! let _ = kui::core::phase::Phases::new(Config::default(), || {}, Root::new(Dots));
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
#[cfg(feature = "default-theme")]
pub use kui_theme_rubber as theme_rubber;
pub use kui_types as types;
pub use kui_widgets as widgets;

/// Declare a state whose every field is a cell (kui-core's `state!`).
pub use kui_core::state;

/// kui-app's headless harness: a window stepped one refresh at a time
/// through kui-host's real window loop, on a scripted clock.
#[cfg(feature = "testing")]
pub use kui_app::testing;

/// What an app names: `use kui::prelude::*`.
pub mod prelude {
    // The window (kui-app).
    pub use kui_app::{RunError, SetupCx, Viewport, WindowOptions, run};
    // The cells an app's state is made of (kui-core).
    pub use kui_core::cells::{ByPtr, Latest, LatestTx, Local, Shared, SharedTx, Words};
    // The phases' settings, the window's state, its fields that are not
    // cells, and its updates (kui-core).
    pub use kui_core::phase::{
        Action, ActionCx, Config, Lease, Lens, Marks, Memo, StateId, TextConfig, Untracked,
    };
    pub use kui_core::state;
    // Colour on the GPU's side: a record's paint and a palette slot
    // (kui-records).
    pub use kui_records::{Paint, PaletteEntry};
    // The fonts and the styles a label is shaped in (kui-text).
    pub use kui_text::{
        DeclaredStyles, FontLibrary, FontLibraryBuilder, FontWeight, StyleId, SystemFonts,
        TextStyle,
    };
    // Geometry and colour (kui-types), the window's size among them.
    pub use kui_types::{Color, Point, Size};
    // A view: a component, the builder it names its nodes with, the
    // window root that shows one (kui-widgets), and what its view reads
    // through (kui-core's, as `kui::body` names them).
    pub use kui_core::phase::{Rd, lane};
    pub use kui_widgets::{Component, Root, Ui};
    // The theme a window installs, its handle and the ids, looks and
    // fixed blocks a component's props keep, and the M1 widgets
    // (kui-widgets). `State` stays in `kui::body` alone so the two globs
    // never clash.
    pub use kui_widgets::{
        AccentBlock, Button, ChromeBlock, Divider, Elevation, Feel, FeelId, FieldState, FieldValue,
        Finish, GridLayout, InlineText, Label, Look, Palette, PaletteId, Scheme, SchemeId, Scroll,
        ScrollAxes, ScrollState, Spacer, Surface, Text, TextField, Theme, Themes, Toggle, Token,
        Tracks,
    };
    // Default theme bundle when `default-theme` is enabled.
    #[cfg(feature = "default-theme")]
    pub use kui_theme_rubber::{DARK_TITANIUM, PERSIMMON, RUBBER};
    // The containers a view lays its nodes out in, how they align and fit
    // their children, and a child's place in its parent's layout
    // (kui-core).
    pub use kui_core::layout::{
        Align, Align2, Cross, EdgeInsets, Flex, Main, MainSize, ParentData, SizedBox, Stack,
        StackFit, Track,
    };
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
    // A node a view names with a body of its own, and how its body and
    // handlers read the props it was named with (kui-widgets).
    pub use kui_widgets::{Themed, Widget, WidgetInput, WidgetProps};
    // What a themed widget draws with: its look, the part, finish and
    // state a recipe is read for, the colour roles, and the interpreter
    // that draws a recipe (kui-widgets).
    pub use kui_widgets::{Finish, Look, Part, PartDraw, State, Token, paint_part};
}
