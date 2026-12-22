//! KUI for apps: the one crate an app imports (F-212).
//!
//! - [`App`]: a window on a theme, opened in one call. The
//!   theme sets the window's background, clear colour, palette and text,
//!   and the window's root keeps the deck under the app's view.
//! - [`prelude`]: what an app names to open a window and keep its state,
//!   for `use kui::prelude::*`. It is curated, not a glob of the crates
//!   below, so no two of its names clash.
//! - [`theme`]: the theme's other nouns (schemes, palettes, feels, their
//!   ids and handle, the fixed blocks and the scope looks), for an app that
//!   registers or switches them.
//! - [`body`]: what a widget writer names to write a [`body::Body`], its
//!   node's mount and its lane contexts, for `use kui::body::*`.
//! - [`menu`]: what an app names to declare its menu bar
//!   ([`App::menu_bar`]) and the commands its items send.
//! - The crates it joins, whole: [`core`] (kui-core: the cells, the node
//!   table and the phases), [`app`] (kui-app: the window on screen and
//!   its options), [`types`] (kui-types: geometry and colour), [`records`]
//!   (kui-records: what a frame draws), [`text`] (kui-text: fonts and
//!   shaping), [`widgets`] (kui-widgets: the view builder, components
//!   and the containers) and [`dashboard`] (kui-dashboard: a snap grid of
//!   tiles in a scrolling page).
//! - With the `default-theme` feature (on by default), `kui::theme_rubber`
//!   (kui-theme-rubber: Soft Rubber, the default theme) and
//!   `kui::icons` (kui-icons: the Phosphor icon set, a constant per icon,
//!   such as `kui::icons::MAGNIFYING_GLASS` for an
//!   [`Icon`](prelude::Icon)). The set links the weights the app's themes
//!   draw, Soft Rubber's Bold alone, so an app names icons with no
//!   dependency line of its own; one that draws another weight adds a
//!   `kui-icons` line naming it, of the same version and source as its
//!   `kui`.
//! - With the `testing` feature, `kui::testing`: kui-app's headless
//!   harness, a window stepped one refresh at a time on a scripted clock.
//! - With the `metrics` feature, `kui::widgets::metrics`: the count of the
//!   node table's refusals of the builder, which a release build goes on
//!   past. It turns on nothing else (kui-app's and kui-text's own
//!   `metrics` stay off).
//! - With the `tokio` feature, `kui::tokio` (kui-tokio): tasks on the app's
//!   own tokio runtime that a state owns, their sends into the window's
//!   inboxes, the outbox the UI sends to them through without waiting, and
//!   calls, whose [`Remote`](prelude::Remote) state and
//!   [`Failure`](prelude::Failure) the prelude holds with no feature.
//! - With the `tonic` feature (implies `tokio`), `kui::tokio::adapt::tonic`:
//!   a link's transport over gRPC server streams. Its functions take
//!   tonic's own types (an `Endpoint`, a `Codec`, a `Request`), so the app
//!   names them from its own `tonic` dependency, at kui-tokio's version
//!   (0.14).
//! - With the `table` feature, `kui::table` (kui-table): reactive painted
//!   tables with fixed columns, sticky headers, nested scroll state, and
//!   zero-allocation ticks. Off by default.
//! - With the `data` feature, `kui::data` (kui-data): a worker thread that
//!   sorts, filters and totals a large row set off the UI thread and hands
//!   the UI an order and its inverse. Off by default.
//! - With the `chart` feature, `kui::chart` (kui-chart): business charts'
//!   exact axis ticks, civil date ticks, locale labels and the data a chart
//!   reads. Off by default.
//! - With the `clock` feature (on by default), `kui::time` (kui-time): a
//!   zone's UTC offset cached between its transitions and a time of day
//!   written as ASCII into a fixed buffer, for a clock or a time column;
//!   [`App`]'s run loads the zone data on a worker at start.
//! - With the `audio` feature (off by default), `kui::audio` (kui-audio):
//!   lock-free audio cues, 32-voice scalar + NEON mixer, offline WAV/sinc bank
//!   loader and macOS CoreAudio AUHAL output. With `testing` too,
//!   `kui::audio::testing` adds its fake output and devices for tests.
//! - With the `persist` feature (on by default), what an app keeps across
//!   launches. Its window's session ([`App::session`]) keeps the window's
//!   frame, display, zoom and full screen, and the values its views
//!   remember ([`Setup`]'s `remember_slot`, `restored` and `remember`,
//!   whose [`RememberKey`](prelude::RememberKey) and
//!   [`Remembered`](prelude::Remembered) the prelude holds; the slot is
//!   [`types::Slot`]), with no line of the app's. `kui::persist`
//!   (kui-persist) keeps the app's own state, its settings say, in
//!   versioned JSON files (`Store<T>` of a `Persisted` type), and every
//!   store is saved at each end of a run. Off, the facade reaches no
//!   kui-persist and no kui-session, and nothing of either links.
//!
//! Glob the modules, never `kui::*`: that would bring [`core`] into scope,
//! and a path that starts `core::` would then mean kui-core rather than
//! Rust's `core` crate (and, with the `tokio` feature, `tokio::` would mean
//! kui-tokio rather than the tokio crate).
//!
//! Its own code is [`App`] and its setup, which run at start-up, and the
//! handler [`Setup::follow_system`] registers, which runs on an OS colour
//! scheme change; every other item is a re-export, so an app's frame costs
//! what kui-core's and kui-app's do.
//!
//! A state, an action and its reducer, from the prelude alone (an app's
//! lease comes from its root closure's [`Setup`]; here
//! the phases stand alone):
//!
//! ```
//! use kui::prelude::*;
//!
//! state! {
//!     /// A counter and a note no phase reads.
//!     struct Counter { count: Local<u32>, note: Untracked<String> }
//! }
//!
//! fn add(counter: &mut Counter, marks: &mut Marks, by: u32) {
//!     counter.count.edit(marks, |count| *count += by);
//! }
//!
//! let mut phases = kui::core::phase::Phases::new(Default::default(), || {}, ());
//! let mut lease: Lease<'_> = phases.lease();
//! let st = lease.insert_state(|cx| Counter {
//!     count: cx.local(0),
//!     note: Untracked::new(String::new()),
//! });
//! lease.fire(&Action::with(st, 2, add), ());
//! assert_eq!(*lease.state(st).expect("inserted").count.get(&lease), 2);
//!
//! // Every other name the prelude holds.
//! fn _names(
//!     _: (Latest<u64>, LatestTx<u64>, Shared<u64>, SharedTx<u64>, ByPtr<std::sync::Arc<str>>),
//!     _: (Memo<u32>, ActionCx<'_>, FontLibrary, FontLibraryBuilder, App, Setup<'_, '_>),
//!     _: (StyleId, TextStyle, TextOverflow, FontWeight, SystemFonts, Paint, Color, Point, Size),
//!     _: (RunError, Viewport, Track, Lens<Counter, Local<u32>>, LensAt<Counter, Local<u32>>, Theme, Root<Bar>),
//!     _: (AppearanceCx<'_>, SystemAppearance, SystemColorScheme, AppEvent, AppEventCx<'_>),
//!     _: (Divider, Elevation, FieldState, FieldValue, GridLayout, InlineText, Finish),
//!     _: (Keymap, KeymapRow, KeymapState, KeymapStatus, Legend, ModText, Tone),
//!     _: (Scroll, ScrollAxes, ScrollState, Spacer, Surface, Text, Toggle, Token, Tracks),
//!     _: (Button, Label, TextField<Lens<Counter, FieldState>>),
//!     _: (Remote<u64, String>, Failure<String>, ProcessActivity, GpuPrewarm),
//!     _: (Popup<Counter, ()>, PopupState, Dismissed, PopupNode<'_, '_, Counter, ()>, popup::Reason),
//!     _: (Popover, Alert<Counter, ()>, Sheet<Counter, ()>, DialogText, Tip, TipHost, Step),
//!     _: (Toast<u32>, Toasts<u32>, ToastId, ToastHost<Counter, u32, Counter, ()>),
//!     _: (Checkbox, Change<bool>, To<Action<Counter, (), bool>>),
//!     _: (SessionOptions, RememberKey, Remembered),
//!     _: (FileRef, FileType, Files),
//! ) {
//! }
//! # #[derive(PartialEq)] struct Bar;
//! # impl Component for Bar {
//! #     fn view(&self, ui: &mut Ui<'_>) {
//! #         let _ = ui.column().show(|ui| { ui.add(Divider::horizontal().flex(1)); });
//! #     }
//! # }
//! fn _traits<W: Words, N: IntoNode, L: Lay>() {}
//! ```
//!
//! What a window is opened with and the theme's other nouns stay out of
//! the prelude: `WindowOptions` and `PaletteEntry` (an app names neither),
//! `Config`, `TextConfig` and `DeclaredStyles` (the [`App`]
//! builds them), and the schemes, palettes and feels ([`theme`]):
//!
//! ```compile_fail,E0412
//! use kui::prelude::*;
//!
//! fn _no_options(_: &WindowOptions) {}
//! ```
//!
//! ```compile_fail,E0412
//! use kui::prelude::*;
//!
//! fn _no_scheme(_: &Scheme) {}
//! ```
//!
//! ```
//! use kui::prelude::*;
//! use kui::theme::*;
//!
//! fn _theme(_: (Scheme, Palette, &Feel, Themes, SchemeId, PaletteId, FeelId, Look, Theme)) {}
//! fn _blocks(_: (ChromeBlock, AccentBlock, Srgb)) {}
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
//!     fn view(&self, _ui: &mut Ui<'_>) {}
//! }
//!
//! #[derive(PartialEq)]
//! struct Screen {
//!     rows: Vec<u64>,
//! }
//!
//! impl Component for Screen {
//!     fn view(&self, ui: &mut Ui<'_>) {
//!         ui.padding(EdgeInsets::all(8.0)).show(|ui| {
//!             ui.column()
//!                 .main(Main::Center)
//!                 .stretch()
//!                 .main_size(MainSize::Max)
//!                 .show(|ui| {
//!                     ui.add(Bar);
//!                     ui.stack().expand().flex(1).show(|ui| {
//!                         for &id in &self.rows {
//!                             ui.keyed(id, |ui| {
//!                                 ui.sized(SizedBox::height(20.0)).show(|_| {});
//!                             });
//!                         }
//!                     });
//!                     let top = Align2::new(Align::Center, Align::Min);
//!                     ui.align(top).data(ParentData::NONE).show(|_| {});
//!                 });
//!         });
//!     }
//! }
//!
//! let root = Root::new(Screen { rows: vec![1, 2] });
//! let _ = kui::core::phase::Phases::new(Default::default(), || {}, root);
//!
//! // An app's window shows it on a theme (not called here: it opens one).
//! # #[cfg(feature = "default-theme")]
//! fn _main() -> Result<(), RunError> {
//!     App::new(kui::theme_rubber::THEME).run(|_cx| Screen { rows: vec![1, 2] })
//! }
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
//!     fn view(&self, ui: &mut Ui<'_>) {
//!         ui.add(Dot(Point::new(1.0, 2.0)));
//!     }
//! }
//!
//! let _ = kui::core::phase::Phases::new(Default::default(), || {}, Root::new(Dots));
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
//!     fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
//!         let caret = Rect::new(Point::new(0.0, 0.0), Size::new(1.0, cx.size().height));
//!         Some(ImeSnapshotLocal {
//!             selected: Utf16Range::empty(0),
//!             ..ImeSnapshotLocal::empty(caret)
//!         })
//!     }
//! }
//! let _: Option<TextEvent<'_>> = None;
//!
//! let spec = MountSpec {
//!     flags: NodeFlags::NONE,
//!     reserve: RecordReserve::NONE,
//!     ..MountSpec::new(NodeKind::of(CatalogId::app(0), 1))
//! };
//! let _: (MountSpec, At, Option<NodeId>, Option<Constraints>, Option<LaneBits>) =
//!     (spec, At::End, None, None, None);
//! let _: TextSize = TextSize::NONE;
//!
//! // The app's own stores, with `persist`.
//! # #[cfg(feature = "persist")]
//! let _: (kui::persist::StoreOptions, kui::persist::Durability) =
//!     (Default::default(), kui::persist::Durability::Full);
//!
//! // The macro at the crate's root, and the crates whole.
//! kui::state! { struct Unit { n: kui::core::cells::Local<u8> } }
//! let _ = (kui::types::Color::rgb(0, 0, 0), kui::records::AA_PAD_PX, kui::text::MAX_EXACT_PX);
//! let _: Option<kui::app::Viewport> = None;
//! ```

#![deny(clippy::must_use_candidate)]

mod bootstrap;

/// A window on a theme, what its root closure works with, and the palette
/// slot its background follows.
pub use bootstrap::{App, DEFAULT_CLEAR_SLOT, Setup};

pub use kui_app as app;
#[cfg(feature = "audio")]
pub use kui_audio as audio;
#[cfg(feature = "chart")]
pub use kui_chart as chart;
pub use kui_core as core;
pub use kui_dashboard as dashboard;
#[cfg(feature = "data")]
pub use kui_data as data;
#[cfg(feature = "default-theme")]
pub use kui_icons as icons;
#[cfg(feature = "persist")]
pub use kui_persist as persist;
pub use kui_records as records;
#[cfg(feature = "table")]
pub use kui_table as table;
pub use kui_text as text;
#[cfg(feature = "default-theme")]
pub use kui_theme_rubber as theme_rubber;
#[cfg(feature = "clock")]
pub use kui_time as time;
#[cfg(feature = "tokio")]
pub use kui_tokio as tokio;
pub use kui_types as types;
pub use kui_widgets as widgets;

/// Declare a state whose every field is a cell (kui-core's `state!`).
pub use kui_core::state;

/// kui-app's headless harness: a window stepped one refresh at a time
/// through kui-host's real window loop, on a scripted clock.
#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::{Arc, Mutex, PoisonError};

    use kui_text::testing::{PLEX_SANS, PLEX_SANS_FAMILY};
    use kui_text::{FontLibrary, SystemFonts};

    pub use kui_app::testing::*;

    /// The bundled face with the icon sets `app` draws from
    /// ([`App::icon_sets`](crate::App::icon_sets)), for
    /// [`App::fonts`](crate::App::fonts).
    ///
    /// It is the same on every machine. A test process builds one for each
    /// list of sets, and shares it.
    ///
    /// # Panics
    ///
    /// Never: the bundled face and a theme's sets build.
    pub fn fonts_for(app: &crate::App) -> Arc<FontLibrary> {
        static BUILT: Mutex<Vec<Arc<FontLibrary>>> = Mutex::new(Vec::new());
        let sets = app.icon_sets();
        let mut built = BUILT.lock().unwrap_or_else(PoisonError::into_inner);
        let held = built.iter().find(|fonts| {
            fonts.icon_sets().len() == sets.len()
                && (fonts.icon_sets().zip(&sets)).all(|(held, set)| std::ptr::eq(held, *set))
        });
        if let Some(fonts) = held {
            return Arc::clone(fonts);
        }
        let builder = FontLibrary::builder()
            .system_fonts(SystemFonts::None)
            .font_data(PLEX_SANS)
            .default_family(PLEX_SANS_FAMILY);
        let fonts = Arc::new(builder.icon_sets(&sets).build());
        built.push(Arc::clone(&fonts));
        fonts
    }
}

/// What an app names: `use kui::prelude::*`.
pub mod prelude {
    // The app: its window on a theme, what its root closure works with,
    // why it failed to run, the window's size in pixels, the OS
    // appearance its handlers read, and the OS's app events (a link with
    // one of its schemes, files to open) and what their handlers work with
    // (this crate, kui-app).
    pub use crate::bootstrap::{App, Setup};
    pub use kui_app::{
        AppEvent, AppEventCx, AppearanceCx, RunError, SystemAppearance, SystemColorScheme, Viewport,
    };
    // Whether the process stays out of App Nap, and whether the host wakes
    // the GPU before each planned frame (kui-host's, through kui-app).
    pub use kui_app::{GpuPrewarm, ProcessActivity};
    // The window's session (`App::session`, kui-app's), and the values a
    // view remembers in it: their keys and the values (kui-types'). The
    // slot a view claims for each stays `kui::types::Slot`, as kui-table
    // has a `Slot` of its own.
    pub use kui_app::SessionOptions;
    pub use kui_types::{RememberKey, Remembered};
    // Files as values: what the open panel and the Finder give an app, and
    // the kinds a panel offers (kui-types). The panels' own answers stay
    // with their requests, in `kui::types`.
    pub use kui_types::files::{FileRef, FileType, Files};
    // The cells an app's state is made of (kui-core).
    pub use kui_core::cells::{ByPtr, Latest, LatestTx, Local, Shared, SharedTx, Words};
    // The window's state, its fields that are not cells, and its updates
    // (kui-core).
    pub use kui_core::phase::{
        Action, ActionCx, Lease, Lens, LensAt, LensAtMut, Marks, Memo, StateId, Untracked,
    };
    // One request's state, which a view reads and a call drives, why one
    // failed, and whether its server can be reached (kui-core; the calls
    // and links are `kui::tokio`'s).
    pub use kui_core::remote::{Failure, HasReach, Reach, Remote};
    pub use kui_core::state;
    // A record's paint (kui-records).
    pub use kui_records::Paint;
    // The fonts and the styles a label is shaped in (kui-text).
    pub use kui_text::{
        FontLibrary, FontLibraryBuilder, FontWeight, StyleId, SystemFonts, TextOverflow, TextStyle,
    };
    // Geometry and colour (kui-types), the window's size among them.
    pub use kui_types::{Color, Point, Size};
    // A view: a component, the builder it names its nodes with, leaf/parent
    // hints, and a root that shows one (kui-widgets).
    pub use kui_widgets::{Component, Hinted, IntoNode, Lay, Node, OwnCx, Root, Ui};
    // A pop-up a view declares while its state is open, and its kinds,
    // placement and rules (`popup::Anchor`, `popup::Reason`, ...)
    // (kui-widgets).
    pub use kui_widgets::{Dismissed, Popover, Popup, PopupNode, PopupState, popup};
    // The Tab step a pop-up that hands its Tab back names in its dismissal
    // (`Dismissed::tab`) (kui-core).
    pub use kui_core::input::Step;
    // Sheets and alerts: modal cards with a title and buttons (kui-widgets).
    pub use kui_widgets::{Alert, DialogText, Sheet, SheetNode};
    // Tooltips: a tip around a control (`Ui::tip`), and the host a window
    // on a plain `Root` adds to its view once (kui-widgets).
    pub use kui_widgets::{Tip, TipHost};
    // Toasts: plain data in the app's state, shown in a corner of the
    // window by the host the root view adds once (kui-widgets).
    pub use kui_widgets::{Toast, ToastHost, ToastId, Toasts};
    // The theme a window opens on, its colour roles, and the M1 widgets
    // (kui-widgets). The theme's other nouns are `kui::theme`'s; `State`
    // stays in `kui::body` alone so the two globs never clash.
    pub use kui_widgets::{
        BusyBar, Button, Divider, Elevation, EmptyView, FieldState, FieldValue, Finish, GridLayout,
        InlineText, Keymap, KeymapRow, KeymapState, KeymapStatus, Label, Legend, ModText, Notice,
        Scroll, ScrollAxes, ScrollState, Skeleton, Spacer, Spinner, Surface, Text, TextField,
        Theme, Toggle, Token, Tone, Tracks,
    };
    // A catalog's colour, which a body paints with `Look::colour`
    // (kui-widgets); its spec and values are `kui::theme`'s.
    pub use kui_widgets::Colour;
    // A request's value, or what stands in its place while there is none,
    // and its status line (kui-widgets; its `Loading` choice is named from
    // there, too general a name for every app's scope).
    pub use kui_widgets::{Request, RequestView, StatusAt};
    // A form control's value: a checkbox, a switch or a list of radio
    // buttons, bound to a cell or handing each change to the app, whole or
    // as the value alone (kui-widgets).
    pub use kui_widgets::{Change, Checkbox, RadioList, Switch, To};
    // How far something is, and a meter of what has a limit (kui-widgets).
    pub use kui_widgets::Progress;
    // An icon: one of a set's ([`IconId`](kui_types::icon::IconId); the
    // default theme's set is `kui::icons`, a constant per icon) or the
    // feel's glyph for a role, at a step size (kui-widgets, kui-types).
    pub use kui_types::icon::{IconId, IconWeight};
    pub use kui_widgets::{Glyph, GlyphKey, Icon, IconSize};
    // The containers a view lays its nodes out in, how they align and fit
    // their children, and a child's place in its parent's layout
    // (kui-core).
    pub use kui_core::layout::{
        Align, Align2, AlignSelf, BoxProps, Cross, EdgeInsets, Flex, Hints, Main, MainSize,
        ParentData, SelfAlign, SizedBox, Stack, StackFit, Track, Wrap,
    };
}

/// The theme's nouns beyond the prelude's, for `use kui::theme::*`.
///
/// Beside [`Theme`](prelude::Theme) and [`Token`](prelude::Token): its
/// schemes, palettes and feels, their ids, the handle that registers and
/// switches them, the fixed blocks and the scope looks, and catalogs'
/// colours: their specs, a scheme's values for them, and where a look
/// draws them (kui-widgets).
pub mod theme {
    pub use kui_widgets::theme::{CatalogColours, ColourSpec, Ref, Srgb};
    pub use kui_widgets::{
        AccentBlock, ChromeBlock, ColourBase, Feel, FeelId, Look, Palette, PaletteId, Scheme,
        SchemeId, Theme, Themes,
    };
    // A feel's icons: the set each glyph role draws from, and its weights
    // (kui-widgets, kui-types).
    pub use kui_types::icon::{IconSet, IconWeights};
    pub use kui_widgets::{GLYPHS, GlyphRoles};
}

/// What an app names to declare its own parts and give them looks: its
/// catalog and part specs ([`App::catalog`] registers the catalog), and a
/// feel's kernel, rows and catalog looks (kui-widgets).
pub mod catalog {
    pub use kui_types::catalog::CatalogId;
    pub use kui_widgets::catalog::{Catalog, PartId, PartSpec, Shape, room};
    pub use kui_widgets::feel::{CatalogLook, Kernel, PartRow};
}

/// What an app names to declare its menu bar ([`App::menu_bar`]), for
/// `use kui::menu::*` where it declares it (kui-types).
///
/// A bar is the whole bar in order: the app menu, the app's own menus and
/// the built-in Edit and Window where it puts them. It is checked when it
/// is made, so [`assert_bar`](menu::assert_bar) in a `const` fails the
/// build on one that breaks a rule. An item sends
/// [`Command::App`](menu::Command::App) with its id down the key window's
/// key route; [`Item::hint`](menu::Item::hint) shows a key the app handles
/// itself beside the title, with no key equivalent.
///
/// A menu's title and an item's are [`Phrase`](menu::Phrase)s:
/// [`plain("Bold")`](menu::plain) for an app in one language. A bar holds at
/// most 64 of the app's commands, over all its menus; separators and the
/// built-in items do not count. Each of them can be greyed and checked while
/// the app runs, with
/// [`Lease::set_command_enabled`](kui_core::phase::Lease::set_command_enabled)
/// and
/// [`Lease::set_command_checked`](kui_core::phase::Lease::set_command_checked).
///
/// There is one [`NamedKey`](menu::NamedKey): a shortcut's and a key
/// event's ([`body::NamedKey`]) are the same type. Its
/// [`Modifiers`](menu::Modifiers) are a shortcut's, which a key event's
/// ([`body::Modifiers`]) are not: a file that globs both modules names one
/// of them by its path.
///
/// ```
/// use kui::menu::*;
///
/// const BOLD: CommandId = CommandId(1);
/// const GRID: CommandId = CommandId(2);
///
/// const BAR: CheckedBar = assert_bar(&[
///     Menu::app(&[]),
///     Menu::new(
///         plain("Format"),
///         &[
///             Item::new(plain("Bold"), BOLD).hint("B"),
///             Item::new(plain("Show Grid"), GRID).key('g', Modifiers::PRIMARY),
///         ],
///     ),
///     Menu::Edit,
///     Menu::Window,
/// ]);
///
/// # #[cfg(feature = "default-theme")]
/// let _app = kui::App::new(kui::theme_rubber::THEME).menu_bar(&BAR);
/// let _: kui::body::NamedKey = NamedKey::F13;
/// let _ = (STANDARD_BAR, RESERVED_CHORDS, check_bar(&[Menu::Edit]));
/// fn _names(_: (Shortcut, ShortcutKey, MenuError, MenuRule, CommandIndex, Command)) {}
/// ```
pub mod menu {
    pub use kui_types::{
        CheckedBar, Command, CommandId, CommandIndex, Item, Menu, MenuError, MenuRule, Modifiers,
        NamedKey, Phrase, RESERVED_CHORDS, STANDARD_BAR, Shortcut, ShortcutKey, assert_bar,
        check_bar, plain,
    };
}

/// What a widget writer names: a body, its lane contexts, the input it
/// handles and the mount of its node.
pub mod body {
    // A node's code and the context of each lane it runs in, and the size
    // Measure's text verbs report.
    pub use kui_core::phase::{
        Body, BuildCx, CursorCx, EventCx, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, SemanticsCx,
        TextInputCx, TextSize, lane,
    };
    // What its event, cursor and text hooks take and give back.
    pub use kui_core::input::{
        CursorIcon, Event, FocusCause, Handled, ImeSnapshotLocal, KeysDown, Pass, TextEvent,
        Utf16Range,
    };
    // The key an event names, and the editing command it asks a text
    // field for.
    pub use kui_core::input::{
        EditDirection, EditUnit, Key, KeyCode, Modifiers, NamedKey, TextCommand, text_command,
    };
    // What its parent's layout gives it, and its size and points (the
    // prelude's own, so the two globs do not clash), and a rect.
    pub use kui_core::layout::Constraints;
    pub use kui_types::{Point, Rect, Size};
    // Its node: the mount, its kind in the app's catalog, and where among
    // its siblings it goes.
    pub use kui_core::node::{
        CatalogId, LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, RecordReserve,
    };
    pub use kui_core::slots::At;
    // A node a view names with a body of its own, and how its body and
    // handlers read the props it was named with (kui-widgets).
    pub use kui_widgets::{Themed, Widget, WidgetInput, WidgetProps};
    // What a themed widget draws with: its look, the part, finish and
    // state a recipe is read for, the colour roles, and the interpreter
    // that draws a recipe (kui-widgets).
    pub use kui_widgets::{Finish, Look, Part, PartDraw, State, Token, paint_part};
    // An icon at any step size, in the ink its part's call returned
    // (kui-widgets).
    pub use kui_widgets::paint_icon;
}
