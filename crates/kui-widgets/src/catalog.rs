//! Parts as data, in catalogs: each [`Part`] is a handle to its
//! [`PartSpec`], and a [`Catalog`] lists one owner's parts and node kinds
//! under one [`CatalogId`].
//!
//! A spec holds the static facts a widget mounts by and a feel is checked
//! by: the part's cap, its focus ring, its shape, which finishes it tones,
//! its own room, and the catalog-0 part it falls back to when a feel gives
//! it no row (none for a required part). Catalog 0's specs are
//! [`WIDGET_PARTS`], declared from one list (this crate's `declare_parts!`)
//! with their [`Part`] constants; the panels catalog's are in
//! [`crate::panels`].
//!
//! A part's id names its catalog and its index in that catalog
//! ([`PartId`]), as a node kind does ([`kui_core::node::NodeKind`]). An app
//! declares its own catalog with [`PartSpec`]s and [`Catalog::new`], gives
//! it per-feel looks with [`crate::feel::CatalogLook`], and registers it
//! at start-up (`kui::App::catalog`, or [`crate::Theme::install_with`]).
//!
//! **The fallback rule** (ADR-055, decision 12). A part draws the feel's
//! row for it. When the feel has none, it draws its fallback's row in the
//! same finish: the recipes are lent, the effects never are (a lent row
//! carries no effect), and the room is always the part's own. A lent
//! recipe still carries its fallback's room in `Recipe::layout` (and a
//! stand-in recipe its stand-in's), so a widget body reads such a part's
//! room from the look (`Look::layout`) in every lane, Paint included, never
//! from the recipe. A part with no chassis rows draws no motion.
//! [`Catalog::new`] checks every fallback in const: it is a catalog-0 part
//! (an earlier one for a catalog-0 part), the part's cap covers the
//! fallback's, the shapes match, a part is positioned exactly when its
//! fallback is, a refusable part falls back to a refusable one, a part with
//! rows to a part with rows, and the part's toned finishes are the
//! fallback's. A required part's cap covers its stand-in's (the kernel part
//! of its shape).
//!
//! **The generic set** (1.2). After the kernel and the parts of today's
//! widgets, catalog 0 declares the parts later controls draw:
//! [`Part::TRACK`], [`Part::FILL`], [`Part::THUMB`], [`Part::CHECK`],
//! [`Part::RADIO`], [`Part::MENU_ITEM`], [`Part::POPOVER`],
//! [`Part::TOOLTIP`], [`Part::NOTICE`] and [`Part::SKELETON`]. Each has a
//! cap, a room and a fallback, so a control drawing one works under every
//! theme from its first commit; the PR that adds the control gives the
//! shipped themes its looks. A pop-up's motion, edge margin and dim are
//! the feel's [`crate::feel::PopupMetrics`], not a recipe's.
//!
//! **The contract a theme meets for every part it styles** (ADR-055
//! decision 9), checked in const by [`crate::Feel::fits`]:
//! - no recipe draws more records than the part's cap, in any state;
//! - all five finishes share one layout;
//! - a ring part draws rings, and a flush ring stays inside its box
//!   (`grow <= 0`);
//! - a refusable part keeps `Refused` distinct in every finish;
//! - every transition stays within [`crate::feel::MOTION_MS`];
//! - inks name roles, not looks: a recipe's ink is the colour of the
//!   labels and icons drawn on it.
//!
//! A lent row brings its fallback's layers in every state, radius, border
//! and seam widths, press and motions; never its effects and never its
//! room. What is not a part: labels, glyphs and icons are inks; a tab is a
//! [`Part::GROUP_SEGMENT`] in a [`Part::SEGMENT_GROUP`]; a badge is a
//! [`Part::CHIP`]; a toolbar row is a surface ([`Part::SUNKEN`],
//! [`Part::BASE`], [`Part::RAISED`] or [`Part::FLOAT`]); scrims, dividers
//! and splitters are tokens; a spinner is segment lines in an ink.

use std::fmt;

use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::CatalogId;
use kui_types::icon::IconSet;

use crate::feel::{FINISHES, Finish, Layout, PARTS, Part};
use crate::theme::{Colour, ColourSpec, Ref, Rule, Token, alpha8};

/// A part's id: its catalog and its index in the catalog (its local
/// index). It packs as catalog `<< 8 |` local ([`Self::get`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PartId {
    catalog: CatalogId,
    local: u8,
}

impl PartId {
    /// Part `local` of `catalog`.
    #[must_use]
    pub const fn of(catalog: CatalogId, local: u8) -> Self {
        Self { catalog, local }
    }

    /// The catalog the part belongs to.
    #[must_use]
    pub const fn catalog(self) -> CatalogId {
        self.catalog
    }

    /// The part's index in its catalog.
    #[must_use]
    pub const fn local(self) -> u8 {
        self.local
    }

    /// The packed id: catalog `<< 8 |` local.
    #[must_use]
    pub const fn get(self) -> u16 {
        ((self.catalog.get() as u16) << 8) | self.local as u16
    }
}

/// What a part's recipes draw, as [`crate::Feel::fits`] checks them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shape {
    /// A box: a face, its shadows, border and seams.
    Box,
    /// A focus ring around a control: ring layers only.
    Ring,
    /// A focus ring drawn inside its control: ring layers with `grow <= 0`.
    FlushRing,
}

impl Shape {
    /// Whether `self` and `other` are the same shape (`==` for const code).
    #[must_use]
    pub const fn is(self, other: Self) -> bool {
        self as u8 == other as u8
    }
}

/// A set of [`Finish`]es, one bit each.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FinishSet(u8);

impl FinishSet {
    /// No finish.
    pub const NONE: Self = Self(0);

    /// The set of `finishes`.
    #[must_use]
    pub const fn of(finishes: &[Finish]) -> Self {
        let mut bits = 0;
        let mut i = 0;
        while i < finishes.len() {
            bits |= 1 << finishes[i] as u8;
            i += 1;
        }
        Self(bits)
    }

    /// Whether `finish` is in the set.
    #[must_use]
    pub const fn contains(self, finish: Finish) -> bool {
        self.0 & (1 << finish as u8) != 0
    }

    /// Whether every finish of the set is in `other`.
    #[must_use]
    pub const fn within(self, other: Self) -> bool {
        self.0 & !other.0 == 0
    }
}

impl fmt::Debug for FinishSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set()
            .entries(Finish::ALL.iter().filter(|&&finish| self.contains(finish)))
            .finish()
    }
}

/// A part's static facts. [`Part`] reads every fact from here, so no code
/// matches on parts.
///
/// Build one with [`Self::new`] and the builders below, in a catalog's
/// list: its id and name come from its place there ([`Self::named`]).
#[derive(Debug)]
pub struct PartSpec {
    /// The part's id.
    pub id: PartId,
    /// Its name, as `Debug` prints the part.
    pub name: &'static str,
    /// The most records a recipe of the part may draw in one state
    /// ([`Part::cap`]).
    pub cap: u8,
    /// The chassis rows a node drawing the part owns: 2 for an interactive
    /// part (`row(0)` affine for the press, `row(1)` opacity for fades), 0
    /// otherwise ([`Part::chassis`]).
    pub rows: u8,
    /// The focus-ring part drawn for a standalone interactive node of the
    /// part ([`Part::ring`]). A catalog-0 ring part.
    pub ring: Option<PartId>,
    /// What its recipes draw.
    pub shape: Shape,
    /// Whether it joins a contiguous positioned run ([`Part::positioned`]).
    pub positioned: bool,
    /// Whether its refused state must stay distinct ([`Part::refusable`]).
    pub refusable: bool,
    /// The finishes with a recipe of their own in the shipped feels
    /// ([`Part::toned`]).
    pub toned: FinishSet,
    /// The part's own room: what its widget pads by and its least size
    /// when the feel's row for it is lent by its fallback ([`Part::room`]).
    pub room: &'static Layout,
    /// The catalog-0 part whose row it draws when a feel gives it none
    /// ([`Part::fallback`]). `None` for a required part: the kernel, and
    /// parts no catalog-0 part can stand in for.
    pub fallback: Option<PartId>,
}

impl PartSpec {
    /// A required box part with cap `cap` and room `room`: no ring, rows,
    /// position, refusal, tone or fallback. Its id and name are set by its
    /// catalog's list (this crate's `declare_parts!`, or [`Self::named`]).
    #[must_use]
    pub const fn new(cap: u8, room: &'static Layout) -> Self {
        Self {
            id: PartId::of(CatalogId::WIDGETS, 0),
            name: "",
            cap,
            rows: 0,
            ring: None,
            shape: Shape::Box,
            positioned: false,
            refusable: false,
            toned: FinishSet::NONE,
            room,
            fallback: None,
        }
    }

    /// This spec as an interactive part: two chassis rows and focus ring
    /// `ring`, a catalog-0 ring part.
    #[must_use]
    pub const fn interactive(self, ring: PartId) -> Self {
        Self {
            rows: 2,
            ring: Some(ring),
            ..self
        }
    }

    /// This spec with shape `shape`.
    #[must_use]
    pub const fn shaped(self, shape: Shape) -> Self {
        Self { shape, ..self }
    }

    /// This spec as a positioned part (seams and radii by its place in a
    /// run).
    #[must_use]
    pub const fn positioned(self) -> Self {
        Self {
            positioned: true,
            ..self
        }
    }

    /// This spec as a refusable part.
    #[must_use]
    pub const fn refusable(self) -> Self {
        Self {
            refusable: true,
            ..self
        }
    }

    /// This spec with recipes of their own in `finishes`.
    #[must_use]
    pub const fn toned(self, finishes: &[Finish]) -> Self {
        Self {
            toned: FinishSet::of(finishes),
            ..self
        }
    }

    /// This spec falling back to catalog-0 part `fallback`: no longer
    /// required.
    #[must_use]
    pub const fn falls_back_to(self, fallback: PartId) -> Self {
        Self {
            fallback: Some(fallback),
            ..self
        }
    }

    /// This spec as part `id`, named `name`: what a catalog's list sets.
    #[must_use]
    pub const fn named(self, name: &'static str, id: PartId) -> Self {
        Self { id, name, ..self }
    }

    /// Whether every feel must give the part a row: it has no fallback.
    #[must_use]
    pub const fn required(&self) -> bool {
        self.fallback.is_none()
    }
}

/// Rooms a part spec takes ([`PartSpec::room`]): generic defaults, in
/// points, that size a part when its row is lent.
pub mod room {
    use super::{EdgeInsets, Layout, Size};

    /// No room: rings, flat faces and rows that size from their content.
    pub static NONE: Layout = Layout::NONE;

    /// A key's: 6 by 12 points of padding, at least 30 points square.
    pub static KEY: Layout = Layout {
        insets: EdgeInsets {
            top: 6.0,
            right: 12.0,
            bottom: 6.0,
            left: 12.0,
        },
        min: Size::new(30.0, 30.0),
    };

    /// A compact control's: 4 by 8 points of padding, at least 24 points
    /// square.
    pub static COMPACT: Layout = Layout {
        insets: EdgeInsets {
            top: 4.0,
            right: 8.0,
            bottom: 4.0,
            left: 8.0,
        },
        min: Size::new(24.0, 24.0),
    };

    /// A well's: 8 points of padding.
    pub static WELL: Layout = Layout {
        insets: EdgeInsets::all(8.0),
        min: Size::ZERO,
    };

    /// A panel's: 12 points of padding.
    pub static PANEL: Layout = Layout {
        insets: EdgeInsets::all(12.0),
        min: Size::ZERO,
    };

    /// A mark's: at least 2 points square.
    pub static MARK: Layout = Layout {
        insets: EdgeInsets::ZERO,
        min: Size::new(2.0, 2.0),
    };

    /// An indicator light's: at least 8 points square.
    pub static LED: Layout = Layout {
        insets: EdgeInsets::ZERO,
        min: Size::new(8.0, 8.0),
    };

    /// A small toggle's: a checkbox, a radio circle or a thumb, at least
    /// 18 points square.
    pub static TOGGLE: Layout = Layout {
        insets: EdgeInsets::ZERO,
        min: Size::new(18.0, 18.0),
    };

    /// A track's: a groove at least 4 points each way, thin enough for a
    /// progress bar or a meter. The control sets the length and the
    /// thickness it draws (a switch's track as tall as its thumb).
    pub static TRACK: Layout = Layout {
        insets: EdgeInsets::ZERO,
        min: Size::new(4.0, 4.0),
    };
}

/// The finishes a key tones.
pub(crate) const KEY_TONES: &[Finish] = &[Finish::Primary, Finish::Positive, Finish::Negative];
/// The finishes a segment tones.
pub(crate) const SEGMENT_TONES: &[Finish] = &[Finish::Positive, Finish::Negative, Finish::Warning];
/// The finishes a status part tones.
const STATUS_TONES: &[Finish] = &[
    Finish::Primary,
    Finish::Positive,
    Finish::Negative,
    Finish::Warning,
];

/// Declares a catalog's parts from one list: each part's local index (in
/// a `local` module, numbered in list order, with `local::COUNT`), the
/// catalog's spec array (each spec named for its constant and placed at its
/// index), and a [`Part`] constant per part, in `impl Part` (`consts part`)
/// or in the calling module (`consts free`). A constant cannot point at
/// another part's spec, and no spec is left without a constant.
macro_rules! declare_parts {
    (
        catalog $catalog:expr;
        $(#[$smeta:meta])*
        $svis:vis static $specs:ident;
        consts $holder:ident;
        $( $(#[$meta:meta])* $name:ident = $spec:expr; )*
    ) => {
        /// The catalog's local indices, in list order.
        pub(crate) mod local {
            #[allow(clippy::wildcard_imports, reason = "the list's expressions name the parent's items")]
            use super::*;

            #[allow(non_camel_case_types, clippy::upper_case_acronyms, reason = "one variant per part constant")]
            #[repr(u8)]
            enum Index {
                $($name),*
            }

            $(
                pub(crate) const $name: PartId = PartId::of($catalog, Index::$name as u8);
            )*

            /// How many parts the list declares.
            pub(crate) const COUNT: usize = [$(Index::$name),*].len();
        }

        $(#[$smeta])*
        $svis static $specs: [PartSpec; local::COUNT] = [
            $( $spec.named(::core::stringify!($name), local::$name) ),*
        ];

        declare_parts!(@consts $holder $specs; $( $(#[$meta])* $name; )*);
    };
    (@consts part $specs:ident; $( $(#[$meta:meta])* $name:ident; )*) => {
        impl Part {
            $(
                $(#[$meta])*
                pub const $name: Self = Self::of(&$specs[local::$name.local() as usize]);
            )*
        }
    };
    (@consts free $specs:ident; $( $(#[$meta:meta])* $name:ident; )*) => {
        $(
            $(#[$meta])*
            pub const $name: Part = Part::of(&$specs[local::$name.local() as usize]);
        )*
    };
}
pub(crate) use declare_parts;

declare_parts! {
    catalog CatalogId::WIDGETS;
    /// Catalog 0's part specs, by local index: the kernel's seven, then the
    /// generic parts. A fallback names an earlier part.
    pub static WIDGET_PARTS;
    consts part;

    /// A standalone key: a button.
    KEY = PartSpec::new(5, &room::KEY)
        .interactive(local::FOCUS_RING)
        .toned(KEY_TONES);
    /// The focus ring around a standalone control: drawn when the control
    /// has focus by the keyboard.
    FOCUS_RING = PartSpec::new(1, &room::NONE).shaped(Shape::Ring);
    /// The focus ring around a text field: drawn when the field has focus.
    FIELD_RING = PartSpec::new(1, &room::NONE).shaped(Shape::Ring);
    /// Depth-0 base surface (`Token::Bg`, no shadows).
    BASE = PartSpec::new(1, &room::NONE);
    /// Depth-−2 sunken surface (`Token::Bay`, `PressRim`, inner shadows).
    SUNKEN = PartSpec::new(3, &room::WELL);
    /// Depth-+1 raised slab surface (outer drop/lift, `RaiseHi`→`RaiseLo`, `RaiseRim`).
    RAISED = PartSpec::new(4, &room::PANEL);
    /// Depth-+2 floating panel surface (deep/tight drop, `FloatHi`→`FloatLo`, `FloatRim`).
    FLOAT = PartSpec::new(4, &room::PANEL);
    /// Generic table row hover/pressed/selected look (table-owned node).
    ROW = PartSpec::new(5, &room::NONE);
    /// Table row edge mark whose finishes are roles: `Neutral` is the tint
    /// mark, `Primary` is the pivot edge, and `Warning` is the stale edge.
    ROW_MARK = PartSpec::new(1, &room::MARK).toned(&[Finish::Primary, Finish::Warning]);
    /// Sticky table header scrolled shadow strip.
    TABLE_HEAD = PartSpec::new(1, &room::NONE).falls_back_to(local::BASE);
    /// Compact key used for table row actions (table-owned, no chassis rows)
    /// or standalone steppers (`Part::MICRO_KEY.chassis()`, 2 rows + `FOCUS_RING`).
    MICRO_KEY = PartSpec::new(5, &room::COMPACT)
        .interactive(local::FOCUS_RING)
        .falls_back_to(local::KEY);
    /// In-row segmented group cushion (table-owned).
    SEGMENT_GROUP_IN_ROW = PartSpec::new(5, &room::WELL).falls_back_to(local::SUNKEN);
    /// Standalone segmented group cushion.
    SEGMENT_GROUP = PartSpec::new(5, &room::WELL).falls_back_to(local::SUNKEN);
    /// Segment inside a segmented group (positioned, flush `SEGMENT_RING`).
    GROUP_SEGMENT = PartSpec::new(4, &room::COMPACT)
        .interactive(local::SEGMENT_RING)
        .positioned()
        .toned(SEGMENT_TONES);
    /// Flush focus ring drawn inside a segment or pad (`grow <= 0`, instant).
    SEGMENT_RING = PartSpec::new(1, &room::NONE).shaped(Shape::FlushRing);
    /// Compact keycap hint badge (`Idle`, `Disabled`).
    HINT = PartSpec::new(3, &room::COMPACT).falls_back_to(local::SUNKEN);
    /// Windowed segment strip cushion ([`Variant::Strip`](crate::Variant::Strip)).
    STRIP = PartSpec::new(5, &room::WELL).falls_back_to(local::SUNKEN);
    /// Segment inside a windowed strip (positioned, flush `SEGMENT_RING`).
    STRIP_SEGMENT = PartSpec::new(4, &room::COMPACT)
        .interactive(local::SEGMENT_RING)
        .positioned()
        .toned(SEGMENT_TONES);
    /// A windowed strip's page key (`‹` / `›`, standalone cushion with `FOCUS_RING`).
    STRIP_KEY = PartSpec::new(5, &room::COMPACT)
        .interactive(local::FOCUS_RING)
        .falls_back_to(local::KEY);
    /// Status chip pill (toned in all five finishes).
    CHIP = PartSpec::new(4, &room::COMPACT).toned(STATUS_TONES);
    /// Status LED indicator (pip + glow, toned in all five finishes).
    LED = PartSpec::new(2, &room::LED).toned(STATUS_TONES);
    /// Outcome readout well: what a confirm will do (refusable;
    /// `Positive`/`Negative` tone one edge).
    READOUT = PartSpec::new(5, &room::WELL)
        .refusable()
        .toned(&[Finish::Positive, Finish::Negative]);

    // The generic set (1.2 A4): parts the controls of 1.4, 1.7 and 1.8
    // draw, declared before those controls so each works under every
    // theme from its first commit. A theme that does not style one draws
    // its fallback's row in the part's own room.

    /// The groove of a slider, switch, progress bar or meter.
    TRACK = PartSpec::new(4, &room::TRACK).falls_back_to(local::SUNKEN);
    /// The filled share of a progress bar, meter or slider; over a limit
    /// it takes `Negative` or `Warning`.
    FILL = PartSpec::new(4, &room::NONE)
        .toned(GENERIC_STATUS_TONES)
        .falls_back_to(local::CHIP);
    /// A slider's or switch's knob.
    THUMB = PartSpec::new(5, &room::TOGGLE)
        .interactive(local::FOCUS_RING)
        .falls_back_to(local::KEY);
    /// A checkbox's box; checked is `Primary`.
    CHECK = PartSpec::new(5, &room::TOGGLE)
        .interactive(local::FOCUS_RING)
        .toned(&[Finish::Primary])
        .falls_back_to(local::KEY);
    /// A radio button's circle; on is `Primary`.
    RADIO = PartSpec::new(5, &room::TOGGLE)
        .interactive(local::FOCUS_RING)
        .toned(&[Finish::Primary])
        .falls_back_to(local::KEY);
    /// A row in a menu or pop-up list: a hover highlight, and `Selected`
    /// for the current choice.
    MENU_ITEM = PartSpec::new(5, &room::COMPACT).falls_back_to(local::ROW);
    /// The body of a popover, menu, pop-up list, sheet, alert or toast. Its
    /// motion, edge margin and dim are the feel's
    /// [`PopupMetrics`](crate::feel::PopupMetrics), not the recipe's.
    POPOVER = PartSpec::new(4, &room::PANEL).falls_back_to(local::FLOAT);
    /// A tooltip's body.
    TOOLTIP = PartSpec::new(4, &room::COMPACT).falls_back_to(local::FLOAT);
    /// A banner's body.
    NOTICE = PartSpec::new(5, &room::PANEL)
        .toned(GENERIC_STATUS_TONES)
        .falls_back_to(local::CHIP);
    /// A loading placeholder block.
    SKELETON = PartSpec::new(3, &room::NONE).falls_back_to(local::SUNKEN);
}

/// The finishes the generic set's status parts tone: [`Part::FILL`] and
/// [`Part::NOTICE`].
const GENERIC_STATUS_TONES: &[Finish] = &[
    Finish::Primary,
    Finish::Positive,
    Finish::Negative,
    Finish::Warning,
];

/// Catalog 0: kui-widgets' parts and node kinds. Every window registers it
/// first.
pub static WIDGETS: Catalog = Catalog::checked(
    CatalogId::WIDGETS,
    "widgets",
    crate::kinds::NAMES,
    &WIDGET_PARTS,
);

/// A catalog: one owner's parts and node kinds under one [`CatalogId`].
///
/// It is registered with a window at start-up (`kui::App::catalog`,
/// [`crate::Theme::install_with`]). Catalog 0 ([`WIDGETS`]) is always
/// registered; two catalogs with one id stop the install. Declare it as a
/// `static`: a window tells catalogs apart by address. A part of an
/// unregistered catalog whose id a registered one holds reads the
/// registered catalog's cells, so an id has one owner ([`CatalogId`]).
///
/// [`Self::new`] checks the parts in const, so a `static` catalog that
/// breaks a rule does not compile: each spec sits at its own index in the
/// catalog, an interactive part takes a catalog-0 ring part and two rows,
/// and every fallback keeps the rule in the module docs. An app names its
/// parts with [`Self::at`].
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(3, &room::WELL)
///     .falls_back_to(Part::SUNKEN.id())
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// const DIAL: Part = CATALOG.at(0);
/// assert_eq!(DIAL.fallback(), Some(Part::SUNKEN));
/// assert_eq!(CATALOG.part(1), None);
/// ```
///
/// A part whose cap is below its fallback's does not build (the error
/// code is not checked; the passing twin is the example above):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(2, &room::WELL)
///     .falls_back_to(Part::SUNKEN.id())
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// An interactive part (one with rows) whose fallback has none does not
/// build either (passing twin: a key that falls back to `KEY`, as
/// `MICRO_KEY` does):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::KEY)
///     .interactive(Part::FOCUS_RING.id())
///     .falls_back_to(Part::RAISED.id())
///     .named("KNOB", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::KEY)
///     .interactive(Part::FOCUS_RING.id())
///     .falls_back_to(Part::KEY.id())
///     .named("KNOB", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// assert_eq!(CATALOG.part(0).map(Part::cap), Some(5));
/// ```
///
/// A plain box that falls back to a positioned part (whose recipes carry
/// seams) does not build (passing twin: the `DIAL` example):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::WELL)
///     .falls_back_to(Part::GROUP_SEGMENT.id())
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// Nor does a required box with no quad for its stand-in, `BASE` (passing
/// twin: the same part with cap 1):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(0, &room::WELL)
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(1, &room::WELL)
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// assert!(CATALOG.at(0).required());
/// ```
///
/// Catalog 0 is kui-widgets' own ([`WIDGETS`]): a catalog under its id
/// does not build (passing twin: the same catalog under an app id):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::catalog::Catalog;
///
/// static CATALOG: Catalog = Catalog::new(CatalogId::WIDGETS, "mine", &[], &[]);
/// ```
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::catalog::Catalog;
///
/// static CATALOG: Catalog = Catalog::new(CatalogId::app(3), "mine", &[], &[]);
/// assert!(CATALOG.parts().is_empty());
/// ```
///
/// Nor does a spec at another index than its id's (passing twin: the
/// `DIAL` example):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(3, &room::WELL)
///     .falls_back_to(Part::SUNKEN.id())
///     .named("DIAL", PartId::of(GAUGES, 1))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// Nor an interactive part whose ring is not a ring part (passing twin:
/// the `KNOB` example, ringed by `FOCUS_RING`):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::KEY)
///     .interactive(Part::KEY.id())
///     .falls_back_to(Part::KEY.id())
///     .named("KNOB", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// Nor a part that falls back to a part outside catalog 0 (passing twin:
/// the `DIAL` example):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::Part;
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 2] = [
///     PartSpec::new(3, &room::WELL)
///         .falls_back_to(Part::SUNKEN.id())
///         .named("DIAL", PartId::of(GAUGES, 0)),
///     PartSpec::new(3, &room::WELL)
///         .falls_back_to(PartId::of(GAUGES, 0))
///         .named("GAUGE", PartId::of(GAUGES, 1)),
/// ];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// Nor a part that tones a finish its fallback does not (passing twin:
/// the same finish toned on a part that falls back to `KEY`, which tones
/// it):
///
/// ```compile_fail
/// use kui_core::node::CatalogId;
/// use kui_widgets::{Finish, Part};
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::WELL)
///     .falls_back_to(Part::SUNKEN.id())
///     .toned(&[Finish::Primary])
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// ```
///
/// ```
/// use kui_core::node::CatalogId;
/// use kui_widgets::{Finish, Part};
/// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
///
/// const GAUGES: CatalogId = CatalogId::app(3);
/// static PARTS: [PartSpec; 1] = [PartSpec::new(5, &room::WELL)
///     .falls_back_to(Part::KEY.id())
///     .toned(&[Finish::Primary])
///     .named("DIAL", PartId::of(GAUGES, 0))];
/// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
/// assert_eq!(CATALOG.at(0).fallback(), Some(Part::KEY));
/// ```
#[derive(Debug)]
pub struct Catalog {
    id: CatalogId,
    name: &'static str,
    kinds: &'static [(u8, &'static str)],
    parts: &'static [PartSpec],
    icons: &'static [&'static IconSet],
    colours: &'static [ColourSpec],
}

impl Catalog {
    /// Catalog `id`, named `name`, with node kind names `kinds` (each a
    /// local number and its name; the crate's `kui_types::kinds!` list's
    /// `NAMES`) and part specs `parts`, by local index.
    ///
    /// # Panics
    ///
    /// At compile time in a `static`, when `id` is catalog 0's
    /// (kui-widgets' own, [`WIDGETS`]), when a part breaks a catalog rule
    /// (the message names it), or two kind names share a number.
    #[must_use]
    pub const fn new(
        id: CatalogId,
        name: &'static str,
        kinds: &'static [(u8, &'static str)],
        parts: &'static [PartSpec],
    ) -> Self {
        assert!(
            id.get() != CatalogId::WIDGETS.get(),
            "catalog 0 is kui-widgets' own (WIDGETS): an app's catalog takes an id of its own \
             (CatalogId::app)"
        );
        Self::checked(id, name, kinds, parts)
    }

    /// [`Self::new`] under any id, catalog 0's included: how [`WIDGETS`]
    /// is built.
    const fn checked(
        id: CatalogId,
        name: &'static str,
        kinds: &'static [(u8, &'static str)],
        parts: &'static [PartSpec],
    ) -> Self {
        assert!(
            parts.len() <= 256,
            "a catalog holds at most 256 parts (local indices 0-255)"
        );
        assert!(
            specs_at_their_index(id, parts),
            "each of a catalog's specs is a part of the catalog at its own local index"
        );
        assert!(
            rings_are_ring_parts(parts),
            "an interactive part's ring is a catalog-0 ring part, and it owns two chassis rows; \
             a part with no ring owns none"
        );
        assert!(
            fallbacks_in_catalog_0(id, parts),
            "a fallback is a catalog-0 part, and an earlier one for a catalog-0 part"
        );
        assert!(
            fallback_caps_fit(parts),
            "a part's cap is at least its fallback's, so the fallback never draws past its reserve"
        );
        assert!(
            fallbacks_keep_shape(parts),
            "a part falls back to a part of its shape (box, ring, flush ring), a positioned part \
             to a positioned one and only to one, and a refusable part to a refusable one"
        );
        assert!(
            fallbacks_keep_rows(parts),
            "an interactive part (with chassis rows) falls back to an interactive part"
        );
        assert!(
            fallbacks_keep_tones(parts),
            "a part's toned finishes are toned in its fallback"
        );
        assert!(
            stand_in_caps_fit(parts),
            "a required part's cap covers its stand-in's (BASE for a box, FOCUS_RING for a ring)"
        );
        assert!(
            kind_names_distinct(kinds),
            "two of a catalog's kind names share a local number"
        );
        Self {
            id,
            name,
            kinds,
            parts,
            icons: &[],
            colours: &[],
        }
    }

    /// This catalog with icon sets `sets` of its own: a window that
    /// registers it loads them (`kui::App::catalog`), so its widgets and the
    /// app's draw their icons.
    #[must_use]
    pub const fn with_icons(mut self, sets: &'static [&'static IconSet]) -> Self {
        self.icons = sets;
        self
    }

    /// This catalog with colours `colours` of its own, by local index: a
    /// window that registers it keeps their values in its palette, and its
    /// widgets read them with [`crate::Look::colour`].
    ///
    /// ```
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::Catalog;
    /// use kui_widgets::theme::{Colour, ColourSpec, Ref, Token};
    ///
    /// static COLOURS: [ColourSpec; 3] = [
    ///     ColourSpec::token("line", Token::Accent),
    ///     ColourSpec::mixed("line_soft", Ref::Local(0), 24, Ref::Local(2)),
    ///     ColourSpec::token("plot_bg", Token::Bg),
    /// ];
    /// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// const LINE_SOFT: Colour = CHART.colour(1);
    /// assert_eq!(LINE_SOFT.token(), Token::Accent);
    /// assert_eq!(LINE_SOFT.alpha(), 61);
    /// ```
    ///
    /// A mix names roots only, of opaque tokens:
    ///
    /// ```compile_fail,E0080
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::Catalog;
    /// use kui_widgets::theme::{ColourSpec, Ref, Token};
    /// static COLOURS: [ColourSpec; 3] = [
    ///     ColourSpec::token("line", Token::Accent),
    ///     ColourSpec::mixed("soft", Ref::Local(0), 24, Ref::Token(Token::Bg)),
    ///     ColourSpec::mixed("softer", Ref::Local(1), 50, Ref::Token(Token::Bg)),
    /// ];
    /// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// ```
    ///
    /// ```compile_fail,E0080
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::Catalog;
    /// use kui_widgets::theme::{ColourSpec, Ref, Token};
    /// // A mix naming itself.
    /// static COLOURS: [ColourSpec; 1] = [ColourSpec::mixed("soft", Ref::Local(0), 24, Ref::Token(Token::Bg))];
    /// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// ```
    ///
    /// ```compile_fail,E0080
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::Catalog;
    /// use kui_widgets::theme::{ColourSpec, Ref, Token};
    /// // A root of a translucent token as a mix operand.
    /// static COLOURS: [ColourSpec; 2] = [
    ///     ColourSpec::token("glow", Token::AccentGlow),
    ///     ColourSpec::mixed("soft", Ref::Local(0), 24, Ref::Token(Token::Bg)),
    /// ];
    /// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// ```
    ///
    /// ```compile_fail,E0080
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::Catalog;
    /// use kui_widgets::theme::{ColourSpec, Token};
    /// // Two colours of one name.
    /// static COLOURS: [ColourSpec; 2] = [
    ///     ColourSpec::token("line", Token::Accent),
    ///     ColourSpec::token("line", Token::Warning),
    /// ];
    /// static CHART: Catalog = Catalog::new(CatalogId::app(9), "chart", &[], &[]).with_colours(&COLOURS);
    /// ```
    ///
    /// # Panics
    ///
    /// When the catalog has more than 256 colours, two share a name, or a
    /// mix's `Local` operand is out of range, is not a root, or is a root of
    /// a translucent token: a `const` or `static` catalog does not build.
    #[must_use]
    pub const fn with_colours(mut self, colours: &'static [ColourSpec]) -> Self {
        assert!(
            colours.len() <= 256,
            "a catalog holds at most 256 colours (local indices 0-255)"
        );
        assert!(
            colour_names_distinct(colours),
            "two of a catalog's colours share a name"
        );
        assert!(
            mix_operands_are_opaque_roots(colours),
            "a mix's local operand is a root of the catalog, of an opaque token"
        );
        self.colours = colours;
        self
    }

    /// Its colours, by local index ([`Self::with_colours`]).
    #[must_use]
    pub const fn colours(&self) -> &'static [ColourSpec] {
        self.colours
    }

    /// Its colour at local index `local`, with the token and alpha it draws
    /// where a look does not draw it from the window's extension (a fixed
    /// chrome, a sealed look, or a fixed accent for a colour that reaches
    /// an accent token): a root's token at full alpha, or a mix's `of` root's token at its percent.
    ///
    /// # Panics
    ///
    /// When the catalog has no colour `local` (at compile time in a
    /// `const`).
    #[must_use]
    pub const fn colour(&self, local: u8) -> Colour {
        assert!(
            (local as usize) < self.colours.len(),
            "the catalog has no colour at that local index"
        );
        let (token, alpha, reaches_accent) = match self.colours[local as usize].rule() {
            Rule::Root(token) => (token, u8::MAX, token.is_accent()),
            Rule::Mix { of, with, percent } => {
                let reaches_accent =
                    self.root_token(of).is_accent() || self.root_token(with).is_accent();
                (self.root_token(of), alpha8(percent), reaches_accent)
            }
        };
        Colour::new(self.id, local, token, alpha, reaches_accent)
    }

    /// A mix's operand's token: its own, or the token of the local root it
    /// names.
    const fn root_token(&self, operand: Ref) -> Token {
        match operand {
            Ref::Token(token) => token,
            Ref::Local(j) => match self.colours[j as usize].rule() {
                Rule::Root(token) => token,
                Rule::Mix { .. } => panic!("a mix's operand is a root"),
            },
        }
    }

    /// Its icon sets ([`Self::with_icons`]).
    #[must_use]
    pub const fn icons(&self) -> &'static [&'static IconSet] {
        self.icons
    }

    /// Its id.
    #[must_use]
    pub const fn id(&self) -> CatalogId {
        self.id
    }

    /// Its name, as debug output and install's messages print it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// Its node kinds' names: each a local number and its name.
    #[must_use]
    pub const fn kinds(&self) -> &'static [(u8, &'static str)] {
        self.kinds
    }

    /// Its part specs, by local index.
    #[must_use]
    pub const fn parts(&self) -> &'static [PartSpec] {
        self.parts
    }

    /// Its part at local index `local`: how an app names its parts, as
    /// constants (`const DIAL: Part = GAUGES.at(0);`), so every part comes
    /// from a catalog whose specs passed its checks.
    ///
    /// # Panics
    ///
    /// When the catalog has no part `local` (at compile time in a `const`).
    #[must_use]
    pub const fn at(&self, local: u8) -> Part {
        match self.part(local) {
            Some(part) => part,
            None => panic!("the catalog has no part at that local index"),
        }
    }

    /// Its parts, by local index.
    pub fn iter(&self) -> impl ExactSizeIterator<Item = Part> + 'static {
        self.parts.iter().map(Part::of)
    }

    /// Its part at local index `local`, if it has one.
    #[must_use]
    pub const fn part(&self, local: u8) -> Option<Part> {
        if (local as usize) < self.parts.len() {
            Some(Part::of(&self.parts[local as usize]))
        } else {
            None
        }
    }

    /// The name of its node kind `local`, if it names one.
    #[must_use]
    pub fn kind_name(&self, local: u8) -> Option<&'static str> {
        self.kinds
            .iter()
            .find(|&&(at, _)| at == local)
            .map(|&(_, name)| name)
    }
}

/// Whether every spec of `parts` is part `i` of catalog `id` at index `i`,
/// so a part's local index finds its spec and its rows.
const fn specs_at_their_index(id: CatalogId, parts: &[PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if parts[i].id.get() != PartId::of(id, i as u8).get() {
            return false;
        }
        i += 1;
    }
    true
}

/// Catalog 0's spec `id` names, if `id` is a catalog-0 part.
const fn widget_spec(id: PartId) -> Option<&'static PartSpec> {
    if id.catalog().get() == CatalogId::WIDGETS.get() && (id.local() as usize) < PARTS {
        Some(&WIDGET_PARTS[id.local() as usize])
    } else {
        None
    }
}

/// Whether every ring is a catalog-0 ring part (not a box), and a part
/// owns two chassis rows exactly when it takes a ring.
const fn rings_are_ring_parts(parts: &[PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        let spec = &parts[i];
        match spec.ring {
            Some(ring) => {
                let ring_part = match widget_spec(ring) {
                    Some(ring_part) => ring_part,
                    None => return false,
                };
                if ring_part.shape.is(Shape::Box) || spec.rows != 2 {
                    return false;
                }
            }
            None => {
                if spec.rows != 0 {
                    return false;
                }
            }
        }
        i += 1;
    }
    true
}

/// Whether every fallback is a catalog-0 part, and an earlier one when the
/// part is itself in catalog 0 (so catalog 0 resolves in one pass).
const fn fallbacks_in_catalog_0(id: CatalogId, parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if let Some(fallback) = parts[i].fallback {
            if widget_spec(fallback).is_none() {
                return false;
            }
            if id.get() == CatalogId::WIDGETS.get() && fallback.local() as usize >= i {
                return false;
            }
        }
        i += 1;
    }
    true
}

/// Each spec of `parts` with a fallback, and the fallback's spec.
const fn fallback_pair(
    parts: &'static [PartSpec],
    i: usize,
) -> Option<(&'static PartSpec, &'static PartSpec)> {
    let spec = &parts[i];
    match spec.fallback {
        Some(fallback) => match widget_spec(fallback) {
            Some(target) => Some((spec, target)),
            None => None,
        },
        None => None,
    }
}

/// Whether each part's cap covers its fallback's.
const fn fallback_caps_fit(parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if let Some((spec, target)) = fallback_pair(parts, i)
            && spec.cap < target.cap
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each part falls back to a part of its shape, a positioned part
/// to a positioned one and a plain part to a plain one (a positioned
/// recipe draws seams), and a refusable part to a refusable one.
const fn fallbacks_keep_shape(parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if let Some((spec, target)) = fallback_pair(parts, i)
            && (!spec.shape.is(target.shape)
                || spec.positioned != target.positioned
                || (spec.refusable && !target.refusable))
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each required part's cap covers its stand-in's
/// ([`Part::stand_in`]), which a release build draws where no row exists.
const fn stand_in_caps_fit(parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        let spec = &parts[i];
        let need = match spec.shape {
            Shape::Box => WIDGET_PARTS[local::BASE.local() as usize].cap,
            Shape::Ring => WIDGET_PARTS[local::FOCUS_RING.local() as usize].cap,
            Shape::FlushRing => 0,
        };
        if spec.required() && spec.cap < need {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each part with chassis rows falls back to a part with rows.
const fn fallbacks_keep_rows(parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if let Some((spec, target)) = fallback_pair(parts, i)
            && spec.rows > 0
            && target.rows == 0
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether each part's toned finishes are toned in its fallback.
const fn fallbacks_keep_tones(parts: &'static [PartSpec]) -> bool {
    let mut i = 0;
    while i < parts.len() {
        if let Some((spec, target)) = fallback_pair(parts, i)
            && !spec.toned.within(target.toned)
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether no two kind names share a local number.
const fn kind_names_distinct(kinds: &[(u8, &str)]) -> bool {
    let mut i = 0;
    while i < kinds.len() {
        let mut j = i + 1;
        while j < kinds.len() {
            if kinds[i].0 == kinds[j].0 {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Whether `a` and `b` are the same string, at compile time.
const fn str_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether no two of `colours` share a name.
const fn colour_names_distinct(colours: &[ColourSpec]) -> bool {
    let mut i = 0;
    while i < colours.len() {
        let mut j = i + 1;
        while j < colours.len() {
            if str_eq(colours[i].name(), colours[j].name()) {
                return false;
            }
            j += 1;
        }
        i += 1;
    }
    true
}

/// Whether each mix's `Local` operands name roots of `colours` whose
/// tokens are opaque: no mix of a mix, no self reference, no translucent
/// operand (a token operand's opacity is [`ColourSpec::mixed`]'s check).
const fn mix_operands_are_opaque_roots(colours: &[ColourSpec]) -> bool {
    let mut i = 0;
    while i < colours.len() {
        if let Rule::Mix { of, with, .. } = colours[i].rule()
            && !(local_is_opaque_root(colours, of) && local_is_opaque_root(colours, with))
        {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `r` is a token, or a `Local` naming a root of `colours` whose
/// token is opaque.
const fn local_is_opaque_root(colours: &[ColourSpec], r: Ref) -> bool {
    match r {
        Ref::Token(_) => true,
        Ref::Local(j) => {
            (j as usize) < colours.len()
                && matches!(colours[j as usize].rule(), Rule::Root(token) if token.is_opaque())
        }
    }
}

const _: () = assert!(FINISHES <= 8, "a FinishSet holds one bit per finish");
const _: () = assert!(
    size_of::<Part>() == 2 * size_of::<usize>() && size_of::<Option<Part>>() == size_of::<Part>(),
    "a part is two words: its id and its spec reference (16 bytes on 64-bit targets)"
);

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::{WIDGET_PARTS, WIDGETS, local};
    use crate::feel::{Finish, PARTS, Part};
    use crate::panels;

    /// Every catalog-0 part constant, its name and its local index: a third
    /// list beside `local` and [`WIDGET_PARTS`], so a constant pointing at
    /// another part's spec, or a spec named for another part, fails.
    const NAMED: [(Part, &str, super::PartId); PARTS] = [
        (Part::KEY, "KEY", local::KEY),
        (Part::FOCUS_RING, "FOCUS_RING", local::FOCUS_RING),
        (Part::FIELD_RING, "FIELD_RING", local::FIELD_RING),
        (Part::BASE, "BASE", local::BASE),
        (Part::SUNKEN, "SUNKEN", local::SUNKEN),
        (Part::RAISED, "RAISED", local::RAISED),
        (Part::FLOAT, "FLOAT", local::FLOAT),
        (Part::ROW, "ROW", local::ROW),
        (Part::ROW_MARK, "ROW_MARK", local::ROW_MARK),
        (Part::TABLE_HEAD, "TABLE_HEAD", local::TABLE_HEAD),
        (Part::MICRO_KEY, "MICRO_KEY", local::MICRO_KEY),
        (
            Part::SEGMENT_GROUP_IN_ROW,
            "SEGMENT_GROUP_IN_ROW",
            local::SEGMENT_GROUP_IN_ROW,
        ),
        (Part::SEGMENT_GROUP, "SEGMENT_GROUP", local::SEGMENT_GROUP),
        (Part::GROUP_SEGMENT, "GROUP_SEGMENT", local::GROUP_SEGMENT),
        (Part::SEGMENT_RING, "SEGMENT_RING", local::SEGMENT_RING),
        (Part::HINT, "HINT", local::HINT),
        (Part::STRIP, "STRIP", local::STRIP),
        (Part::STRIP_SEGMENT, "STRIP_SEGMENT", local::STRIP_SEGMENT),
        (Part::STRIP_KEY, "STRIP_KEY", local::STRIP_KEY),
        (Part::CHIP, "CHIP", local::CHIP),
        (Part::LED, "LED", local::LED),
        (Part::READOUT, "READOUT", local::READOUT),
        (Part::TRACK, "TRACK", local::TRACK),
        (Part::FILL, "FILL", local::FILL),
        (Part::THUMB, "THUMB", local::THUMB),
        (Part::CHECK, "CHECK", local::CHECK),
        (Part::RADIO, "RADIO", local::RADIO),
        (Part::MENU_ITEM, "MENU_ITEM", local::MENU_ITEM),
        (Part::POPOVER, "POPOVER", local::POPOVER),
        (Part::TOOLTIP, "TOOLTIP", local::TOOLTIP),
        (Part::NOTICE, "NOTICE", local::NOTICE),
        (Part::SKELETON, "SKELETON", local::SKELETON),
    ];

    #[test]
    fn each_constant_points_at_its_own_spec() {
        let mut seen = [false; PARTS];
        for (part, name, id) in NAMED {
            let i = usize::from(id.local());
            assert_eq!(part.spec().name, name, "{name}'s spec");
            assert_eq!(part.id(), id, "{name}'s id");
            assert!(
                std::ptr::eq(part.spec(), &raw const WIDGET_PARTS[i]),
                "{name} reads WIDGET_PARTS[{i}]"
            );
            assert!(!seen[i], "{name} is listed once");
            seen[i] = true;
        }
        assert_eq!(Part::ALL.len(), PARTS);
        for (i, part) in Part::ALL.iter().enumerate() {
            assert!(std::ptr::eq(part.spec(), &raw const WIDGET_PARTS[i]));
        }
        assert_eq!(WIDGETS.parts().len(), PARTS);
    }

    /// `Part::ALL` is a reference to one static, so a use copies one
    /// pointer, not the table.
    #[test]
    fn part_all_is_one_static() {
        let all: &'static [Part; PARTS] = Part::ALL;
        assert!(std::ptr::eq(all, &raw const crate::feel::ALL_PARTS));
    }

    /// The panels catalog's four constants point at its own specs, in
    /// its own catalog.
    #[test]
    fn panels_constants_point_at_their_specs() {
        let named = [
            (panels::HALF_ROW, "HALF_ROW"),
            (panels::CENTER_CELL, "CENTER_CELL"),
            (panels::ACTION_BAY, "ACTION_BAY"),
            (panels::ACTION_PAD, "ACTION_PAD"),
        ];
        assert_eq!(panels::CATALOG.parts().len(), named.len());
        for (i, (part, name)) in named.into_iter().enumerate() {
            assert_eq!(part.spec().name, name);
            assert_eq!(part.id().catalog(), panels::CATALOG.id());
            assert_eq!(usize::from(part.id().local()), i);
            assert!(std::ptr::eq(
                part.spec(),
                &raw const panels::CATALOG.parts()[i]
            ));
        }
    }

    /// Each part's facts, read from the specs and pinned here, so a changed
    /// fact is a reviewed edit of this list. MICRO_KEY's and STRIP_KEY's
    /// caps rose from 4 to 5 so they fall back to KEY. The ten after
    /// READOUT are the generic set (1.2 A4).
    const FACTS: &str = "\
KEY: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {Primary, Positive, Negative}, fallback None
FOCUS_RING: cap 1, rows 0, ring None, Ring, positioned false, refusable false, toned {}, fallback None
FIELD_RING: cap 1, rows 0, ring None, Ring, positioned false, refusable false, toned {}, fallback None
BASE: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback None
SUNKEN: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback None
RAISED: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback None
FLOAT: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback None
ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback None
ROW_MARK: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Warning}, fallback None
TABLE_HEAD: cap 1, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(BASE)
MICRO_KEY: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {}, fallback Some(KEY)
SEGMENT_GROUP_IN_ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
SEGMENT_GROUP: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
GROUP_SEGMENT: cap 4, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable false, toned {Positive, Negative, Warning}, fallback None
SEGMENT_RING: cap 1, rows 0, ring None, FlushRing, positioned false, refusable false, toned {}, fallback None
HINT: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
STRIP: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
STRIP_SEGMENT: cap 4, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable false, toned {Positive, Negative, Warning}, fallback None
STRIP_KEY: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {}, fallback Some(KEY)
CHIP: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}, fallback None
LED: cap 2, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}, fallback None
READOUT: cap 5, rows 0, ring None, Box, positioned false, refusable true, toned {Positive, Negative}, fallback None
TRACK: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
FILL: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}, fallback Some(CHIP)
THUMB: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {}, fallback Some(KEY)
CHECK: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {Primary}, fallback Some(KEY)
RADIO: cap 5, rows 2, ring Some(FOCUS_RING), Box, positioned false, refusable false, toned {Primary}, fallback Some(KEY)
MENU_ITEM: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(ROW)
POPOVER: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(FLOAT)
TOOLTIP: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(FLOAT)
NOTICE: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {Primary, Positive, Negative, Warning}, fallback Some(CHIP)
SKELETON: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
HALF_ROW: cap 5, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(ROW)
CENTER_CELL: cap 3, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(SUNKEN)
ACTION_BAY: cap 4, rows 0, ring None, Box, positioned false, refusable false, toned {}, fallback Some(RAISED)
ACTION_PAD: cap 5, rows 2, ring Some(SEGMENT_RING), Box, positioned true, refusable true, toned {Positive, Negative, Warning}, fallback None
";

    #[test]
    fn facts_are_pinned() {
        let mut out = String::new();
        let parts = Part::ALL
            .iter()
            .copied()
            .chain(panels::CATALOG.parts().iter().map(Part::of));
        for part in parts {
            let spec = part.spec();
            writeln!(
                out,
                "{part:?}: cap {}, rows {}, ring {:?}, {:?}, positioned {}, refusable {}, toned {:?}, fallback {:?}",
                part.cap(),
                spec.rows,
                part.ring(),
                part.shape(),
                part.positioned(),
                part.refusable(),
                spec.toned,
                part.fallback(),
            )
            .expect("a String takes every write");
            for finish in Finish::ALL {
                assert_eq!(part.toned(finish), spec.toned.contains(finish));
            }
            assert_eq!(part.required(), part.fallback().is_none());
        }
        assert_eq!(out, FACTS);
    }
}
