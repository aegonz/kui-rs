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
pub mod chassis;
mod chip;
mod clip;
mod container;
mod control;
pub mod dashboard;
mod divider;
pub mod feel;
mod field;
pub mod fx;
mod key;
mod keymap;
mod label;
mod look;
#[cfg(feature = "metrics")]
pub mod metrics;
mod numfield;
mod pad;
// Neutral probe theme for `kui-widgets`'s own tests, doctests, and `ab` loads.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod probe;
mod readout;
mod scroll;
mod segmented;
mod spacer;
mod surface;
mod text;
pub mod theme;
mod themes;
mod toggle;
mod ui;
mod widget;

/// Central table of the [`kui_core::node::NodeKind`]s the built-in widgets
/// mount, so no two widget types collide: catalog 0 ([`CatalogId::WIDGETS`])
/// here, and the dashboard catalog's action pad family in [`kinds::dashboard`].
/// Each list is checked in const: no duplicate, and every kind in its
/// catalog and share ([`kui_types::catalog`]).
///
/// [`CatalogId::WIDGETS`]: kui_core::node::CatalogId::WIDGETS
pub(crate) mod kinds {
    use kui_core::node::{CatalogId, NodeKind};
    use kui_types::catalog::{distinct, within};

    /// Catalog 0's kind `local`.
    const fn widget(local: u8) -> NodeKind {
        NodeKind::of(CatalogId::WIDGETS, local)
    }

    pub(crate) const CONTAINER: NodeKind = widget(0);
    pub(crate) const BUTTON: NodeKind = widget(1);
    pub(crate) const DIVIDER: NodeKind = widget(2);
    pub(crate) const SURFACE: NodeKind = widget(3);
    pub(crate) const LABEL: NodeKind = widget(4);
    pub(crate) const TOGGLE: NodeKind = widget(5);
    pub(crate) const SCROLL: NodeKind = widget(6);
    pub(crate) const TEXT_FIELD: NodeKind = widget(7);
    pub(crate) const SCROLL_PORT: NodeKind = widget(8);
    pub(crate) const SCROLL_BAR: NodeKind = widget(9);
    pub(crate) const CLIP: NodeKind = widget(10);
    pub(crate) const SURFACE_CLIPPED: NodeKind = widget(11);
    pub(crate) const SEGMENTED: NodeKind = widget(12);
    pub(crate) const SEGMENTED_FOCUS: NodeKind = widget(13);
    pub(crate) const SEGMENTED_ITEM: NodeKind = widget(14);
    pub(crate) const HINT: NodeKind = widget(15);
    pub(crate) const STRIP_KEY: NodeKind = widget(16);
    pub(crate) const LED: NodeKind = widget(20);
    pub(crate) const CHIP: NodeKind = widget(21);
    pub(crate) const READOUT: NodeKind = widget(22);
    pub(crate) const READOUT_HEAD: NodeKind = widget(23);
    pub(crate) const READOUT_ROW: NodeKind = widget(24);
    pub(crate) const READOUT_CHIP_ROW: NodeKind = widget(25);
    pub(crate) const NUM_FIELD: NodeKind = widget(26);
    pub(crate) const KEYMAP: NodeKind = widget(27);
    pub(crate) const KEYMAP_ROW: NodeKind = widget(28);
    pub(crate) const LEGEND: NodeKind = widget(29);
    pub(crate) const LEGEND_ITEM: NodeKind = widget(30);

    /// Every catalog-0 kind, for the const checks. 17-19 were the action
    /// pad family's before it moved to the dashboard catalog.
    pub(crate) const ALL: &[NodeKind] = &[
        CONTAINER,
        BUTTON,
        DIVIDER,
        SURFACE,
        LABEL,
        TOGGLE,
        SCROLL,
        TEXT_FIELD,
        SCROLL_PORT,
        SCROLL_BAR,
        CLIP,
        SURFACE_CLIPPED,
        SEGMENTED,
        SEGMENTED_FOCUS,
        SEGMENTED_ITEM,
        HINT,
        STRIP_KEY,
        LED,
        CHIP,
        READOUT,
        READOUT_HEAD,
        READOUT_ROW,
        READOUT_CHIP_ROW,
        NUM_FIELD,
        KEYMAP,
        KEYMAP_ROW,
        LEGEND,
        LEGEND_ITEM,
    ];
    const _: () = assert!(distinct(ALL), "two catalog-0 kinds share a number");
    const _: () = assert!(
        within(ALL, CatalogId::WIDGETS, 0, u8::MAX),
        "a catalog-0 kind is outside catalog 0"
    );

    /// The dashboard catalog's kinds that kui-widgets mounts: the action
    /// pad family. kui-widgets takes the catalog's locals from `0x80`;
    /// kui-dashboard's own kinds take those below
    /// ([`CatalogId::DASHBOARD`]).
    pub(crate) mod dashboard {
        use kui_core::node::{CatalogId, NodeKind};
        use kui_types::catalog::{distinct, within};

        /// The dashboard catalog's kind `local`.
        const fn dashboard(local: u8) -> NodeKind {
            NodeKind::of(CatalogId::DASHBOARD, local)
        }

        pub(crate) const ACTION_BAY: NodeKind = dashboard(0x80);
        pub(crate) const ACTION_PAD: NodeKind = dashboard(0x81);
        pub(crate) const ACTION_PAD_HINT: NodeKind = dashboard(0x82);

        /// Every kind kui-widgets numbers in the dashboard catalog.
        pub(crate) const ALL: &[NodeKind] = &[ACTION_BAY, ACTION_PAD, ACTION_PAD_HINT];
        const _: () = assert!(distinct(ALL), "two action pad kinds share a number");
        const _: () = assert!(
            within(ALL, CatalogId::DASHBOARD, 0x80, u8::MAX),
            "an action pad kind is outside kui-widgets' share of the dashboard catalog"
        );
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
mod tests;

pub use button::{
    Button, ButtonBody, Click, CueTrigger, CueWatch, Interaction, Response, button_state,
};
pub use chassis::{CUES, Cue, Cues};
pub use chip::{
    Chip, ChipBody, ChipCell, ChipSource, ChipValue, Led, LedBody, ToneCell, ToneSource,
    chip_word_ink,
};
pub use clip::{Clip, ClipBody};
pub use container::{Container, GridLayout, Tracks};
pub use divider::{Divider, DividerBody};
pub use feel::{ChassisSpec, Feel, Finish, Part, PartDraw, Position, Recipe, State, paint_part};
pub use field::{
    DEFAULT_FIELD_MAX_BYTES, DEFAULT_FIELD_RESERVE, DEFAULT_FIELD_WIDTH, FieldAction, FieldSource,
    FieldState, FieldValue, MIN_FIELD_HEIGHT, TextField, TextFieldBody,
};
pub use fx::{
    AMBIENT_DRIFT_SLOT, Ambient, AmbientKind, Anchor, Blend, EffectRecipe, EffectSet, Emitter,
    FX_EMITTERS, FX_LIFE_MS, FX_PARTICLES, FX_REACH, FxOverride, MIN_AMBIENT_PERIOD_MS, Side,
    SoundId, Sprite, States,
};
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
pub use look::{LayoutRef, Look, Mute, RecipeRef, Scope, Theme, Themed, WidgetInput, WidgetProps};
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
pub use readout::{
    BlockerCell, BlockerSource, BlockerValue, FinishCell, FinishSource, MAX_READOUT_ROWS, Readout,
    ReadoutBody, ReadoutChipRow, ReadoutChipRowBody, ReadoutHeadBody, ReadoutHeadSpec, ReadoutRow,
    ReadoutRowBody, RowList, RowTextSpec,
};
pub use scroll::{
    Scroll, ScrollAxes, ScrollBarBody, ScrollExtent, ScrollFrameBody, ScrollPortBody, ScrollState,
    chassis_inset,
};
pub use segmented::{
    BoolSource, CUSTOM_INDEX, CopyCell, CountSource, CustomSeg, GroupSegmentBody, Hint, HintBody,
    HintList, IndexSource, MAX_SEGMENTS, MaskSource, OnSelect, Seg, Segmented, SegmentedBody,
    SegmentedState, SegmentedStore, StripPageKeyBody, Variant,
};
pub use spacer::{Spacer, SpacerBody};
pub use surface::{
    ClippedSurface, ClippedSurfaceBody, Elevation, Surface, SurfaceBody, SurfaceProps,
    chassis_clip_box,
};
pub use text::{InlineText, InlineTextFull, Text};
pub use theme::{AccentBlock, ChromeBlock, Palette, Scheme, Token, Tone};
pub use themes::{FeelId, PaletteId, SchemeId, ThemeState, ThemeWrite, Themes};
pub use toggle::{OnToggle, Toggle, ToggleBody, toggle_state};
pub use ui::{Hinted, IntoNode, Lay, Node, ParentNode, Ui};
pub use widget::{AppRoot, Component, Root, View, Widget};
