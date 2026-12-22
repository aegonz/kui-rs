//! The feel: what a control's chassis is made of, as data.
//!
//! A [`Feel`] holds a [`Recipe`] for each [`Part`] and [`Finish`]: its
//! radius, its border, a [`StateLook`] for each [`State`] (the layers it
//! draws, its border and ink colours), its [`Layout`], its [`Press`] and
//! its [`Transition`]s. Colours are [`Token`]s and lengths are points, so
//! a feel names no colour and assumes no scale or refresh rate. Widgets
//! draw through [`paint_part`], which walks the layers over kui-core's
//! paint verbs; no widget builds a record.
//!
//! **Fidelity.** [`paint_part`] draws every layer: outer shadows, the
//! face with its gradient, inner shadows (catch-lines are sigma-0 inner
//! shadows; two in a row that mirror each other draw as one record),
//! borders and the focus ring. Motion's switch lives here ([`fidelity`]);
//! the press's scale rides the chassis row's affine, never a re-record.
//!
//! **Record-ready.** A recipe's numbers are packed as its records store
//! them when the recipe is built: its radii ([`Corners`]), each shadow's
//! offset, sigma and spread ([`Shade`]) and each gradient's angle
//! ([`GradientAngle`]). A `static` recipe is built at compile time, so
//! paint converts nothing: it moves the rects and resolves the colours.
//! Two cases still pack at paint: the radii of an inner shadow inside a
//! drawn border (shrunk by the border's width, a separate field a derived
//! recipe may change on its own) and a focus ring's grown radii. The first
//! is not rare: `kui-theme-rubber`'s Primary dome, SUNKEN, RAISED and FLOAT
//! all draw a border with inner shadows, so each of their inner shadows
//! packs its radii at paint. Only its borderless Neutral key packs none.
//!
//! **Reserves.** Each part has a compile-time cap ([`Part::cap`]): the
//! most records any state of any feel draws for it. A widget reserves its
//! parts' caps at mount, so a state, finish or feel change never grows a
//! buffer, and [`Feel::fits`] refuses a feel over a cap. Named feels live in
//! separate theme crates (such as `kui-theme-rubber` and `kui-theme-trough`)
//! built on [`Feel::new`].

use std::fmt;
use std::hash::{Hash, Hasher};

pub use kui_core::layout::{Axis, EdgeInsets, Size};
use kui_core::node::{RecordReserve, SegmentSpec};
use kui_core::paint::{Border, Shadow};
pub use kui_core::paint::{CornerRadii, GradientAngle, QuadRadii, ShadowShape};
use kui_core::phase::PaintCx;
use kui_records::{KindId, PropId};

use crate::catalog::{Catalog, PartId, PartSpec, Shape, WIDGET_PARTS};
use crate::fx::EffectSet;
use crate::icon::GlyphRoles;
use crate::look::Look;
use crate::theme::Token;

/// A piece of a control or surface a feel gives a recipe for: a handle to
/// its [`PartSpec`], the static facts every method here reads.
///
/// Parts compare and hash by [`PartId`]. Catalog 0's parts are the
/// constants here ([`crate::catalog::WIDGET_PARTS`]); other catalogs'
/// are their own constants, such as the panels catalog's in
/// [`crate::panels`].
///
/// A part constant is not a pattern: compare with `==` ([`Self::is`] in
/// `const` code), or read a fact from the spec ([`Self::shape`],
/// [`Self::ring`]).
#[derive(Clone, Copy)]
pub struct Part {
    id: PartId,
    spec: &'static PartSpec,
}

impl PartialEq for Part {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for Part {}

impl Hash for Part {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.id.hash(state);
    }
}

impl fmt::Debug for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.spec.name)
    }
}

/// How many catalog-0 parts there are.
pub const PARTS: usize = crate::catalog::local::COUNT;

/// Catalog 0's parts in local-index order, at one address.
pub(crate) static ALL_PARTS: [Part; PARTS] = {
    let mut out = [Part::KEY; PARTS];
    let mut i = 0;
    while i < PARTS {
        out[i] = Part::of(&WIDGET_PARTS[i]);
        i += 1;
    }
    out
};

impl Part {
    /// Every catalog-0 part, in local-index order: a reference to one
    /// static, so a use copies no array.
    pub const ALL: &'static [Self; PARTS] = &ALL_PARTS;

    /// The part whose spec is `spec`, in any catalog. Apps take their
    /// parts from their catalog ([`crate::Catalog::at`]), so every part
    /// comes from a spec list that passed the catalog's checks.
    #[must_use]
    pub(crate) const fn of(spec: &'static PartSpec) -> Self {
        Self { id: spec.id, spec }
    }

    /// Catalog 0's part at local index `local`.
    pub(crate) const fn widget(local: u8) -> Self {
        Self::of(&WIDGET_PARTS[local as usize])
    }

    /// The part's id.
    #[must_use]
    pub const fn id(self) -> PartId {
        self.id
    }

    /// The part's static facts.
    #[must_use]
    pub const fn spec(self) -> &'static PartSpec {
        self.spec
    }

    /// Whether the part is a catalog-0 part, whose rows the feel holds by
    /// local index.
    const fn in_widgets(self) -> bool {
        self.id.catalog().get() == 0
    }

    /// Whether `self` and `other` are the same part (`==` for const code).
    #[must_use]
    pub const fn is(self, other: Self) -> bool {
        self.id.get() == other.id.get()
    }

    /// The most records a recipe of this part may draw in one state: the
    /// largest list any state of any feel may draw. A widget reserves it at
    /// mount; [`Feel::fits`] refuses a feel over it.
    #[must_use]
    pub const fn cap(self) -> u32 {
        self.spec.cap as u32
    }

    /// The focus-ring part drawn for a standalone interactive node of this
    /// part, or `None` when the part takes no focus ring.
    ///
    /// Every place that resolves a focus ring asks `part.ring()`: `KEY`,
    /// `MICRO_KEY` and `STRIP_KEY` take [`Self::FOCUS_RING`], while
    /// `GROUP_SEGMENT`, `STRIP_SEGMENT` and the action pad take
    /// [`Self::SEGMENT_RING`].
    #[must_use]
    pub const fn ring(self) -> Option<Self> {
        match self.spec.ring {
            // A catalog-0 ring part (checked by `Catalog::new`).
            Some(ring) => Some(Self::widget(ring.local())),
            None => None,
        }
    }

    /// The catalog-0 part whose row this part draws when a feel gives it
    /// none, in the same finish (its recipes, never its effects, and this
    /// part's own room); `None` for a required part.
    #[must_use]
    pub const fn fallback(self) -> Option<Self> {
        match self.spec.fallback {
            // A catalog-0 part (checked by `Catalog::new`).
            Some(fallback) => Some(Self::widget(fallback.local())),
            None => None,
        }
    }

    /// Whether every feel must give this part a row: it has no fallback.
    #[must_use]
    pub const fn required(self) -> bool {
        self.spec.required()
    }

    /// The part's own room, which sizes it when its row is lent.
    #[must_use]
    pub const fn room(self) -> &'static Layout {
        self.spec.room
    }

    /// What draws for this part where no row can exist (an unregistered
    /// catalog in a release build, or a sealed feel that does not style a
    /// required part): its fallback, or else the kernel part of its shape,
    /// [`Self::BASE`] for a box and [`Self::FOCUS_RING`] for a ring.
    /// `None` for a required flush ring, which draws nothing.
    #[must_use]
    pub const fn stand_in(self) -> Option<Self> {
        match self.fallback() {
            Some(fallback) => Some(fallback),
            None => match self.spec.shape {
                Shape::Box => Some(Self::BASE),
                Shape::Ring => Some(Self::FOCUS_RING),
                Shape::FlushRing => None,
            },
        }
    }

    /// What this part's recipes draw: a box, a ring, or a flush ring.
    #[must_use]
    pub const fn shape(self) -> Shape {
        self.spec.shape
    }

    /// Whether this part participates in a contiguous positioned run
    /// ([`PartDraw::run`], [`Layer::Seam`], non-zero [`Recipe::seam_w`]).
    #[must_use]
    pub const fn positioned(self) -> bool {
        self.spec.positioned
    }

    /// Whether [`Feel::fits`] requires [`State::Refused`] to differ from
    /// every other state in drawn layers or border in every finish.
    #[must_use]
    pub const fn refusable(self) -> bool {
        self.spec.refusable
    }

    /// Whether `finish` is a toned (non-neutral) column with its own recipe
    /// in the shipped feels (describing the oracle set; not a [`Feel::fits`]
    /// rule). Every other column aliases [`Finish::Neutral`].
    #[must_use]
    pub const fn toned(self, finish: Finish) -> bool {
        self.spec.toned.contains(finish)
    }

    /// Mount facts for a node whose chassis draws this part: its record
    /// reserve, owned row count, and segment settings.
    ///
    /// Interactive parts (those with [`Self::ring`] `Some`) include their
    /// ring's cap in their base reserve, mount as segment roots
    /// (`segment.root = true`), and own 2 chassis rows (`row(0)` affine for
    /// `press.scale` / release return, `row(1)` opacity for destination-state
    /// `Fade` transitions and the label ink's cross-fade). The facts are the
    /// part's own, whatever row it draws: a part with no rows draws a lent
    /// recipe with no motion.
    #[must_use]
    pub const fn chassis(self) -> ChassisSpec {
        let (quads, root) = match self.ring() {
            Some(ring) => (self.cap() + ring.cap(), true),
            None => (self.cap(), false),
        };
        ChassisSpec {
            quads,
            reserve: RecordReserve::NONE.records(KindId::Quad, quads),
            rows: self.spec.rows,
            segment: SegmentSpec {
                overlay: false,
                root,
            },
        }
    }
}

/// Mount facts a [`Part`] owns: its record reserve, owned row count, and
/// segment settings.
///
/// Widgets build their [`MountSpec`](kui_core::node::MountSpec) from
/// [`Part::chassis`] instead of hard-coding reserve caps, row counts, or
/// segment flags per widget, so turning on chassis motion changes one table
/// here instead of every control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChassisSpec {
    /// Base quad count reserved for this part's chassis (plus [`Part::ring`]
    /// for interactive parts).
    pub quads: u32,
    /// Base record reserve for this part's chassis (one quad run of [`Self::quads`]).
    pub reserve: RecordReserve,
    /// Number of owned rows reserved for the chassis itself (`2` for
    /// interactive parts, `0` otherwise).
    pub rows: u8,
    /// Segment placement (`overlay` / `root`) for the chassis node.
    pub segment: SegmentSpec,
}

impl ChassisSpec {
    /// This chassis's base quad reserve plus `extra` additional quads folded
    /// into a single contiguous quad run.
    #[must_use]
    pub const fn with_extra_quads(self, extra: u32) -> RecordReserve {
        RecordReserve::NONE.records(KindId::Quad, self.quads + extra)
    }
}

/// A recipe's finish: the colour family or role a control takes within a feel.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Finish {
    /// The neutral material finish of the feel (or tint mark on [`Part::ROW_MARK`]).
    #[default]
    Neutral,
    /// Role finish: the solid accent dome on a [`Part::KEY`] (a form's submit),
    /// or the pivot edge on [`Part::ROW_MARK`].
    Primary,
    /// The tinted positive finish (accept, confirm, add).
    Positive,
    /// The tinted negative finish (deny, remove, guarded destructive).
    Negative,
    /// The tinted warning finish (caution chips, pads, segments, or a stale
    /// row's leading edge on [`Part::ROW_MARK`]).
    ///
    /// Parts without a toned warning face (including [`Part::KEY`]) alias
    /// [`Self::Neutral`] by design.
    Warning,
}

/// How many finishes there are.
pub const FINISHES: usize = 5;

impl Finish {
    /// Every finish, in order.
    pub const ALL: [Self; FINISHES] = [
        Self::Neutral,
        Self::Primary,
        Self::Positive,
        Self::Negative,
        Self::Warning,
    ];
}

/// A control's state, as a recipe draws it. Focus is not one: the focus
/// ring is a part of its own, drawn over any state.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum State {
    /// At rest.
    #[default]
    Idle,
    /// The pointer is over it.
    Hover,
    /// Held down: depth only, the ink unchanged.
    Pressed,
    /// Latched or staged: the pressed look with the accent ink. It
    /// outranks hover.
    Selected,
    /// Not enabled: a recessed interlock.
    Disabled,
    /// The disabled look on a control that still takes the click (an action
    /// pad that flashes its readout).
    Blocked,
    /// A refusal state on refusable parts
    /// ([`panels::ACTION_PAD`](crate::panels::ACTION_PAD),
    /// [`Part::READOUT`]): guaranteed distinct from every other state in drawn
    /// layers or border in every finish ([`Feel::fits`]).
    Refused,
}

/// How many states there are.
pub const STATES: usize = 7;

impl State {
    /// Every state, in order.
    pub const ALL: [Self; STATES] = [
        Self::Idle,
        Self::Hover,
        Self::Pressed,
        Self::Selected,
        Self::Disabled,
        Self::Blocked,
        Self::Refused,
    ];
}

const _: () = {
    let mut i = 0;
    while i < PARTS {
        assert!(
            Part::ALL[i].id().local() as usize == i,
            "Part::ALL is in local-index order"
        );
        i += 1;
    }
    let mut i = 0;
    while i < FINISHES {
        assert!(Finish::ALL[i] as usize == i, "Finish::ALL is in enum order");
        i += 1;
    }
    let mut i = 0;
    while i < STATES {
        assert!(State::ALL[i] as usize == i, "State::ALL is in enum order");
        i += 1;
    }
};

/// A positioned item's place in a contiguous run along an [`Axis`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Position {
    /// Standalone item: keeps all four corners and draws no trailing seam.
    #[default]
    Only,
    /// First item in the run: keeps leading corners and draws its trailing seam.
    First,
    /// Interior item in the run: zeroes all corners and draws its trailing seam.
    Middle,
    /// Last item in the run: keeps trailing corners and draws no trailing seam.
    Last,
}

/// A shadow, as a recipe gives it.
///
/// An offset, a blur (half the CSS blur radius) and a spread (negative: it
/// shrinks) in points, and its colour. Its geometry is packed as the
/// record stores it when it is built ([`ShadowShape`]), so a `const` shade
/// costs paint nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shade {
    shape: ShadowShape,
    token: Token,
}

impl Shade {
    /// A shadow offset by (`dx`, `dy`) with blur `sigma`.
    #[must_use]
    pub const fn new(dx: f32, dy: f32, sigma: f32, token: Token) -> Self {
        Self {
            shape: ShadowShape::new([dx, dy], sigma, 0.0),
            token,
        }
    }

    /// This shadow with spread `spread`.
    #[must_use]
    pub const fn spread(self, spread: f32) -> Self {
        let shape = &self.shape;
        Self {
            shape: ShadowShape::new(shape.offset(), shape.sigma(), spread),
            token: self.token,
        }
    }

    /// Its offset, blur and spread, packed.
    #[must_use]
    pub const fn shape(&self) -> ShadowShape {
        self.shape
    }

    /// Its colour.
    #[must_use]
    pub const fn token(&self) -> Token {
        self.token
    }

    /// Whether `other` is this shadow mirrored, to the record's bits: the
    /// same sigma and spread at the negated offset. Two inner shadows that
    /// are, one after the other, draw as one mirrored-pair record.
    #[must_use]
    pub const fn mirrors(&self, other: &Self) -> bool {
        self.shape.mirrors(&other.shape)
    }

    fn shadow(self, look: Look) -> Shadow {
        Shadow {
            paint: look.paint(self.token),
            shape: self.shape,
        }
    }
}

/// A recipe's corner radii in points, with their packed words.
///
/// The words are as its quad records store them ([`QuadRadii`]), built
/// with the radii, by a `const` for a static recipe, so paint packs
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Corners {
    radii: CornerRadii,
    packed: QuadRadii,
}

impl Corners {
    /// Square corners.
    pub const ZERO: Self = Self::new(CornerRadii::ZERO);

    /// One radius at every corner.
    #[must_use]
    pub const fn all(radius: f32) -> Self {
        Self::new(CornerRadii::all(radius))
    }

    /// `radii`, with their packed words.
    #[must_use]
    pub const fn new(radii: CornerRadii) -> Self {
        Self {
            radii,
            packed: QuadRadii::from_corners(radii),
        }
    }

    /// The radii, in points.
    #[must_use]
    pub const fn radii(&self) -> CornerRadii {
        self.radii
    }

    /// The radii as a quad record stores them.
    #[must_use]
    pub const fn packed(&self) -> QuadRadii {
        self.packed
    }

    /// Mask these corners for position `at` along `axis`, zeroing both the
    /// `f32` radii and the packed [`QuadRadii`] words without repacking.
    ///
    /// - In a [`Axis::Row`]: `First` keeps top-left and bottom-left; `Last`
    ///   keeps top-right and bottom-right.
    /// - In a [`Axis::Column`]: `First` keeps top-left and top-right; `Last`
    ///   keeps bottom-right and bottom-left.
    /// - `Middle` keeps none; `Only` keeps all four.
    #[must_use]
    pub const fn run(self, at: Position, axis: Axis) -> Self {
        let (tl, tr, br, bl) = match (at, axis) {
            (Position::Only, _) => (true, true, true, true),
            (Position::First, Axis::Row) => (true, false, false, true),
            (Position::Last, Axis::Row) => (false, true, true, false),
            (Position::First, Axis::Column) => (true, true, false, false),
            (Position::Last, Axis::Column) => (false, false, true, true),
            (Position::Middle, _) => (false, false, false, false),
        };
        let r = self.radii;
        Self {
            radii: CornerRadii {
                top_left: if tl { r.top_left } else { 0.0 },
                top_right: if tr { r.top_right } else { 0.0 },
                bottom_right: if br { r.bottom_right } else { 0.0 },
                bottom_left: if bl { r.bottom_left } else { 0.0 },
            },
            packed: self.packed.keep(tl, tr, br, bl),
        }
    }
}

/// A face's fill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    /// One colour.
    Flat(Token),
    /// A linear gradient at `angle` (CSS's: 180 degrees is top to
    /// bottom), from `from` to `to`, mixed in linear light (CSS mixes the
    /// sRGB-encoded values, so a mid-gradient colour can differ slightly).
    /// Two stops: the end colour rides the record's `aux` word.
    Gradient {
        /// Its angle, encoded once ([`GradientAngle::deg`] takes CSS
        /// degrees).
        angle: GradientAngle,
        /// Its first stop.
        from: Token,
        /// Its last stop.
        to: Token,
    },
}

/// One thing a state draws, in paint order.
#[non_exhaustive]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Layer {
    /// A shadow cast outside the face.
    Outer(Shade),
    /// The face: the part's whole box, its border inside its edge.
    Face(Fill),
    /// A shadow cast inside the face's border (CSS's inset shadow, drawn
    /// in the padding box). A catch-line is one with sigma 0.
    Inner(Shade),
    /// A ring `width` wide whose outer edge is `grow` outside the part's
    /// box (0: flush inside it), its rounded corners grown by as much
    /// (square ones stay square): a focus ring's one layer.
    Ring {
        /// From the part's edge to the ring's outer edge.
        grow: f32,
        /// Its width, inward from its outer edge.
        width: f32,
        /// Its colour.
        token: Token,
    },
    /// The trailing seam: one snapped, square quad `seam_w` wide inside the
    /// box, at [`Position::First`] and [`Position::Middle`] only.
    Seam {
        /// Its colour.
        token: Token,
    },
}

/// What a recipe draws in one state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StateLook {
    /// The border's colour: [`Token::Clear`] for none (a transparent border
    /// preserves inset geometry without stroking a rim).
    pub border: Token,
    /// The label's and the glyphs' colour.
    pub ink: Token,
    /// The layers, in paint order: outer shadows before the face, inner
    /// shadows after it.
    pub layers: &'static [Layer],
}

/// A part's room: what a widget pads its content by, and its least size.
/// A part's finishes share one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Layout {
    /// Between the part's edge and its content.
    pub insets: EdgeInsets,
    /// Its least size.
    pub min: Size,
}

impl Layout {
    /// Zero insets and zero minimum size, for rings and edge-to-edge surfaces.
    pub const NONE: Self = Self {
        insets: EdgeInsets::ZERO,
        min: Size::ZERO,
    };
}

/// Scrollbar track and thumb geometry provided by a [`Feel`], in logical
/// points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScrollMetrics {
    /// Track and thumb thickness across the scroll axis.
    pub thickness: f32,
    /// Margin from the scroll port's edges to the track strip.
    pub inset: f32,
    /// Shortest thumb length along the scroll axis so long content stays
    /// visible.
    pub min_thumb: f32,
}

/// How a feel's scroll bars answer the pointer ([`Feel::with_bar_looks`]).
///
/// At rest a bar draws [`Token::ScrollTrack`] and [`Token::ScrollThumb`], as
/// thick as [`ScrollMetrics::thickness`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarLooks {
    /// The pointer is over the bar's strip.
    pub hover: BarLook,
    /// A press on it is held, wherever the pointer goes.
    pub pressed: BarLook,
}

impl BarLooks {
    /// A feel's until it gives its own: the thumb lights and grows by a
    /// point under the pointer, and is in the quiet text's ink while held.
    pub const DEFAULT: Self = Self {
        hover: BarLook {
            track: Token::ScrollTrack,
            thumb: Token::ScrollThumbHover,
            grow: 1.0,
        },
        pressed: BarLook {
            track: Token::ScrollTrack,
            thumb: Token::Muted,
            grow: 1.0,
        },
    };
}

/// One look of a scroll bar.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarLook {
    /// The track's colour.
    pub track: Token,
    /// The thumb's colour.
    pub thumb: Token,
    /// How much thicker than at rest the track and the thumb are drawn, in
    /// points: toward the port's edge, into the bar's margin
    /// ([`ScrollMetrics::inset`]), and no further. The strip that takes the
    /// pointer is the same in every look, so it never moves under it.
    pub grow: f32,
}

/// How a feel's pop-ups open, close and keep off the window's edge.
///
/// Pop-ups are menus, pop-up lists, popovers, tooltips, sheets and toasts.
/// The pop-up layer reads these metrics ([`crate::Look::popup_metrics`]);
/// the body's look is the [`Part::POPOVER`] row, and these are not
/// per-state recipe motions: a pop-up's enter and exit are
/// [`PopupMotion`]s.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PopupMetrics {
    /// How a pop-up comes in. A menu, list or tooltip is opaque in its
    /// first frame: their presets drop this motion's fade, so theirs is at
    /// most a small scale and slide.
    pub enter: PopupMotion,
    /// How a pop-up goes out once dismissed.
    pub exit: PopupMotion,
    /// The least distance from a pop-up's body to the window's edge, in
    /// points: the theme's own figure. A deep shadow's faint tail may be
    /// cut at the window's edge, as any pop-up drawn inside a window has
    /// it; [`Feel::popup_shadow_reach`] gives how far the shadows reach,
    /// for a bound rather than for placing.
    pub margin: f32,
    /// How much a modal pop-up dims what is under it: `0.0` (none) to
    /// `1.0` (black).
    pub dim: f32,
}

impl PopupMetrics {
    /// No motion, no margin and no dim: a feel's pop-up metrics until
    /// [`Feel::popup`] gives it others.
    pub const NONE: Self = Self {
        enter: PopupMotion::NONE,
        exit: PopupMotion::NONE,
        margin: 0.0,
        dim: 0.0,
    };
}

/// One pop-up motion, its enter or its exit: kui-core's
/// [`kui_core::overlay::Motion`], a small scale, a short slide and a fade,
/// eased together, which the core draws on the pop-up's placement row.
/// A feel's metrics map straight through to a pop-up's spec; the core
/// holds a motion to its bounds and to the motion mode.
pub use kui_core::overlay::Motion as PopupMotion;

/// What a press does to the chassis, through its row's affine: never a
/// re-record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Press {
    /// Its scale about the centre.
    pub scale: f32,
    /// Its move down, in points.
    pub dy: f32,
}

impl Press {
    /// No press motion.
    pub const NONE: Self = Self {
        scale: 1.0,
        dy: 0.0,
    };
}

/// Maximum duration (in milliseconds) allowed for any one-shot [`Transition`]
/// in a [`Feel`]: enforced at compile time by [`Feel::fits`] so no theme can
/// ship an unbounded loop disguised as a transition.
pub const MOTION_MS: u16 = 600;

/// A transition's easing, converted into [`kui_core::anim::Curve`] via
/// [`Self::to_core`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    /// Constant speed (`f(t) = t`).
    Linear,
    /// CSS's `ease` (`cubic-bezier(0.25, 0.1, 0.25, 1.0)`).
    Ease,
    /// Decelerating ease-out (`cubic-bezier(0.0, 0.0, 0.58, 1.0)`).
    EaseOut,
    /// Symmetric ease-in-out (`cubic-bezier(0.42, 0.0, 0.58, 1.0)`).
    EaseInOut,
    /// A cubic Bézier, as CSS's `cubic-bezier(x1, y1, x2, y2)`.
    Bezier([f32; 4]),
    /// Instant jump (`0.0` at `t <= 0.0`, `1.0` for `t > 0.0`).
    Snap,
}

impl Curve {
    /// Convert into `kui_core::anim::Curve`.
    #[must_use]
    pub const fn to_core(self) -> kui_core::anim::Curve {
        match self {
            Self::Linear => kui_core::anim::Curve::Linear,
            Self::Ease => kui_core::anim::Curve::EASE,
            Self::EaseOut => kui_core::anim::Curve::EaseOut,
            Self::EaseInOut => kui_core::anim::Curve::EaseInOut,
            Self::Bezier(pts) => kui_core::anim::Curve::CubicBezier(pts),
            Self::Snap => kui_core::anim::Curve::Snap,
        }
    }
}

impl From<Curve> for kui_core::anim::Curve {
    fn from(curve: Curve) -> Self {
        curve.to_core()
    }
}

/// What a transition changes. None sweeps geometry, so a record's
/// footprint stays fixed: a fade keeps it, and a scale rides the row's
/// affine.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Sweep {
    /// Nothing eases: the records flip in the change's frame.
    Flip,
    /// The layers whose bits are set fade their alpha.
    Fade(u8),
    /// The row's scale eases back from the press.
    Scale,
    /// The label's ink cross-fades: the old ink stays under while the new
    /// one fades in. Only [`Motion::Ink`] eases the ink; on any other
    /// motion this sweep eases nothing (the ink flips).
    Ink,
}

/// One change's motion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    /// How long it takes.
    pub ms: u16,
    /// Its easing.
    pub curve: Curve,
    /// What it changes.
    pub sweep: Sweep,
}

impl Transition {
    /// No motion: the change shows in its frame.
    pub const INSTANT: Self = Self {
        ms: 0,
        curve: Curve::Linear,
        sweep: Sweep::Flip,
    };
}

/// The changes a recipe gives a motion for, indexing
/// [`Recipe::motion`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Motion {
    /// Pressing in.
    PressIn,
    /// Letting go.
    Release,
    /// The pointer coming over or leaving.
    Hover,
    /// The ink changing: the label ink's one owner. With
    /// [`Sweep::Ink`] and a duration, a hover's or a release's ink change
    /// cross-fades; a press-in's or a select's flips in its own frame.
    Ink,
    /// Becoming selected or not.
    Select,
}

/// How many motions a recipe gives.
pub const MOTIONS: usize = 5;

/// A part's recipe in one finish: everything its widget draws it with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Recipe {
    /// Its corners.
    pub radius: Corners,
    /// Its border's width, the same in every state, so a state change
    /// moves no footprint. An inner shadow's rect is the face shrunk by
    /// it.
    pub border_w: f32,
    /// The trailing seam's width in points (`0.0` = none; non-zero only on
    /// positioned parts).
    pub seam_w: f32,
    /// What each state draws, by [`State`].
    pub states: [StateLook; STATES],
    /// The room of the part whose row this recipe is, shared by its
    /// finishes. A lent recipe is its fallback's and a stand-in recipe its
    /// stand-in's, so each carries another part's room: a body that draws
    /// a part with a fallback, or a part outside catalog 0, reads the
    /// part's room from the look ([`Look::layout`](crate::Look::layout),
    /// [`Feel::layout`]) in every lane, never from this field. A required
    /// catalog-0 part's recipe is always its own row's, whose room this is.
    pub layout: &'static Layout,
    /// What a press does.
    pub press: Press,
    /// Its motions, by [`Motion`]. None is played yet.
    pub motion: [Transition; MOTIONS],
}

impl Recipe {
    /// A static-appearance recipe sharing one [`StateLook`] across every
    /// state, with no press motion and instant transitions.
    #[must_use]
    pub const fn uniform(
        radius: CornerRadii,
        border_w: f32,
        look: StateLook,
        layout: &'static Layout,
    ) -> Self {
        Self {
            radius: Corners::new(radius),
            border_w,
            seam_w: 0.0,
            states: [look; STATES],
            layout,
            press: Press::NONE,
            motion: [Transition::INSTANT; MOTIONS],
        }
    }

    /// A focus-ring recipe drawing `layers` outside its control with zero
    /// radius, border, layout room, and motion.
    #[must_use]
    pub const fn ring(layers: &'static [Layer]) -> Self {
        Self::uniform(
            CornerRadii::ZERO,
            0.0,
            StateLook {
                border: Token::Clear,
                ink: Token::Accent,
                layers,
            },
            &Layout::NONE,
        )
    }

    /// A flat surface recipe (such as a deck) drawing `layers` with `ink`,
    /// zero radius/border, and [`Layout::NONE`].
    #[must_use]
    pub const fn flat(layers: &'static [Layer], ink: Token) -> Self {
        Self::uniform(
            CornerRadii::ZERO,
            0.0,
            StateLook {
                border: Token::Clear,
                ink,
                layers,
            },
            &Layout::NONE,
        )
    }

    /// What state `state` draws.
    #[must_use]
    pub const fn look(&self, state: State) -> &StateLook {
        &self.states[state as usize]
    }

    /// The most layers any of its states draws.
    #[must_use]
    pub const fn most_layers(&self) -> usize {
        let mut most = 0;
        let mut i = 0;
        while i < STATES {
            let n = self.states[i].layers.len();
            if n > most {
                most = n;
            }
            i += 1;
        }
        most
    }
}

/// One part's row in a feel: its recipe and its cue effect set in each
/// finish, by [`Finish`].
#[derive(Debug, Clone, Copy)]
pub struct PartRow {
    /// Its recipes, by finish.
    pub recipes: [&'static Recipe; FINISHES],
    /// Its cue and ambient effect sets, by finish.
    pub fx: [&'static EffectSet; FINISHES],
}

impl PartRow {
    /// The row of `recipes`, with no effects.
    #[must_use]
    pub const fn of(recipes: [&'static Recipe; FINISHES]) -> Self {
        Self {
            recipes,
            fx: [&EffectSet::NONE; FINISHES],
        }
    }

    /// The row of `recipe` in every finish, with no effects.
    #[must_use]
    pub const fn all(recipe: &'static Recipe) -> Self {
        Self::of([recipe; FINISHES])
    }

    /// This row with effect sets `fx`, by finish.
    #[must_use]
    pub const fn with_fx(self, fx: [&'static EffectSet; FINISHES]) -> Self {
        Self { fx, ..self }
    }
}

/// The seven kernel rows every feel gives, by type: [`Feel::new`] takes
/// them, so a feel without a kernel part does not compile.
#[derive(Debug, Clone, Copy)]
pub struct Kernel {
    /// [`Part::KEY`]'s row.
    pub key: PartRow,
    /// [`Part::FOCUS_RING`]'s row.
    pub focus_ring: PartRow,
    /// [`Part::FIELD_RING`]'s row.
    pub field_ring: PartRow,
    /// [`Part::BASE`]'s row.
    pub base: PartRow,
    /// [`Part::SUNKEN`]'s row.
    pub sunken: PartRow,
    /// [`Part::RAISED`]'s row.
    pub raised: PartRow,
    /// [`Part::FLOAT`]'s row.
    pub float: PartRow,
}

/// A feel's look for another catalog's parts.
///
/// It holds the catalog, and a row for each of its parts by local index
/// (`None`, or a list shorter than the catalog's, lends the fallback's
/// row). A theme crate keeps one per catalog it styles and adds it with
/// [`Feel::with_catalog`].
#[derive(Debug)]
pub struct CatalogLook {
    catalog: &'static Catalog,
    rows: &'static [Option<PartRow>],
}

impl CatalogLook {
    /// The look of `catalog` giving `rows`, by local index.
    ///
    /// # Panics
    ///
    /// At compile time in a `static`: for catalog 0, whose rows are the
    /// feel's own, for more rows than the catalog has parts, or for a
    /// required part of the catalog without a row.
    ///
    /// ```
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
    /// use kui_widgets::feel::{CatalogLook, PartRow};
    /// use kui_widgets::{Recipe, Token};
    ///
    /// const GAUGES: CatalogId = CatalogId::app(3);
    /// static PARTS: [PartSpec; 1] = [PartSpec::new(4, &room::WELL)
    ///     .named("DIAL", PartId::of(GAUGES, 0))];
    /// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
    /// static FACE: Recipe = Recipe::flat(&[], Token::Clear);
    /// static ROWS: [Option<PartRow>; 1] = [Some(PartRow::all(&FACE))];
    /// static LOOK: CatalogLook = CatalogLook::new(&CATALOG, &ROWS);
    /// assert_eq!(LOOK.rows().len(), 1);
    /// ```
    ///
    /// The same look without the row for `DIAL`, a required part, does not
    /// build (the error code is not checked; the passing twin is above):
    ///
    /// ```compile_fail
    /// use kui_core::node::CatalogId;
    /// use kui_widgets::catalog::{Catalog, PartId, PartSpec, room};
    /// use kui_widgets::feel::{CatalogLook, PartRow};
    ///
    /// const GAUGES: CatalogId = CatalogId::app(3);
    /// static PARTS: [PartSpec; 1] = [PartSpec::new(4, &room::WELL)
    ///     .named("DIAL", PartId::of(GAUGES, 0))];
    /// static CATALOG: Catalog = Catalog::new(GAUGES, "gauges", &[], &PARTS);
    /// static ROWS: [Option<PartRow>; 1] = [None];
    /// static LOOK: CatalogLook = CatalogLook::new(&CATALOG, &ROWS);
    /// ```
    #[must_use]
    pub const fn new(catalog: &'static Catalog, rows: &'static [Option<PartRow>]) -> Self {
        assert!(
            catalog.id().get() != 0,
            "catalog 0's rows are the feel's own: give them with Feel::new, row and part"
        );
        assert!(
            rows.len() <= catalog.parts().len(),
            "a catalog look gives at most one row per part of its catalog"
        );
        assert!(
            covers_required(catalog, rows),
            "a catalog look gives a row to every required part of its catalog"
        );
        Self { catalog, rows }
    }

    /// The catalog it styles.
    #[must_use]
    pub const fn catalog(&self) -> &'static Catalog {
        self.catalog
    }

    /// Its rows, by local index.
    #[must_use]
    pub const fn rows(&self) -> &'static [Option<PartRow>] {
        self.rows
    }

    /// Its row for local index `local`, if it gives one.
    const fn row(&self, local: usize) -> Option<&'static PartRow> {
        if local < self.rows.len() {
            match &self.rows[local] {
                Some(row) => Some(row),
                None => None,
            }
        } else {
            None
        }
    }
}

/// Whether `rows` gives every required part of `catalog` a row.
const fn covers_required(catalog: &Catalog, rows: &[Option<PartRow>]) -> bool {
    let parts = catalog.parts();
    let mut i = 0;
    while i < parts.len() {
        if parts[i].required() && (i >= rows.len() || rows[i].is_none()) {
            return false;
        }
        i += 1;
    }
    true
}

/// The most catalog looks one feel holds.
pub const CATALOG_LOOKS: usize = 8;

/// No catalog look, in [`Feel`]'s catalog map.
const NO_LOOK: u8 = u8::MAX;

/// Where a resolved row comes from ([`Feel::resolve`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RowSource {
    /// The feel's own row for the part.
    Own,
    /// The part's fallback's row, lent: its recipes, no effects, and the
    /// part's own room.
    Lent,
    /// No row can exist: a required part the feel does not style. The
    /// kernel part of its shape stands in (nothing for a flush ring).
    StandIn,
}

/// The row a feel draws for a part ([`Feel::resolve`]): a pure function of
/// the feel and the part.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Resolved {
    /// Its recipes, by finish.
    pub(crate) recipes: [&'static Recipe; FINISHES],
    /// Its effect sets, by finish: none for a lent or stood-in row.
    pub(crate) fx: [&'static EffectSet; FINISHES],
    /// Its room: the row's own layout, or the part's room when lent.
    pub(crate) layout: &'static Layout,
    /// Where it comes from.
    pub(crate) source: RowSource,
}

/// The recipe that draws nothing: a required flush ring's stand-in.
pub(crate) static EMPTY: Recipe = Recipe::flat(&[], Token::Clear);

/// No effect in any finish: a lent row's.
const NO_FX: [&EffectSet; FINISHES] = [&EffectSet::NONE; FINISHES];

/// A feel: a recipe for each part and finish.
///
/// An app derives from a theme crate's feel (such as from `kui-theme-rubber`)
/// in a `static` so each recipe and the feel keep one address (scopes compare
/// them by pointer):
///
/// ```
/// use kui_widgets::feel::{Corners, Finish, Part, Recipe};
/// # use kui_widgets::probe::FEEL as BASE;
/// use kui_widgets::Feel;
///
/// static SQUARE_KEY: Recipe = Recipe {
///     radius: Corners::ZERO,
///     ..*BASE.recipe(Part::KEY, Finish::Neutral)
/// };
/// static SQUARE: Feel = BASE.derive("Square").with(Part::KEY, Finish::Neutral, &SQUARE_KEY);
/// assert!(SQUARE.fits());
/// ```
///
/// **Rows.** [`Feel::new`] takes the seven kernel rows ([`Kernel`]); the
/// other catalog-0 parts' rows come through [`Self::row`], [`Self::part`]
/// and [`Self::with`], and other catalogs' through [`Self::with_catalog`].
/// A part the feel gives no row draws its fallback's ([`Part::fallback`]),
/// resolved in const each time a builder changes a row, so a feel built
/// with [`Feel::derive`] follows its base for every part it does not
/// change. A catalog-0 part with no fallback is required:
/// [`Self::fits`] refuses a feel without it.
#[derive(Debug)]
pub struct Feel {
    /// Its name.
    pub name: &'static str,
    /// Catalog 0's recipes, by local index then finish: the feel's own
    /// rows, and each other part's fallback's (resolved).
    recipes: [[&'static Recipe; FINISHES]; PARTS],
    /// Catalog 0's rooms: an own row's layout, or a lent part's room.
    layouts: [&'static Layout; PARTS],
    /// Catalog 0's effect sets: the feel's own, never lent.
    fx: [[&'static EffectSet; FINISHES]; PARTS],
    /// Which catalog-0 parts have a row of the feel's own, one bit each.
    own: u64,
    /// The other catalogs' looks it holds.
    looks: [Option<&'static CatalogLook>; CATALOG_LOOKS],
    /// Catalog id to index into `looks`, or [`NO_LOOK`].
    look_of: [u8; 256],
    /// Whether the catalog looks' effects play ([`Self::no_fx`] clears it).
    looks_fx: bool,
    scroll: ScrollMetrics,
    /// How a scroll bar answers the pointer ([`Self::with_bar_looks`]).
    bar: BarLooks,
    /// The pop-up metrics ([`Self::popup`]).
    popup: PopupMetrics,
    /// The icons ([`Self::with_glyphs`]).
    glyphs: Option<&'static GlyphRoles>,
    still: bool,
    has_ambient: bool,
}

const _: () = assert!(PARTS <= 64, "a feel marks its own catalog-0 rows in a u64");

const fn table_has_ambient(fx: &[[&'static EffectSet; FINISHES]; PARTS]) -> bool {
    let mut p = 0;
    while p < PARTS {
        if row_has_ambient(&fx[p]) {
            return true;
        }
        p += 1;
    }
    false
}

const fn row_has_ambient(fx: &[&'static EffectSet; FINISHES]) -> bool {
    let mut f = 0;
    while f < FINISHES {
        if fx[f].has_ambient() {
            return true;
        }
        f += 1;
    }
    false
}

const fn looks_have_ambient(looks: &[Option<&'static CatalogLook>; CATALOG_LOOKS]) -> bool {
    let mut l = 0;
    while l < CATALOG_LOOKS {
        if let Some(look) = looks[l] {
            let mut i = 0;
            while i < look.rows.len() {
                if let Some(row) = &look.rows[i]
                    && row_has_ambient(&row.fx)
                {
                    return true;
                }
                i += 1;
            }
        }
        l += 1;
    }
    false
}

impl Feel {
    /// A feel named `name` with the kernel's rows and scrollbar metrics
    /// `scroll`. Every other catalog-0 part draws its fallback's row until
    /// a builder gives it one; a required one must be given
    /// ([`Self::fits`]).
    ///
    /// Theme crates should assert `const _: () = assert!(FEEL.fits());` at
    /// compile time so every recipe stays within its part's cap and finishes
    /// share one layout.
    #[must_use]
    pub const fn new(name: &'static str, kernel: Kernel, scroll: ScrollMetrics) -> Self {
        let mut feel = Self {
            name,
            recipes: [[&EMPTY; FINISHES]; PARTS],
            layouts: [&Layout::NONE; PARTS],
            fx: [NO_FX; PARTS],
            own: 0,
            looks: [None; CATALOG_LOOKS],
            look_of: [NO_LOOK; 256],
            looks_fx: true,
            scroll,
            bar: BarLooks::DEFAULT,
            popup: PopupMetrics::NONE,
            glyphs: None,
            still: false,
            has_ambient: false,
        };
        let rows = [
            (Part::KEY, kernel.key),
            (Part::FOCUS_RING, kernel.focus_ring),
            (Part::FIELD_RING, kernel.field_ring),
            (Part::BASE, kernel.base),
            (Part::SUNKEN, kernel.sunken),
            (Part::RAISED, kernel.raised),
            (Part::FLOAT, kernel.float),
        ];
        let mut i = 0;
        while i < rows.len() {
            let (part, row) = rows[i];
            let p = part.id().local() as usize;
            feel.recipes[p] = row.recipes;
            feel.fx[p] = row.fx;
            feel.own |= 1 << p;
            i += 1;
        }
        feel.resolved()
    }

    /// This feel with catalog 0's lent rows resolved again (the
    /// fallback's recipes, no effects, the part's own room), and whether
    /// it declares ambient effects. Each fallback is an earlier part, so
    /// one pass in order resolves chains.
    const fn resolved(mut self) -> Self {
        let mut p = 0;
        while p < PARTS {
            let spec = &WIDGET_PARTS[p];
            if self.own & (1 << p) != 0 {
                self.layouts[p] = self.recipes[p][0].layout;
            } else {
                self.recipes[p] = match spec.fallback {
                    Some(fallback) => self.recipes[fallback.local() as usize],
                    None => self.stand_in_recipes(Part::widget(p as u8)),
                };
                self.fx[p] = NO_FX;
                self.layouts[p] = spec.room;
            }
            p += 1;
        }
        self.has_ambient = self.ambient_declared();
        self
    }

    /// Whether any row of this feel declares an ambient effect that plays.
    const fn ambient_declared(&self) -> bool {
        !self.still
            && (table_has_ambient(&self.fx) || (self.looks_fx && looks_have_ambient(&self.looks)))
    }

    /// The recipes of `part`'s stand-in ([`Part::stand_in`]) in this feel's
    /// catalog 0, or the empty recipe.
    const fn stand_in_recipes(&self, part: Part) -> [&'static Recipe; FINISHES] {
        match part.stand_in() {
            Some(stand_in) => self.recipes[stand_in.id().local() as usize],
            None => [&EMPTY; FINISHES],
        }
    }

    /// The row this feel draws for `part` (the fallback rule, ADR-055
    /// decision 12): its own row; else its fallback's recipes in the same
    /// finish, with no effects and the part's own room; else, for a
    /// required part it does not style, the kernel part of its shape. O(1):
    /// catalog 0 reads its resolved table, another catalog its look by the
    /// catalog map.
    #[must_use]
    pub(crate) const fn resolve(&self, part: Part) -> Resolved {
        let local = part.id().local() as usize;
        if part.in_widgets() {
            let own = self.own & (1 << local) != 0;
            return Resolved {
                recipes: self.recipes[local],
                fx: self.fx[local],
                layout: self.layouts[local],
                source: if own {
                    RowSource::Own
                } else if part.required() {
                    RowSource::StandIn
                } else {
                    RowSource::Lent
                },
            };
        }
        let at = self.look_of[part.id().catalog().get() as usize];
        if at != NO_LOOK
            && let Some(look) = self.looks[at as usize]
            && let Some(row) = look.row(local)
        {
            return Resolved {
                recipes: row.recipes,
                fx: if self.looks_fx { row.fx } else { NO_FX },
                layout: row.recipes[0].layout,
                source: RowSource::Own,
            };
        }
        match part.fallback() {
            Some(fallback) => Resolved {
                recipes: self.recipes[fallback.id().local() as usize],
                fx: NO_FX,
                layout: part.room(),
                source: RowSource::Lent,
            },
            None => Resolved {
                recipes: self.stand_in_recipes(part),
                fx: NO_FX,
                layout: part.room(),
                source: RowSource::StandIn,
            },
        }
    }

    /// Part `part`'s recipe in finish `finish`: its own row's, else its
    /// fallback's in the same finish, else its stand-in's.
    #[must_use]
    pub const fn recipe(&self, part: Part, finish: Finish) -> &'static Recipe {
        if part.in_widgets() {
            self.recipes[part.id().local() as usize][finish as usize]
        } else {
            self.resolve(part).recipes[finish as usize]
        }
    }

    /// Part `part`'s room: its row's layout, or its own room when its row
    /// is lent ([`Part::room`]).
    #[must_use]
    pub const fn layout(&self, part: Part) -> &'static Layout {
        if part.in_widgets() {
            self.layouts[part.id().local() as usize]
        } else {
            self.resolve(part).layout
        }
    }

    /// Part `part`'s cue effect set in finish `finish`: none for a part
    /// whose row is lent.
    #[must_use]
    pub const fn effect_set(&self, part: Part, finish: Finish) -> &'static EffectSet {
        if part.in_widgets() {
            self.fx[part.id().local() as usize][finish as usize]
        } else {
            self.resolve(part).fx[finish as usize]
        }
    }

    /// Whether this feel gives `part` a row of its own (`false` when it
    /// draws its fallback's, or a stand-in).
    #[must_use]
    pub const fn styles(&self, part: Part) -> bool {
        matches!(self.resolve(part).source, RowSource::Own)
    }

    /// Part `part`'s active ambient effect in finish `finish`, or `None` when
    /// none is declared or [`Self::still`] was applied.
    #[must_use]
    pub const fn ambient(&self, part: Part, finish: Finish) -> Option<&'static crate::fx::Ambient> {
        if self.still {
            return None;
        }
        self.effect_set(part, finish).ambient_effect()
    }

    /// Whether [`Self::still`] cleared transitions, cue effects and ambient
    /// effects on this feel.
    #[must_use]
    pub const fn is_still(&self) -> bool {
        self.still
    }

    /// Compile-time idle guarantee (§5 #2, §7.3 #4): `true` iff no
    /// `(Part, Finish)` in this feel, its catalog looks' included, declares
    /// an active ambient effect.
    #[must_use]
    pub const fn idles(&self) -> bool {
        !self.has_ambient
    }

    /// Whether `self` and `other` have identical ambient effect bindings in
    /// every `(Part, Finish)` slot, catalog looks' parts included (O(1)
    /// when both idle).
    pub(crate) fn same_ambient(&self, other: &Self) -> bool {
        if self.idles() && other.idles() {
            return true;
        }
        let same = |part: Part| {
            Finish::ALL.iter().all(|&finish| {
                match (self.ambient(part, finish), other.ambient(part, finish)) {
                    (None, None) => true,
                    (Some(lhs), Some(rhs)) => std::ptr::eq(lhs, rhs),
                    _ => false,
                }
            })
        };
        Part::ALL.iter().all(|&part| same(part))
            && self
                .looks
                .iter()
                .chain(&other.looks)
                .flatten()
                .all(|look| look.catalog.parts().iter().map(Part::of).all(same))
    }

    /// Catalog 0's resolved recipes, by local index then finish.
    #[inline]
    #[must_use]
    pub(crate) const fn widget_rows(&self) -> &[[&'static Recipe; FINISHES]; PARTS] {
        &self.recipes
    }

    /// Catalog 0's resolved rooms, by local index.
    #[inline]
    #[must_use]
    pub(crate) const fn widget_layouts(&self) -> &[&'static Layout; PARTS] {
        &self.layouts
    }

    /// The catalog looks it holds.
    pub fn catalog_looks(&self) -> impl Iterator<Item = &'static CatalogLook> + '_ {
        self.looks.iter().flatten().copied()
    }

    /// Scrollbar geometry metrics for this feel.
    #[must_use]
    pub const fn scroll_metrics(&self) -> ScrollMetrics {
        self.scroll
    }

    /// How its scroll bars answer the pointer ([`Self::with_bar_looks`]).
    #[must_use]
    pub const fn bar_looks(&self) -> BarLooks {
        self.bar
    }

    /// This feel's pop-up metrics ([`Self::popup`]).
    #[must_use]
    pub const fn popup_metrics(&self) -> PopupMetrics {
        self.popup
    }

    /// This feel's icons ([`Self::with_glyphs`]).
    #[must_use]
    pub const fn glyphs(&self) -> Option<&'static GlyphRoles> {
        self.glyphs
    }

    /// How far the outer shadows of this feel's pop-up bodies reach past
    /// the body, in points, on the side they reach furthest: the
    /// [`Part::FLOAT`], [`Part::POPOVER`], [`Part::TOOLTIP`] and
    /// [`Part::NOTICE`] rows it draws (its own or lent), in any finish and
    /// state. A shadow reaches its offset's larger axis plus its spread
    /// and three sigma, where the Gaussian falls below 1/256 of its peak,
    /// as the records' footprint counts it; a clear shadow is not drawn
    /// and a negative sigma draws no blur. A bound on the shadows, not a
    /// margin: the faint tail it counts is far past what shows. Only the
    /// shadows' geometry: a clip or damage bound adds the records' own
    /// anti-aliasing pad and the body's rings and effects. It walks every
    /// state of the four rows on each call, so read it when the feel is
    /// held, not per frame.
    #[must_use]
    pub const fn popup_shadow_reach(&self) -> f32 {
        popup_reach(&self.recipes)
    }

    /// A feel named `name` with this one's rows, catalog looks, effects,
    /// stillness, and scrollbar metrics, to change with [`Self::with`],
    /// [`Self::part`], [`Self::row`], [`Self::with_catalog`], [`Self::fx`],
    /// [`Self::fx_from`], [`Self::no_fx`], [`Self::still`], and
    /// [`Self::with_scroll_metrics`].
    #[must_use]
    pub const fn derive(&self, name: &'static str) -> Self {
        Self {
            name,
            recipes: self.recipes,
            layouts: self.layouts,
            fx: self.fx,
            own: self.own,
            looks: self.looks,
            look_of: self.look_of,
            looks_fx: self.looks_fx,
            scroll: self.scroll,
            bar: self.bar,
            popup: self.popup,
            glyphs: self.glyphs,
            still: self.still,
            has_ambient: self.has_ambient,
        }
    }

    /// This feel with `metrics` for its scrollbars.
    #[must_use]
    pub const fn with_scroll_metrics(mut self, metrics: ScrollMetrics) -> Self {
        self.scroll = metrics;
        self
    }

    /// This feel with `looks` for its scroll bars under the pointer
    /// ([`BarLooks::DEFAULT`] until then).
    #[must_use]
    pub const fn with_bar_looks(mut self, looks: BarLooks) -> Self {
        self.bar = looks;
        self
    }

    /// This feel with `metrics` for its pop-ups. [`Self::fits`] checks
    /// them: motion within [`PopupMotion`]'s bounds, a finite margin of at
    /// least 0 and a dim from 0 to 1.
    #[must_use]
    pub const fn popup(mut self, metrics: PopupMetrics) -> Self {
        self.popup = metrics;
        self
    }

    /// This feel with `roles` for its icons: the icon each
    /// [`Glyph`](crate::Glyph) is, and the weights every icon is drawn in.
    /// A feel with none draws no [`Glyph`](crate::Glyph), and its other
    /// icons in the regular weight.
    #[must_use]
    pub const fn with_glyphs(mut self, roles: &'static GlyphRoles) -> Self {
        self.glyphs = Some(roles);
        self
    }

    /// Catalog-0 part `part`'s local index.
    ///
    /// # Panics
    ///
    /// For another catalog's part: its rows come through a catalog look
    /// ([`Self::with_catalog`]).
    const fn widget_index(part: Part) -> usize {
        assert!(
            part.in_widgets(),
            "a feel's own rows are catalog 0's: give another catalog's through Feel::with_catalog"
        );
        part.id().local() as usize
    }

    /// This feel with `recipe` for catalog-0 part `part` in finish
    /// `finish`, in a row the feel gives.
    ///
    /// # Panics
    ///
    /// When the feel lends `part` its fallback's row (at compile time in a
    /// `static`): one finish of a lent row would freeze the others and take
    /// the fallback's room. Give the part a whole row first, with
    /// [`Self::row`] or [`Self::part`].
    #[must_use]
    pub const fn with(mut self, part: Part, finish: Finish, recipe: &'static Recipe) -> Self {
        let p = Self::widget_index(part);
        assert!(
            self.own & (1 << p) != 0,
            "Feel::with changes one finish of a row the feel gives: give a lent part a whole row \
             with Feel::row or Feel::part first"
        );
        self.recipes[p][finish as usize] = recipe;
        self.resolved()
    }

    /// This feel with `recipe` for catalog-0 part `part` in every finish.
    #[must_use]
    pub const fn part(mut self, part: Part, recipe: &'static Recipe) -> Self {
        let p = Self::widget_index(part);
        self.recipes[p] = [recipe; FINISHES];
        self.own |= 1 << p;
        self.resolved()
    }

    /// This feel with `row` for catalog-0 part `part`: its recipes and its
    /// effect sets.
    #[must_use]
    pub const fn row(mut self, part: Part, row: PartRow) -> Self {
        let p = Self::widget_index(part);
        self.recipes[p] = row.recipes;
        self.fx[p] = row.fx;
        self.own |= 1 << p;
        self.resolved()
    }

    /// This feel with `look` for its catalog's parts, replacing a look it
    /// held for that catalog. A catalog look's ambient effects count in
    /// [`Self::idles`] and in a feel switch's `Props` pass like catalog 0's;
    /// after [`Self::no_fx`] its effects stay off.
    ///
    /// # Panics
    ///
    /// At compile time in a `static`, when the feel holds
    /// [`CATALOG_LOOKS`] looks of other catalogs already.
    #[must_use]
    pub const fn with_catalog(mut self, look: &'static CatalogLook) -> Self {
        let c = look.catalog.id().get() as usize;
        let at = if self.look_of[c] == NO_LOOK {
            let mut free = 0;
            while free < CATALOG_LOOKS && self.looks[free].is_some() {
                free += 1;
            }
            assert!(
                free < CATALOG_LOOKS,
                "a feel holds at most CATALOG_LOOKS catalog looks"
            );
            free
        } else {
            self.look_of[c] as usize
        };
        self.looks[at] = Some(look);
        self.look_of[c] = at as u8;
        self.has_ambient = self.ambient_declared();
        self
    }

    /// This feel with cue effect set `set` for catalog-0 part `part` in
    /// finish `finish`, in a row the feel gives (a catalog look carries
    /// its parts' effects).
    ///
    /// # Panics
    ///
    /// When the feel lends `part` its fallback's row (at compile time in a
    /// `static`): a lent row carries no effects.
    #[must_use]
    pub const fn fx(mut self, part: Part, finish: Finish, set: &'static EffectSet) -> Self {
        let p = Self::widget_index(part);
        assert!(
            self.own & (1 << p) != 0,
            "Feel::fx gives effects to a row the feel gives: a lent row carries none"
        );
        self.fx[p][finish as usize] = set;
        self.has_ambient = self.ambient_declared();
        self
    }

    /// This feel's recipes with `other`'s effects: catalog 0's effect
    /// table, for the parts this feel gives a row (a part it lends keeps
    /// none), and whether catalog looks' effects play. Its catalog looks
    /// keep their own effects, since a look carries its parts' effects.
    #[must_use]
    pub const fn fx_from(mut self, other: &Self) -> Self {
        self.fx = other.fx;
        self.looks_fx = other.looks_fx;
        self.resolved()
    }

    /// This feel with all cue and ambient effects cleared to
    /// [`EffectSet::NONE`], its catalog looks' included, and the looks a
    /// later [`Self::with_catalog`] adds (one switch covers every look).
    #[must_use]
    pub const fn no_fx(mut self) -> Self {
        self.fx = [NO_FX; PARTS];
        self.looks_fx = false;
        self.has_ambient = false;
        self
    }

    /// This feel with all chassis transitions, cue effects and ambient effects
    /// disabled (§4.3 `Still`, §6.2): states flip at once, cue effects are
    /// skipped and ambient is at rest, guaranteeing [`Self::idles`] is `true`.
    #[must_use]
    pub const fn still(mut self) -> Self {
        self.still = true;
        self.has_ambient = false;
        self
    }

    /// Whether every recipe stays within its part's cap
    /// ([`Part::cap`]), a part's finishes share one layout, every ring part
    /// ([`Part::FOCUS_RING`], [`Part::FIELD_RING`], [`Part::SEGMENT_RING`]) draws
    /// rings only (with `grow <= 0` on [`Part::SEGMENT_RING`]), every ring has
    /// `width > 0`, all ring, seam and shade geometry is finite, seams and
    /// positive `seam_w` appear only on positioned parts (with `seam_w > 0`
    /// whenever a [`Layer::Seam`] is present), every refusable part
    /// ([`panels::ACTION_PAD`](crate::panels::ACTION_PAD),
    /// [`Part::READOUT`]) has a [`State::Refused`] look distinct from every
    /// other state in drawn layers or border in every finish, every
    /// transition stays within [`MOTION_MS`], press parameters are finite
    /// and positive, every cue effect stays within the `WFX1` budgets,
    /// scrollbar metrics are finite and positive, and the pop-up metrics
    /// keep [`Self::popup`]'s rules. Its catalog looks' rows
    /// are checked against their catalogs' specs the same way. Every
    /// required catalog-0 part has a row of the feel's own. A feel that does
    /// not fit is refused: a `const` / `static` feel asserted with `fits()`
    /// does not compile, and [`crate::Theme::install`] stops on an app's.
    ///
    /// A feel that lacks a required catalog-0 part does not fit, so a
    /// theme crate without one does not build (the error code is not
    /// checked; the passing twin is the type's example):
    ///
    /// ```compile_fail
    /// use kui_widgets::feel::{Kernel, PartRow};
    /// # use kui_widgets::probe::{FEEL as PROBE, SCROLL_METRICS};
    /// use kui_widgets::{Feel, Finish, Part};
    ///
    /// const fn row(part: Part) -> PartRow {
    ///     PartRow::of([PROBE.recipe(part, Finish::Neutral); 5])
    /// }
    /// // A kernel and no CHIP, a required part.
    /// static BARE: Feel = Feel::new(
    ///     "Bare",
    ///     Kernel {
    ///         key: row(Part::KEY),
    ///         focus_ring: row(Part::FOCUS_RING),
    ///         field_ring: row(Part::FIELD_RING),
    ///         base: row(Part::BASE),
    ///         sunken: row(Part::SUNKEN),
    ///         raised: row(Part::RAISED),
    ///         float: row(Part::FLOAT),
    ///     },
    ///     SCROLL_METRICS,
    /// );
    /// const _: () = assert!(BARE.fits());
    /// ```
    #[must_use]
    pub const fn fits(&self) -> bool {
        if !(self.scroll.thickness.is_finite()
            && self.scroll.thickness > 0.0
            && self.scroll.inset.is_finite()
            && self.scroll.inset >= 0.0
            && self.scroll.min_thumb.is_finite()
            && self.scroll.min_thumb > 0.0)
        {
            return false;
        }
        if !popup_fits(&self.popup) {
            return false;
        }
        let mut p = 0;
        while p < PARTS {
            let part = Part::widget(p as u8);
            let own = self.own & (1 << p) != 0;
            if part.required() && !own {
                return false;
            }
            // A lent row is its fallback's, checked at the fallback's own
            // index; the declaration rules keep it within this part.
            if own && !row_fits(part, &self.recipes[p]) {
                return false;
            }
            let mut f = 0;
            while f < FINISHES {
                if !self.fx[p][f].fits_part(part) {
                    return false;
                }
                f += 1;
            }
            p += 1;
        }
        let mut l = 0;
        while l < CATALOG_LOOKS {
            if let Some(look) = self.looks[l] {
                let parts = look.catalog.parts();
                let mut i = 0;
                while i < look.rows.len() {
                    if let Some(row) = &look.rows[i] {
                        let part = Part::of(&parts[i]);
                        if !row_fits(part, &row.recipes) {
                            return false;
                        }
                        let mut f = 0;
                        while f < FINISHES {
                            if !row.fx[f].fits_part(part) {
                                return false;
                            }
                            f += 1;
                        }
                    }
                    i += 1;
                }
            }
            l += 1;
        }
        true
    }
}

/// Whether `recipes`, a row of `part`'s, keep the part's rules: within its
/// cap, one layout across finishes, its shape's layers, a distinct refused
/// look if it is refusable, and bounded motion.
const fn row_fits(part: Part, recipes: &[&'static Recipe; FINISHES]) -> bool {
    let first = recipes[0].layout;
    let mut f = 0;
    while f < FINISHES {
        let recipe = recipes[f];
        if recipe.most_layers() > part.cap() as usize
            || !same_layout(recipe.layout, first)
            || !recipe_layers_fit(part, recipe)
            || (part.refusable() && !refused_distinct(recipe))
            || !recipe_motion_fits(recipe)
        {
            return false;
        }
        f += 1;
    }
    true
}

/// Whether `recipe`'s transitions stay within [`MOTION_MS`] with finite Bézier
/// coordinates and its [`Press`] parameters are finite with positive scale.
#[must_use]
pub const fn recipe_motion_fits(recipe: &Recipe) -> bool {
    if !(recipe.press.scale.is_finite() && recipe.press.scale > 0.0 && recipe.press.dy.is_finite())
    {
        return false;
    }
    let mut m = 0;
    while m < MOTIONS {
        if !transition_fits(recipe.motion[m]) {
            return false;
        }
        m += 1;
    }
    true
}

/// Whether `tr` stays within [`MOTION_MS`] with finite Bézier coordinates.
const fn transition_fits(tr: Transition) -> bool {
    if tr.ms > MOTION_MS {
        return false;
    }
    !matches!(tr.curve, Curve::Bezier([x1, y1, x2, y2])
        if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()))
}

/// Whether `popup` keeps the pop-up rules: an enter and an exit that fit
/// ([`popup_motion_fits`]), a finite margin of at least 0 and a dim from 0
/// to 1.
const fn popup_fits(popup: &PopupMetrics) -> bool {
    popup_motion_fits(popup.enter)
        && popup_motion_fits(popup.exit)
        && popup.margin.is_finite()
        && popup.margin >= 0.0
        && popup.dim.is_finite()
        && popup.dim >= 0.0
        && popup.dim <= 1.0
}

/// Whether `motion` stays within [`PopupMotion::MAX_MS`] with finite
/// Bézier coordinates, a scale from [`PopupMotion::MIN_SCALE`] to 1 and a
/// slide from 0 to [`PopupMotion::MAX_SLIDE`] (the ranges leave out every
/// non-finite value).
const fn popup_motion_fits(motion: PopupMotion) -> bool {
    motion.ms <= PopupMotion::MAX_MS
        && !matches!(motion.curve, kui_core::anim::Curve::CubicBezier([x1, y1, x2, y2])
            if !(x1.is_finite() && y1.is_finite() && x2.is_finite() && y2.is_finite()))
        && motion.scale >= PopupMotion::MIN_SCALE
        && motion.scale <= 1.0
        && motion.slide >= 0.0
        && motion.slide <= PopupMotion::MAX_SLIDE
}

/// How far the outer shadows of the pop-up bodies' rows in `recipes`
/// (catalog 0, resolved) reach past their box, in any finish and state
/// ([`Feel::popup_shadow_reach`]): the offset's larger axis, and the
/// spread and three sigma when they grow the shadow (a negative sigma
/// draws no blur), as the records' footprint counts a shadow. A clear
/// shadow is not drawn, so it does not count.
const fn popup_reach(recipes: &[[&'static Recipe; FINISHES]; PARTS]) -> f32 {
    let bodies = [Part::FLOAT, Part::POPOVER, Part::TOOLTIP, Part::NOTICE];
    let mut most: f32 = 0.0;
    let mut b = 0;
    while b < bodies.len() {
        let row = &recipes[bodies[b].id().local() as usize];
        let mut f = 0;
        while f < FINISHES {
            let mut s = 0;
            while s < STATES {
                let layers = row[f].states[s].layers;
                let mut l = 0;
                while l < layers.len() {
                    if let Layer::Outer(shade) = layers[l]
                        && !matches!(shade.token(), Token::Clear)
                    {
                        let shape = shade.shape();
                        let [dx, dy] = shape.offset();
                        let grow = (shape.spread() + 3.0 * shape.sigma().max(0.0)).max(0.0);
                        let reach = dx.abs().max(dy.abs()) + grow;
                        most = most.max(reach);
                    }
                    l += 1;
                }
                s += 1;
            }
            f += 1;
        }
        b += 1;
    }
    most
}

/// Whether `recipe`'s layers and seam width satisfy `part`'s structural rules:
/// finite geometry, ring-only ring parts (`grow <= 0` on `SEGMENT_RING`),
/// `width > 0` on every ring, and seams / positive `seam_w` only on positioned
/// parts (`seam_w > 0` whenever a `Layer::Seam` is present).
const fn recipe_layers_fit(part: Part, recipe: &Recipe) -> bool {
    if !recipe.seam_w.is_finite() || recipe.seam_w < 0.0 {
        return false;
    }
    if !part.positioned() && recipe.seam_w > 0.0 {
        return false;
    }
    let is_ring_part = !matches!(part.shape(), Shape::Box);
    let flush_only = matches!(part.shape(), Shape::FlushRing);
    let mut s = 0;
    while s < STATES {
        let layers = recipe.states[s].layers;
        let mut l = 0;
        while l < layers.len() {
            match layers[l] {
                Layer::Outer(shade) | Layer::Inner(shade) => {
                    if is_ring_part {
                        return false;
                    }
                    let geom = shade.shape();
                    let [dx, dy] = geom.offset();
                    if !(dx.is_finite()
                        && dy.is_finite()
                        && geom.sigma().is_finite()
                        && geom.spread().is_finite())
                    {
                        return false;
                    }
                }
                Layer::Face(_) => {
                    if is_ring_part {
                        return false;
                    }
                }
                Layer::Ring { grow, width, .. } => {
                    if !(grow.is_finite() && width.is_finite() && width > 0.0) {
                        return false;
                    }
                    if flush_only && grow > 0.0 {
                        return false;
                    }
                }
                Layer::Seam { .. } => {
                    if is_ring_part || !part.positioned() || recipe.seam_w <= 0.0 {
                        return false;
                    }
                }
            }
            l += 1;
        }
        s += 1;
    }
    true
}

const fn has_face(layers: &[Layer]) -> bool {
    let mut i = 0;
    while i < layers.len() {
        if matches!(layers[i], Layer::Face(_)) {
            return true;
        }
        i += 1;
    }
    false
}

/// Effective drawn border token for `look` under `recipe`: `Token::Clear`
/// unless `border_w > 0`, `look.border != Clear`, and the look draws a face.
const fn drawn_border(recipe: &Recipe, look: &StateLook) -> Token {
    if recipe.border_w > 0.0 && !matches!(look.border, Token::Clear) && has_face(look.layers) {
        look.border
    } else {
        Token::Clear
    }
}

/// Whether `layer` is ignored when comparing drawn looks for [`State::Refused`]:
/// every `Token::Clear` layer and every [`Layer::Seam`] (not drawn at `Last`/`Only`).
const fn layer_dropped(layer: &Layer) -> bool {
    match *layer {
        Layer::Outer(shade) | Layer::Inner(shade) => matches!(shade.token(), Token::Clear),
        Layer::Face(Fill::Flat(token)) => matches!(token, Token::Clear),
        Layer::Face(Fill::Gradient { from, to, .. }) => {
            matches!(from, Token::Clear) && matches!(to, Token::Clear)
        }
        Layer::Ring { token, .. } => matches!(token, Token::Clear),
        Layer::Seam { .. } => true,
    }
}

const fn same_fill(a: Fill, b: Fill) -> bool {
    match (a, b) {
        (Fill::Flat(ta), Fill::Flat(tb)) => ta as u16 == tb as u16,
        (
            Fill::Gradient {
                angle: aa,
                from: fa,
                to: ta,
            },
            Fill::Gradient {
                angle: ab,
                from: fb,
                to: tb,
            },
        ) => aa.turn() == ab.turn() && fa as u16 == fb as u16 && ta as u16 == tb as u16,
        _ => false,
    }
}

const fn same_layer(a: &Layer, b: &Layer) -> bool {
    match (*a, *b) {
        (Layer::Outer(sa), Layer::Outer(sb)) | (Layer::Inner(sa), Layer::Inner(sb)) => {
            sa.token() as u16 == sb.token() as u16 && sa.shape().same(&sb.shape())
        }
        (Layer::Face(fa), Layer::Face(fb)) => same_fill(fa, fb),
        (
            Layer::Ring {
                grow: ga,
                width: wa,
                token: ta,
            },
            Layer::Ring {
                grow: gb,
                width: wb,
                token: tb,
            },
        ) => ta as u16 == tb as u16 && ga == gb && wa == wb,
        (Layer::Seam { token: ta }, Layer::Seam { token: tb }) => ta as u16 == tb as u16,
        _ => false,
    }
}

/// Whether `a` and `b` draw the same effective border and non-dropped layers
/// (ignoring `ink`, borderless borders, `Clear` layers, and `Seam` layers).
const fn same_drawn_look(recipe: &Recipe, a: &StateLook, b: &StateLook) -> bool {
    if drawn_border(recipe, a) as u16 != drawn_border(recipe, b) as u16 {
        return false;
    }
    let mut ia = 0;
    let mut ib = 0;
    loop {
        while ia < a.layers.len() && layer_dropped(&a.layers[ia]) {
            ia += 1;
        }
        while ib < b.layers.len() && layer_dropped(&b.layers[ib]) {
            ib += 1;
        }
        if ia == a.layers.len() || ib == b.layers.len() {
            return ia == a.layers.len() && ib == b.layers.len();
        }
        if !same_layer(&a.layers[ia], &b.layers[ib]) {
            return false;
        }
        ia += 1;
        ib += 1;
    }
}

/// Whether `recipe`'s [`State::Refused`] look differs from every other state
/// in drawn layers or effective border (MT-D6 §4).
const fn refused_distinct(recipe: &Recipe) -> bool {
    let refused = &recipe.states[State::Refused as usize];
    let mut s = 0;
    while s < STATES {
        if s != State::Refused as usize && same_drawn_look(recipe, refused, &recipe.states[s]) {
            return false;
        }
        s += 1;
    }
    true
}

/// Whether `a` and `b` give the same room.
const fn same_layout(a: &Layout, b: &Layout) -> bool {
    let (i, j) = (a.insets, b.insets);
    i.top == j.top
        && i.right == j.right
        && i.bottom == j.bottom
        && i.left == j.left
        && a.min.width == b.min.width
        && a.min.height == b.min.height
}

/// What [`paint_part`] draws: a part's recipe in a state over a box, and
/// the focus ring around it if any.
///
/// Its fields are private, so what a draw may name later (a motion's
/// progress, a ring's placement in a group) comes as a setter, not as a
/// change to every widget's call.
#[derive(Debug, Clone, Copy)]
#[must_use = "it draws nothing until `paint_part` draws it"]
pub struct PartDraw<'r> {
    recipe: &'r Recipe,
    state: State,
    rect: [f32; 4],
    ring: Option<&'r Recipe>,
    radii: Corners,
    at: Position,
    axis: Axis,
}

impl<'r> PartDraw<'r> {
    /// `recipe` in `state` over `rect`, the part's box in the node's local
    /// points, with no focus ring and [`Position::Only`].
    pub const fn new(recipe: &'r Recipe, state: State, rect: [f32; 4]) -> Self {
        Self {
            recipe,
            state,
            rect,
            ring: None,
            radii: recipe.radius,
            at: Position::Only,
            axis: Axis::Row,
        }
    }

    /// With the focus ring recipe `ring` around it (`None`: no ring).
    pub const fn ring(mut self, ring: Option<&'r Recipe>) -> Self {
        self.ring = ring;
        self
    }

    /// Position this part inside a contiguous run at `at` along `axis`:
    /// masks its radii with [`Corners::run`], draws [`Layer::Seam`] at
    /// `First`/`Middle`, and shrinks inner shadows on the trailing edge by
    /// `recipe.seam_w`.
    pub const fn run(mut self, at: Position, axis: Axis) -> Self {
        self.radii = self.recipe.radius.run(at, axis);
        self.at = at;
        self.axis = axis;
        self
    }
}

/// Draw `part`, its tokens resolved through `look`. Returns the state's
/// ink, for the part's label.
///
/// Layers are drawn in the recipe's order, strictly from the destination
/// `state`'s layer list so `Sweep::Fade` never exceeds [`Part::cap`]. A ring
/// that lies wholly outside the part is drawn just before the face, so the
/// face covers where a snapped ring and face meet; one that reaches into the
/// part is drawn after every layer, so the face does not hide it. Two inner
/// shadows in a row of which the second [mirrors](Shade::mirrors) the first
/// draw as one record (a mirrored pair).
#[allow(clippy::inline_always)]
#[inline(always)]
pub fn paint_part(cx: &mut PaintCx<'_>, look: Look, part: PartDraw<'_>) -> Token {
    if matches!(part.at, Position::Only) {
        paint_part_only(cx, look, part.recipe, part.state, part.rect, part.ring)
    } else {
        paint_part_run(cx, look, part)
    }
}

#[inline]
fn paint_part_only(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    state: State,
    rect: [f32; 4],
    ring: Option<&Recipe>,
) -> Token {
    paint_part_core::<false>(
        cx,
        look,
        recipe,
        state,
        rect,
        ring,
        &recipe.radius,
        Position::Only,
        Axis::Row,
    )
}

#[inline]
fn paint_part_run(cx: &mut PaintCx<'_>, look: Look, part: PartDraw<'_>) -> Token {
    paint_part_core::<true>(
        cx,
        look,
        part.recipe,
        part.state,
        part.rect,
        part.ring,
        &part.radii,
        part.at,
        part.axis,
    )
}

#[allow(clippy::inline_always, clippy::too_many_arguments)]
#[inline(always)]
fn paint_part_core<const POSITIONED: bool>(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    state: State,
    rect: [f32; 4],
    ring: Option<&Recipe>,
    radii: &Corners,
    at: Position,
    axis: Axis,
) -> Token {
    let st = recipe.look(state);
    let (mut under, over) = match ring {
        Some(ring) if outside(ring) => (Some(ring), None),
        ring => (None, ring),
    };
    let layers = st.layers;
    let mut idx = 0;
    while idx < layers.len() {
        let layer = &layers[idx];
        if let Some(ring) = under
            && matches!(*layer, Layer::Face(_))
        {
            under = None;
            paint_ring(cx, look, ring, rect, radii.radii());
        }
        if let Some((shade, mirror)) = mirrored_pair(layers, idx) {
            inner_pair_at::<POSITIONED>(
                cx, look, recipe, rect, radii, at, axis, st.border, shade, mirror,
            );
            idx += 2;
            continue;
        }
        paint_one_layer_at::<POSITIONED>(cx, look, recipe, rect, radii, at, axis, st, layer);
        idx += 1;
    }
    if let Some(ring) = under.or(over) {
        paint_ring(cx, look, ring, rect, radii.radii());
    }
    st.ink
}

/// Motion-aware [`paint_part`] routing chassis layers onto `chassis_row`,
/// destination-state faded layers (`fade_mask`) onto `fade_row`, and the focus
/// ring onto `origin_row` (or `fade_row` when `ring_fade` is set).
#[cold]
#[inline(never)]
pub(crate) fn paint_part_styled(
    cx: &mut PaintCx<'_>,
    look: Look,
    part: PartDraw<'_>,
    chassis_row: Option<PropId>,
    fade_row: Option<PropId>,
    fade_mask: u8,
    ring_fade: bool,
) -> Token {
    let st = part.recipe.look(part.state);
    let (mut under, over) = match part.ring {
        Some(ring) if outside(ring) => (Some(ring), None),
        ring => (None, ring),
    };
    let ring_row = if ring_fade { fade_row } else { None };
    let faded = |idx: usize| fade_row.is_some() && idx < 8 && (fade_mask & (1u8 << idx)) != 0;
    let layers = st.layers;
    let mut idx = 0;
    while idx < layers.len() {
        let layer = &layers[idx];
        let target_row = if faded(idx) { fade_row } else { chassis_row };
        if matches!(*layer, Layer::Face(_))
            && let Some(ring) = under.take()
        {
            paint_ring_in(cx, ring_row, look, ring, part.rect, part.radii.radii());
        }
        // A mirrored pair is one record, so both its layers ride one row.
        if let Some((shade, mirror)) = mirrored_pair(layers, idx)
            && faded(idx) == faded(idx + 1)
        {
            if let Some(row) = target_row {
                cx.group(row, |cx| {
                    inner_pair(cx, look, &part, st.border, shade, mirror);
                });
            } else {
                inner_pair(cx, look, &part, st.border, shade, mirror);
            }
            idx += 2;
            continue;
        }
        if let Some(row) = target_row {
            cx.group(row, |cx| {
                paint_one_layer(cx, look, &part, st, layer);
            });
        } else {
            paint_one_layer(cx, look, &part, st, layer);
        }
        idx += 1;
    }
    if let Some(ring) = under.or(over) {
        paint_ring_in(cx, ring_row, look, ring, part.rect, part.radii.radii());
    }
    st.ink
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn paint_face(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    st: &StateLook,
    rect: [f32; 4],
    radii: QuadRadii,
    fill: Fill,
) {
    let border = (st.border != Token::Clear).then(|| Border {
        paint: look.paint(st.border),
        width: recipe.border_w,
    });
    match (fill, border) {
        (Fill::Gradient { angle, from, to }, None) => {
            cx.fill_rrect_gradient(rect, radii, look.paint(from), look.paint(to), angle);
        }
        (Fill::Gradient { angle, from, to }, Some(border)) => {
            let (from, to) = (look.paint(from), look.paint(to));
            cx.fill_rrect_gradient_bordered(rect, radii, from, to, angle, border);
        }
        (Fill::Flat(token), None) => cx.fill_rrect(rect, radii, look.paint(token)),
        (Fill::Flat(token), Some(border)) => {
            cx.fill_rrect_bordered(rect, radii, look.paint(token), border);
        }
    }
}

#[allow(clippy::inline_always, clippy::too_many_arguments)]
#[inline(always)]
fn paint_one_layer_at<const POSITIONED: bool>(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    rect: [f32; 4],
    radii: &Corners,
    at: Position,
    axis: Axis,
    st: &StateLook,
    layer: &Layer,
) {
    match *layer {
        Layer::Outer(shade) => cx.outer_shadow(rect, radii.packed(), shade.shadow(look)),
        Layer::Face(fill) => {
            paint_face(cx, look, recipe, st, rect, radii.packed(), fill);
        }
        Layer::Inner(shade) => {
            inner_at::<POSITIONED>(cx, look, recipe, rect, radii, at, axis, st.border, shade);
        }
        Layer::Ring { grow, width, token } => {
            ring_at(cx, look, rect, radii.radii(), grow, width, token);
        }
        Layer::Seam { token } => {
            if POSITIONED {
                seam_at(cx, look, recipe, rect, at, axis, token);
            }
        }
    }
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn paint_one_layer(
    cx: &mut PaintCx<'_>,
    look: Look,
    part: &PartDraw<'_>,
    st: &StateLook,
    layer: &Layer,
) {
    paint_one_layer_at::<true>(
        cx,
        look,
        part.recipe,
        part.rect,
        &part.radii,
        part.at,
        part.axis,
        st,
        layer,
    );
}

/// Draw the trailing seam at `First` and `Middle` only: one snapped, square
/// quad `seam_w` wide inside the trailing edge (right in a `Row`, bottom in a
/// `Column`).
#[inline]
fn seam_at(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    rect: [f32; 4],
    at: Position,
    axis: Axis,
    token: Token,
) {
    if !matches!(at, Position::First | Position::Middle) || recipe.seam_w <= 0.0 {
        return;
    }
    let [x0, y0, x1, y1] = rect;
    let w = recipe.seam_w;
    let sr = match axis {
        Axis::Row => [(x1 - w).max(x0), y0, x1, y1],
        Axis::Column => [x0, (y1 - w).max(y0), x1, y1],
    };
    if sr[0] < sr[2] && sr[1] < sr[3] {
        cx.fill_rect(sr, look.paint(token));
    }
}

/// Draw an inner shadow clipped inside the face (shrunk on the trailing edge
/// by `seam_w` at `First`/`Middle` when `POSITIONED`, and by `border_w` when bordered).
#[allow(clippy::too_many_arguments)]
#[inline]
fn inner_at<const POSITIONED: bool>(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    rect: [f32; 4],
    radii: &Corners,
    at: Position,
    axis: Axis,
    border: Token,
    shade: Shade,
) {
    if let Some((box_rect, box_radii)) =
        inner_box_at::<POSITIONED>(recipe, rect, radii, at, axis, border)
    {
        cx.inset_shadow(box_rect, box_radii, shade.shadow(look));
    }
}

/// Draw `shade` and its mirror in `mirror` (the inner shadow after it,
/// which [mirrors](Shade::mirrors) it) as one record, where [`inner_at`]
/// would draw them as two.
#[allow(clippy::too_many_arguments)]
#[inline]
fn inner_pair_at<const POSITIONED: bool>(
    cx: &mut PaintCx<'_>,
    look: Look,
    recipe: &Recipe,
    rect: [f32; 4],
    radii: &Corners,
    at: Position,
    axis: Axis,
    border: Token,
    shade: Shade,
    mirror: Token,
) {
    if let Some((box_rect, box_radii)) =
        inner_box_at::<POSITIONED>(recipe, rect, radii, at, axis, border)
    {
        cx.inset_shadow_pair(box_rect, box_radii, shade.shadow(look), look.paint(mirror));
    }
}

#[inline]
fn inner_pair(
    cx: &mut PaintCx<'_>,
    look: Look,
    part: &PartDraw<'_>,
    border: Token,
    shade: Shade,
    mirror: Token,
) {
    inner_pair_at::<true>(
        cx,
        look,
        part.recipe,
        part.rect,
        &part.radii,
        part.at,
        part.axis,
        border,
        shade,
        mirror,
    );
}

/// The face's padding box an inner shadow is cast in, and its radii: shrunk
/// on the trailing side by `seam_w` at `First`/`Middle` when `POSITIONED`, and
/// shrunk by the border when it draws one. Without a border the masked packed
/// radii are reused directly with no repack.
#[inline]
fn inner_box_at<const POSITIONED: bool>(
    recipe: &Recipe,
    rect: [f32; 4],
    radii: &Corners,
    at: Position,
    axis: Axis,
    border: Token,
) -> Option<([f32; 4], QuadRadii)> {
    let [x0, y0, mut x1, mut y1] = rect;
    if POSITIONED && matches!(at, Position::First | Position::Middle) && recipe.seam_w > 0.0 {
        match axis {
            Axis::Row => x1 -= recipe.seam_w,
            Axis::Column => y1 -= recipe.seam_w,
        }
    }
    let bordered = border != Token::Clear && recipe.border_w > 0.0;
    if !bordered {
        return (x0 < x1 && y0 < y1).then_some(([x0, y0, x1, y1], radii.packed()));
    }
    let inset = recipe.border_w;
    let box_rect = [x0 + inset, y0 + inset, x1 - inset, y1 - inset];
    if !(box_rect[0] < box_rect[2] && box_rect[1] < box_rect[3]) {
        return None;
    }
    let r = radii.radii();
    let shrink = |v: f32| if v > 0.0 { (v - inset).max(0.0) } else { 0.0 };
    let box_radii = CornerRadii {
        top_left: shrink(r.top_left),
        top_right: shrink(r.top_right),
        bottom_right: shrink(r.bottom_right),
        bottom_left: shrink(r.bottom_left),
    };
    Some((box_rect, QuadRadii::from_corners(box_radii)))
}

/// The inner shadow at `idx` and the colour of the one after it, when that
/// one [mirrors](Shade::mirrors) it: the pair draws as one record.
///
/// This is the rule [`paint_part`] pairs layers by, public so a scene that
/// records a part outside a window pairs as the interpreter does.
#[inline]
#[must_use]
pub fn mirrored_pair(layers: &[Layer], idx: usize) -> Option<(Shade, Token)> {
    match (layers.get(idx), layers.get(idx + 1)) {
        (Some(Layer::Inner(first)), Some(Layer::Inner(second))) if first.mirrors(second) => {
            Some((*first, second.token))
        }
        _ => None,
    }
}

fn paint_ring_in(
    cx: &mut PaintCx<'_>,
    row: Option<PropId>,
    look: Look,
    ring: &Recipe,
    rect: [f32; 4],
    radii: CornerRadii,
) {
    if let Some(row) = row {
        cx.group(row, |cx| paint_ring(cx, look, ring, rect, radii));
    } else {
        paint_ring(cx, look, ring, rect, radii);
    }
}

/// Whether every ring of the focus ring recipe `ring` lies wholly outside
/// its part (its width within its growth).
fn outside(ring: &Recipe) -> bool {
    ring.look(State::Idle)
        .layers
        .iter()
        .all(|layer| matches!(*layer, Layer::Ring { grow, width, .. } if width <= grow))
}

/// The focus ring recipe `ring`'s layers around a part of `rect` and
/// `radii`.
fn paint_ring(cx: &mut PaintCx<'_>, look: Look, ring: &Recipe, rect: [f32; 4], radii: CornerRadii) {
    for layer in ring.look(State::Idle).layers {
        if let Layer::Ring { grow, width, token } = *layer {
            ring_at(cx, look, rect, radii, grow, width, token);
        }
    }
}

/// A ring `width` wide whose outer edge is `grow` outside `rect`.
fn ring_at(
    cx: &mut PaintCx<'_>,
    look: Look,
    [x0, y0, x1, y1]: [f32; 4],
    radii: CornerRadii,
    grow: f32,
    width: f32,
    token: Token,
) {
    let rect = [x0 - grow, y0 - grow, x1 + grow, y1 + grow];
    // A rounded corner grows with the ring, as CSS's outline and the quad
    // shader's spread grow it; a square one stays square.
    let round = |r: f32| if r > 0.0 { (r + grow).max(0.0) } else { 0.0 };
    let radii = CornerRadii {
        top_left: round(radii.top_left),
        top_right: round(radii.top_right),
        bottom_right: round(radii.bottom_right),
        bottom_left: round(radii.bottom_left),
    };
    let border = Border {
        paint: look.paint(token),
        width,
    };
    cx.stroke_rrect(rect, radii, border);
}

/// The renderer's fidelity switch: whether chassis motion plays (`WM1`).
/// Gradients and inner shadows are always drawn (`R2a-n`).
pub mod fidelity {
    /// Whether chassis motion transitions and press scale play (`WM1`).
    pub const MOTION: bool = true;

    /// Whether overlay-band cue and ambient drift effects play (`WFX1`/`WFX2`).
    pub const EFFECTS: bool = true;

    /// Whether row-opacity ambient pulses ([`crate::fx::AmbientKind::Pulse`])
    /// play: gated off until R5 dirty-subtree row resolve (`w-design` ruling 10).
    pub const AMBIENT_PULSES: bool = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe;
    use crate::{Component, Ui, Widget, WidgetProps};
    use kui_core::layout::Size;
    use kui_core::node::{CatalogId, MountSpec, NodeKind};
    use kui_core::phase::{Body, Config, MeasureCx, Phases, Rd, lane};
    use kui_records::{FrameDelta, QuadRec, QuadVariant};

    #[test]
    fn corners_run_matches_from_corners_for_all_positions_and_axes() {
        let samples = [
            CornerRadii::all(12.0),
            CornerRadii::all(13.0),
            CornerRadii {
                top_left: 2.5,
                top_right: 5.0,
                bottom_right: 7.5,
                bottom_left: 10.0,
            },
            CornerRadii::ZERO,
        ];
        let masks: [(Position, Axis, [bool; 4]); 8] = [
            (Position::Only, Axis::Row, [true, true, true, true]),
            (Position::Only, Axis::Column, [true, true, true, true]),
            (Position::First, Axis::Row, [true, false, false, true]),
            (Position::Last, Axis::Row, [false, true, true, false]),
            (Position::First, Axis::Column, [true, true, false, false]),
            (Position::Last, Axis::Column, [false, false, true, true]),
            (Position::Middle, Axis::Row, [false, false, false, false]),
            (Position::Middle, Axis::Column, [false, false, false, false]),
        ];
        for r in samples {
            let corners = Corners::new(r);
            for (pos, axis, [tl, tr, br, bl]) in masks {
                let got = corners.run(pos, axis);
                let want = CornerRadii {
                    top_left: if tl { r.top_left } else { 0.0 },
                    top_right: if tr { r.top_right } else { 0.0 },
                    bottom_right: if br { r.bottom_right } else { 0.0 },
                    bottom_left: if bl { r.bottom_left } else { 0.0 },
                };
                assert_eq!(got.radii(), want, "r={r:?} pos={pos:?} axis={axis:?}");
                assert_eq!(
                    got.packed(),
                    QuadRadii::from_corners(want),
                    "packed r={r:?} pos={pos:?} axis={axis:?}"
                );
            }
        }
    }

    #[test]
    fn paint_part_styled_uses_masked_radii_seam_shrink_and_square_middle_ring() {
        static LAYOUT: Layout = Layout::NONE;
        static RECIPE: Recipe = Recipe {
            radius: Corners::new(CornerRadii {
                top_left: 6.0,
                top_right: 8.0,
                bottom_right: 10.0,
                bottom_left: 12.0,
            }),
            border_w: 0.0,
            seam_w: 2.0,
            states: [StateLook {
                border: Token::Clear,
                ink: Token::TextStrong,
                layers: &[
                    Layer::Face(Fill::Flat(Token::RaiseHi)),
                    Layer::Inner(Shade::new(1.0, 2.0, 2.0, Token::ShadowInsetDark)),
                    Layer::Seam {
                        token: Token::KeySeam,
                    },
                ],
            }; STATES],
            layout: &LAYOUT,
            press: Press::NONE,
            motion: [Transition::INSTANT; MOTIONS],
        };
        static RING: Recipe = Recipe::ring(&[Layer::Ring {
            grow: 0.0,
            width: 2.0,
            token: Token::Accent,
        }]);

        #[derive(Clone, Copy, PartialEq)]
        struct StyledSwatch(Position, Axis, bool);
        struct StyledBody;
        impl Body for StyledBody {
            fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
                cx.constraints().constrain(Size::new(80.0, 30.0))
            }

            fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
                let w = rd.widget::<StyledSwatch>();
                let size = cx.size();
                let draw = PartDraw::new(&RECIPE, State::Idle, [0.0, 0.0, size.width, size.height])
                    .run(w.0, w.1)
                    .ring(Some(&RING));
                let chassis = cx.row(0);
                let fade = cx.row(1);
                let _ = paint_part_styled(cx, w.look, draw, chassis, fade, 0b010, w.2);
            }
        }
        impl Widget for StyledSwatch {
            type Body = StyledBody;
            fn spec(&self) -> MountSpec {
                let ch = Part::GROUP_SEGMENT.chassis();
                MountSpec {
                    reserve: ch.reserve,
                    rows: ch.rows,
                    ..MountSpec::new(NodeKind::of(CatalogId::TEST, 240)).segment(ch.segment)
                }
            }
            fn make() -> StyledBody {
                StyledBody
            }
        }
        #[derive(PartialEq)]
        struct One(Position, Axis, bool);
        impl Component for One {
            fn view(&self, ui: &mut Ui<'_>) {
                ui.add(StyledSwatch(self.0, self.1, self.2));
            }
        }

        let run = |pos: Position, axis: Axis, ring_fade: bool| -> Vec<QuadRec> {
            let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
            unrooted.set_viewport(80, 30, 1.0);
            let themes = probe::THEME.install(&mut unrooted.lease());
            let mut phases = unrooted.root(themes.root(One(pos, axis, ring_fade)));
            let mut delta = FrameDelta::new();
            phases.frame(true, &mut delta);
            delta
                .segments()
                .iter()
                .flat_map(|s| delta.runs_of(s).iter())
                .filter_map(|r| delta.run_records::<QuadRec>(r))
                .flatten()
                .copied()
                .collect()
        };

        // First in Row: face(tl/bl kept), inner(shrunk right by seam_w=2), seam(right 2pt), ring(tl/bl kept).
        let first_row = run(Position::First, Axis::Row, false);
        assert_eq!(first_row.len(), 4);
        assert_eq!(first_row[0].radii_f32(), [6.0, 0.0, 0.0, 12.0]);
        assert_eq!(first_row[1].variant(), Some(QuadVariant::InsetShadow));
        assert_eq!(first_row[1].rect, [0.0, 0.0, 78.0, 30.0]);
        assert_eq!(first_row[1].radii_f32(), [6.0, 0.0, 0.0, 12.0]);
        assert_eq!(first_row[2].rect, [78.0, 0.0, 80.0, 30.0]);
        assert_eq!(first_row[2].radii_f32(), [0.0; 4]);
        assert_eq!(first_row[3].radii_f32(), [6.0, 0.0, 0.0, 12.0]);

        // Middle in Row (including ring_fade=true): all corners square, including the flush SEGMENT_RING!
        for ring_fade in [false, true] {
            let mid_row = run(Position::Middle, Axis::Row, ring_fade);
            assert_eq!(mid_row.len(), 4);
            for q in &mid_row {
                assert_eq!(q.radii_f32(), [0.0; 4], "Middle corners must be square");
            }
            assert_eq!(mid_row[1].rect, [0.0, 0.0, 78.0, 30.0]);
        }

        // Last in Column: no seam, unshrunk inner, bottom corners kept.
        let last_col = run(Position::Last, Axis::Column, true);
        assert_eq!(last_col.len(), 3, "Last omits Seam");
        assert_eq!(last_col[0].radii_f32(), [0.0, 0.0, 10.0, 12.0]);
        assert_eq!(last_col[1].rect, [0.0, 0.0, 80.0, 30.0]);
        assert_eq!(last_col[1].radii_f32(), [0.0, 0.0, 10.0, 12.0]);
        assert_eq!(last_col[2].radii_f32(), [0.0, 0.0, 10.0, 12.0]);
    }
}
