//! KUI's component layer: the view builder, the containers, the theme
//! and the widgets.
//!
//! A [`Component`] describes its view with a [`Ui`], the scoped builder:
//! each call names one node under the current parent, and a container's
//! call takes a closure that names its children, nested, so a view is one
//! depth-first pass over Rust's own `if`, `match` and `for`.
//!
//! ```
//! use kui_widgets::{Component, Lay, Ui};
//!
//! /// A list item: a component, so an equal one is skipped whole.
//! #[derive(PartialEq)]
//! struct Item {
//!     id: u64,
//! }
//!
//! impl Component for Item {
//!     fn view(&self, _ui: &mut Ui<'_>) {}
//! }
//!
//! #[derive(PartialEq)]
//! struct Screen {
//!     ids: Vec<u64>,
//!     banner: bool,
//! }
//!
//! impl Component for Screen {
//!     fn view(&self, ui: &mut Ui<'_>) {
//!         ui.column().gap(12.0).show(|ui| {
//!             // An `if` that adds a node moves no other node.
//!             if self.banner {
//!                 ui.add(Item { id: 0 });
//!             }
//!             ui.column().flex(1).show(|ui| {
//!                 for &id in &self.ids {
//!                     // Keyed by id, an item keeps its node on a reorder.
//!                     ui.add(Item { id }.key(id));
//!                 }
//!             });
//!         });
//!     }
//! }
//! ```
//!
//! **What a change costs.** The component that read the change re-runs
//! its Build: one props compare for each node of its own view
//! (`Visits::compares`), and the lanes of the unequal ones. A nested
//! container's children are named by the Build that names the container,
//! so they are compared each time it runs; a component's children are
//! named by its own Build, so an equal component is skipped whole. A
//! container's Measure and Place run when its configuration, its child
//! list or a child's size changes. A warm Build allocates nothing.
//!
//! **Keys** are call sites, read as text ([`Ui`]): the same in every build
//! profile.
//!
//! **The theme** (ADR-055) is a scheme, a palette and a feel. A widget
//! names [`Token`]s, never colours, and draws its parts from its feel's
//! [`Recipe`]s through [`paint_part`], never building a record; its
//! [`Look`], bound with its props ([`Themed`]), names the scope whose
//! recipes it reads and the palette blocks its tokens resolve into. A
//! window installs a [`Theme`] from a theme crate (such as
//! `kui-theme-rubber::THEME`) and gives its root the look:
//!
//! ```
//! use kui_core::phase::{Config, Phases};
//! # use kui_widgets::probe::THEME;
//! use kui_widgets::{Button, Component, Ui};
//!
//! #[derive(PartialEq)]
//! struct Form;
//!
//! impl Component for Form {
//!     fn view(&self, ui: &mut Ui<'_>) {
//!         ui.add(Button::new(()).primary());
//!     }
//! }
//!
//! // Install a theme crate's bundle (for example `kui_theme_rubber::THEME`).
//! let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
//! let themes = THEME.install(&mut unrooted.lease());
//! let _phases = unrooted.root(themes.root(Form));
//! ```

#![forbid(unsafe_code)]
// On here though the workspace allows it (ADR-056 F-431): a value an app
// builds and drops by mistake is a compile error, not a silent no-op.
#![deny(clippy::must_use_candidate)]

// The timing check's `widgets/` frames (kui-render-bench). Not API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod button;
pub mod catalog;
mod change;
pub mod chassis;
mod check;
mod chip;
mod clip;
mod container;
mod control;
mod cycle;
mod dialog;
mod divider;
pub mod feel;
mod field;
mod focus_scope;
pub mod fx;
mod glyph_key;
mod icon;
mod key;
mod keymap;
mod label;
pub mod list;
mod look;
pub mod menu;
#[cfg(feature = "metrics")]
pub mod metrics;
mod notice;
mod numfield;
mod pad;
pub mod panels;
pub mod popup;
mod progress;
mod radio;
// Neutral probe theme for `kui-widgets`'s own tests, doctests, and `ab` loads.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod probe;
mod readout;
mod request;
mod scroll;
mod segmented;
mod skeleton;
mod spacer;
mod spinner;
mod surface;
mod switch;
mod text;
pub mod theme;
mod themes;
mod tip;
mod toast;
mod toggle;
mod ui;
mod widget;

/// Central table of the [`kui_core::node::NodeKind`]s the built-in widgets
/// mount, so no two widget types collide: catalog 0 ([`CatalogId::WIDGETS`])
/// here, and the panels catalog's action pad family in [`kinds::panels`].
/// kui-widgets owns both catalogs (one owner per id). Each list is one
/// [`kui_types::kinds!`] list, so every constant is in the const checks: no
/// duplicate, and every kind in its catalog and declared locals. Only
/// listed kinds are checked: a kind packed by hand elsewhere is not. Its
/// `NAMES`, sparse `(local, name)` pairs, are the catalog's kind names
/// ([`catalog::Catalog::kinds`]). Kind `0x0000` ([`kinds::CONTAINER`]) is
/// also every unkinded node's default ([`kui_core::node::NodeKind`]).
///
/// [`CatalogId::WIDGETS`]: kui_core::node::CatalogId::WIDGETS
pub(crate) mod kinds {
    use kui_core::node::CatalogId;

    // 17 and 18 are the pop-up's, 19 free: the action pad family's before
    // it moved to the panels catalog.
    kui_types::kinds! {
        pub(crate) catalog CatalogId::WIDGETS, locals 0..=0xFF;
        CONTAINER = 0;
        BUTTON = 1;
        DIVIDER = 2;
        SURFACE = 3;
        LABEL = 4;
        TOGGLE = 5;
        SCROLL = 6;
        TEXT_FIELD = 7;
        SCROLL_PORT = 8;
        SCROLL_BAR = 9;
        CLIP = 10;
        SURFACE_CLIPPED = 11;
        SEGMENTED = 12;
        SEGMENTED_FOCUS = 13;
        SEGMENTED_ITEM = 14;
        HINT = 15;
        STRIP_KEY = 16;
        POPUP_HOST = 17;
        POPUP_PANEL = 18;
        LED = 20;
        CHIP = 21;
        READOUT = 22;
        READOUT_HEAD = 23;
        READOUT_ROW = 24;
        READOUT_CHIP_ROW = 25;
        NUM_FIELD = 26;
        KEYMAP = 27;
        KEYMAP_ROW = 28;
        LEGEND = 29;
        LEGEND_ITEM = 30;
        SCROLL_GRIP_SLOT = 31;
        SCROLL_GRIP = 32;
        POPOVER = 33;
        SPINNER = 34;
        BUSY_BAR = 35;
        ICON = 36;
        SKELETON = 37;
        NOTICE = 38;
        GLYPH_KEY = 39;
        REQUEST_STATUS = 40;
        MENU_ROWS = 41;
        MENU_HIGHLIGHT = 42;
        CHECKBOX = 43;
        TIP = 44;
        TIP_HOST = 45;
        TOOLTIP = 46;
        TOAST_HOST = 48;
        TOAST = 49;
        SWITCH = 51;
        PROGRESS = 52;
        RADIO_LIST = 53;
    }

    /// The panels catalog's kinds ([`CatalogId::PANELS`]): the action pad
    /// family.
    ///
    /// [`CatalogId::PANELS`]: kui_core::node::CatalogId::PANELS
    pub(crate) mod panels {
        use kui_core::node::CatalogId;

        kui_types::kinds! {
            pub(crate) catalog CatalogId::PANELS, locals 0..=0xFF;
            ACTION_BAY = 0;
            ACTION_PAD = 1;
            ACTION_PAD_HINT = 2;
        }
    }
}

/// Finite positive length, or `0.0`.
pub(crate) const fn non_negative(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod tests;

pub use button::{
    Button, ButtonBody, Click, CueTrigger, CueWatch, Interaction, Response, button_state,
};
pub use catalog::{Catalog, WIDGETS};
pub use change::{Bind, Change, Commit, OnChange, OnCommit, Put, ReadSource, To, ValueSource};
pub use chassis::{CUES, Cue, Cues};
pub use check::{Checkbox, CheckboxBody};
pub use chip::{
    Chip, ChipBody, ChipCell, ChipSource, ChipValue, Led, LedBody, ToneCell, ToneSource,
    chip_word_ink,
};
pub use clip::{Clip, ClipBody};
pub use container::{Container, GridLayout, Tracks};
pub use dialog::{ALERT_WIDTH, Alert, DialogText, SHEET_WIDTH, Sheet, SheetNode};
pub use divider::{Divider, DividerBody};
pub use feel::{
    CatalogLook, ChassisSpec, Feel, Finish, Kernel, Part, PartDraw, PartRow, Position, Recipe,
    State, paint_part,
};
pub use field::{
    DEFAULT_FIELD_MAX_BYTES, DEFAULT_FIELD_RESERVE, DEFAULT_FIELD_WIDTH, FieldAction, FieldSource,
    FieldState, FieldValue, MIN_FIELD_HEIGHT, TextField, TextFieldBody,
};
pub use focus_scope::FocusScope;
pub use fx::{
    AMBIENT_DRIFT_SLOT, Ambient, AmbientKind, Anchor, Blend, EffectRecipe, EffectSet, Emitter,
    FX_EMITTERS, FX_LIFE_MS, FX_PARTICLES, FX_REACH, FxOverride, MIN_AMBIENT_PERIOD_MS, Side,
    SoundId, Sprite, States,
};
pub use glyph_key::{GlyphKey, GlyphKeyBody};
pub use icon::{GLYPHS, Glyph, GlyphRoles, Icon, IconBody, IconSize, IconSource, paint_icon};
#[doc(hidden)]
pub use key::key_at;
pub use keymap::{
    IntoKeycap, KEYCAP_CAP, Keymap, KeymapBody, KeymapLabelCell, KeymapLabelSource,
    KeymapLabelValue, KeymapRow, KeymapState, KeymapStateCell, KeymapStateSource, KeymapStatus,
    Legend, LegendBody, MAX_KEYMAP_ROWS, ModText, ModifiersSource,
};
pub use kui_core::anim::MotionMode;
pub use label::{DEFAULT_DYNAMIC_RESERVE, Label, LabelBody, LabelSlot, LabelValue};
#[doc(hidden)]
pub use label::{LabelCell, LabelLens, LabelSource};
pub use look::{
    ColourBase, GlyphsRef, LayoutRef, Look, Mute, RecipeRef, Scope, Theme, Themed, WidgetInput,
    WidgetProps, unregistered_reads,
};
pub use notice::{EmptyView, NOTICE_INSETS, Notice, notice_ink};
pub use numfield::{
    DEFAULT_NUM_FIELD_CHARS, NUM_TEXT_CAP, NumCommit, NumError, NumField, NumFieldBody,
    NumFieldSource, NumFieldState, NumFieldValue, NumSelection, NumText, STEPPER_HOLD_DELAY,
    STEPPER_REPEAT_INTERVAL, StepsSource,
};
pub use pad::{
    ActionBay, ActionBayBody, ActionBayState, ActionBayStore, ActionPad, ActionPadBody, Hold,
    HoldBind, HoldCell, HoldOrigin, HoldOutcome, HoldRecognizer, HoldSource, HoldSpec, HoldStep,
    Holds, InstantCell, InstantSource, Line2Spec, MAX_ACTION_PADS, OnPress, PadHints, PadList,
    RefusedSource, StagedSource, Timed, action_pad_state, refuse,
};
pub use popup::{Dismissed, OnEnter, Popover, Popup, PopupState};
pub use progress::{Progress, ProgressBody};
pub use radio::{MAX_RADIO_OPTIONS, RadioList, RadioListBody, RadioOptions};
pub use readout::{
    BlockerCell, BlockerSource, BlockerValue, FinishCell, FinishSource, MAX_READOUT_ROWS, Readout,
    ReadoutBody, ReadoutChipRow, ReadoutChipRowBody, ReadoutHeadBody, ReadoutHeadSpec, ReadoutRow,
    ReadoutRowBody, RowList, RowTextSpec,
};
pub use request::{
    Describe, Loading, ReachSource, Request, RequestView, RequestWords, StatusAt, UpdatedSource,
    ViewFn,
};
pub use scroll::{
    Placed, Scroll, ScrollAt, ScrollAxes, ScrollBarBody, ScrollExtent, ScrollFrameBody,
    ScrollGripBody, ScrollGripSlotBody, ScrollKey, ScrollModel, ScrollPortBody, ScrollReads,
    ScrollState, ScrollStep, ScrollSteps, Shown, chassis_inset, scroll_key, scroll_step,
};
pub use segmented::{
    BoolSource, CUSTOM_INDEX, CopyCell, CountSource, CustomSeg, GroupSegmentBody, Hint, HintBody,
    HintList, IndexSource, MAX_SEGMENTS, MaskSource, OnSelect, Seg, Segmented, SegmentedBody,
    SegmentedState, SegmentedStore, StripPageKeyBody, Variant,
};
pub use skeleton::{MAX_SKELETON_ROWS, Skeleton, SkeletonBody};
pub use spacer::{Spacer, SpacerBody};
pub use spinner::{BusyBar, BusyBarBody, Spinner, SpinnerBody};
pub use surface::{
    ClippedSurface, ClippedSurfaceBody, Elevation, Surface, SurfaceBody, SurfaceProps,
    chassis_clip_box,
};
pub use switch::{Switch, SwitchBody};
pub use text::{InlineText, InlineTextFull, Text};
pub use theme::{AccentBlock, ChromeBlock, Colour, Palette, Scheme, Token, Tone};
pub use themes::{FeelId, PaletteId, SchemeId, ThemeState, ThemeWrite, Themes};
pub use tip::{TIP_DELAY, TIP_MAX_WIDTH, TIP_WARM, Tip, TipHost, TipHostBody};
pub use toast::{
    TOAST_AFTER_HOVER, TOAST_LIFE, TOAST_LIFE_WITH_ACTION, TOAST_PLACES, TOAST_WAITING,
    TOAST_WIDTH, Toast, ToastHost, ToastHostBody, ToastId, Toasts,
};
pub use toggle::{OnToggle, Toggle, ToggleBody, toggle_state};
pub use ui::{Hinted, IntoNode, Lay, Node, ParentNode, PopupNode, Ui};
pub use widget::{AppRoot, Component, OwnCx, Root, View, Widget};
