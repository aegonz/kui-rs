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
//! **Fidelity.** Until the renderer draws gradients and inner shadows,
//! [`paint_part`] draws a face flat at its gradient's first stop and
//! skips inner shadows (catch-lines are sigma-0 inner shadows); outer
//! shadows, borders and the focus ring are drawn. Until motion is played,
//! nothing moves: every change is instant, and the press's scale (which
//! rides the chassis row's affine, never a re-record) is not drawn. Both
//! switches live here ([`fidelity`]); no widget changes when they turn
//! on.
//!
//! **Reserves.** Each part has a compile-time cap ([`Part::cap`]): the
//! most records any state of any built-in feel draws for it. A widget
//! reserves its parts' caps at mount, so a state, finish or feel change
//! never grows a buffer, and [`Feel::fits`] refuses a feel over a cap.
//!
//! RUBBER's values are the design prototype's Soft Rubber
//! (`design-prototype.html`, its lines 1284-1560) and its
//! Primary dome (lines 170-185). A shadow's sigma is half the CSS blur.

use kui_core::layout::{EdgeInsets, Size};
use kui_core::node::{RecordReserve, SegmentSpec};
use kui_core::paint::{Border, CornerRadii, Shadow};
use kui_core::phase::PaintCx;
use kui_records::KindId;

use crate::look::Look;
use crate::theme::Token;

/// A piece of a control or surface a feel gives a recipe for.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    /// A standalone key: a button.
    Key,
    /// The focus ring around a standalone control (the prototype's
    /// `outline: 2px; outline-offset: 2px`, :1859): drawn when the control
    /// has focus by the keyboard.
    FocusRing,
    /// Depth-0 deck surface (`Token::Bg`, no shadows).
    Deck,
    /// Depth-−2 recessed bay surface (`Token::Bay`, `PressRim`, inner shadows).
    Bay,
    /// Depth-+1 raised slab surface (outer drop/lift, `RaiseHi`→`RaiseLo`, `RaiseRim`).
    Raised,
    /// Depth-+2 floating panel surface (deep/tight drop, `FloatHi`→`FloatLo`, `FloatRim`).
    Float,
}

/// How many parts there are.
pub const PARTS: usize = 6;

impl Part {
    /// Every part, in order.
    pub const ALL: [Self; PARTS] = [
        Self::Key,
        Self::FocusRing,
        Self::Deck,
        Self::Bay,
        Self::Raised,
        Self::Float,
    ];

    /// The most records a recipe of this part may draw in one state: the
    /// largest list any state of any built-in feel draws. A widget
    /// reserves it at mount; [`Feel::fits`] refuses a feel over it.
    pub const fn cap(self) -> u32 {
        match self {
            // Rubber's idle key: drop, lift, face, two inner shadows.
            Self::Key => 5,
            Self::FocusRing | Self::Deck => 1,
            // Bay: face + two inner shadows.
            Self::Bay => 3,
            // Raised slab and Float: two outer shadows, face, inner catchlight.
            Self::Raised | Self::Float => 4,
        }
    }

    /// Mount facts for a node whose chassis draws this part: its record
    /// reserve, owned row count, and segment settings.
    ///
    /// Interactive parts ([`Self::Key`]) include [`Self::FocusRing`] in their
    /// base reserve. Chassis rows stay `0` and `segment.root` stays `false`
    /// until motion (`WM1`) turns chassis rows on.
    #[must_use]
    pub const fn chassis(self) -> ChassisSpec {
        let quads = match self {
            Self::Key => Self::Key.cap() + Self::FocusRing.cap(),
            Self::FocusRing | Self::Deck | Self::Bay | Self::Raised | Self::Float => self.cap(),
        };
        ChassisSpec {
            reserve: RecordReserve::NONE.records(KindId::Quad, quads),
            rows: 0,
            segment: SegmentSpec {
                overlay: false,
                root: false,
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
    /// Base record reserve for this part's chassis (and [`Part::FocusRing`]
    /// for interactive parts).
    pub reserve: RecordReserve,
    /// Number of owned rows reserved for the chassis itself (`0` until motion
    /// turns chassis rows on).
    pub rows: u8,
    /// Segment placement (`overlay` / `root`) for the chassis node.
    pub segment: SegmentSpec,
}

/// A recipe's finish: the colour family a control takes within a feel.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Finish {
    /// The neutral rubber or metal of the feel.
    #[default]
    Neutral,
    /// The solid accent dome: a form's submit.
    Primary,
    /// The tinted emerald key (buy, accept).
    SmokedEmerald,
    /// The tinted crimson key (sell, deny, a guarded destructive key).
    SmokedCrimson,
}

/// How many finishes there are.
pub const FINISHES: usize = 4;

impl Finish {
    /// Every finish, in order.
    pub const ALL: [Self; FINISHES] = [
        Self::Neutral,
        Self::Primary,
        Self::SmokedEmerald,
        Self::SmokedCrimson,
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
    /// The disabled look on a control that still takes the click (an exec
    /// pad that flashes the risk readout).
    Blocked,
}

/// How many states there are.
pub const STATES: usize = 6;

impl State {
    /// Every state, in order.
    pub const ALL: [Self; STATES] = [
        Self::Idle,
        Self::Hover,
        Self::Pressed,
        Self::Selected,
        Self::Disabled,
        Self::Blocked,
    ];
}

/// A shadow, as a recipe gives it: an offset, a blur and a spread in
/// points, and its colour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shade {
    /// Its offset right.
    pub dx: f32,
    /// Its offset down.
    pub dy: f32,
    /// Its blur: half the CSS blur radius.
    pub sigma: f32,
    /// How far it grows (negative: shrinks) before the blur.
    pub spread: f32,
    /// Its colour.
    pub token: Token,
}

impl Shade {
    /// A shadow offset by (`dx`, `dy`) with blur `sigma`.
    pub const fn new(dx: f32, dy: f32, sigma: f32, token: Token) -> Self {
        Self {
            dx,
            dy,
            sigma,
            spread: 0.0,
            token,
        }
    }

    /// This shadow with spread `spread`.
    pub const fn spread(mut self, spread: f32) -> Self {
        self.spread = spread;
        self
    }

    fn shadow(self, look: Look) -> Shadow {
        Shadow {
            paint: look.paint(self.token),
            offset: [self.dx, self.dy],
            sigma: self.sigma,
            spread: self.spread,
        }
    }
}

/// A face's fill.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fill {
    /// One colour.
    Flat(Token),
    /// A linear gradient at `angle` degrees (CSS's: 180 is top to
    /// bottom), from `from` to `to`. Two stops: the end colour rides the
    /// record's `aux` word.
    Gradient {
        /// Its angle, in CSS degrees.
        angle: f32,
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
}

/// What a recipe draws in one state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StateLook {
    /// The border's colour: [`Token::Clear`] for none (rubber's 1 pt
    /// transparent border).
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

/// A transition's easing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Curve {
    /// Constant speed.
    Linear,
    /// CSS's `ease`.
    Ease,
    /// A cubic Bézier, as CSS's `cubic-bezier(x1, y1, x2, y2)`.
    Bezier([f32; 4]),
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
    /// The row's scale (and move) eases back from the press.
    Scale,
    /// The ink eases.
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
    /// The ink changing.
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
    pub radius: CornerRadii,
    /// Its border's width, the same in every state, so a state change
    /// moves no footprint. An inner shadow's rect is the face shrunk by
    /// it.
    pub border_w: f32,
    /// What each state draws, by [`State`].
    pub states: [StateLook; STATES],
    /// Its room, shared by the part's finishes.
    pub layout: &'static Layout,
    /// What a press does.
    pub press: Press,
    /// Its motions, by [`Motion`]. None is played yet.
    pub motion: [Transition; MOTIONS],
}

impl Recipe {
    /// What state `state` draws.
    pub const fn look(&self, state: State) -> &StateLook {
        &self.states[state as usize]
    }

    /// The most layers any of its states draws.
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

/// A feel: a recipe for each part and finish.
///
/// An app makes its own from a built-in one, in a `static` so each recipe
/// and the feel keep one address (scopes compare them by pointer):
///
/// ```
/// use kui_widgets::feel::{Finish, Part, Recipe};
/// use kui_widgets::Feel;
///
/// static SQUARE_KEY: Recipe = Recipe {
///     radius: kui_core::paint::CornerRadii::ZERO,
///     ..*Feel::RUBBER.recipe(Part::Key, Finish::Neutral)
/// };
/// static SQUARE: Feel = Feel::RUBBER.derive("Square").with(Part::Key, Finish::Neutral, &SQUARE_KEY);
/// assert!(SQUARE.fits());
/// ```
///
/// Its table is private, so a part added later takes the base feel's
/// recipes and no app's feel stops building.
#[derive(Debug)]
pub struct Feel {
    /// Its name.
    pub name: &'static str,
    recipes: [[&'static Recipe; FINISHES]; PARTS],
    scroll: ScrollMetrics,
}

impl Feel {
    /// Part `part`'s recipe in finish `finish`.
    pub const fn recipe(&self, part: Part, finish: Finish) -> &'static Recipe {
        self.recipes[part as usize][finish as usize]
    }

    /// Scrollbar geometry metrics for this feel.
    pub const fn scroll_metrics(&self) -> ScrollMetrics {
        self.scroll
    }

    /// A feel named `name` with this one's recipes and scrollbar metrics, to
    /// change with [`Self::with`], [`Self::part`], and
    /// [`Self::with_scroll_metrics`].
    pub const fn derive(&self, name: &'static str) -> Self {
        Self {
            name,
            recipes: self.recipes,
            scroll: self.scroll,
        }
    }

    /// This feel with `metrics` for its scrollbars.
    #[must_use]
    pub const fn with_scroll_metrics(mut self, metrics: ScrollMetrics) -> Self {
        self.scroll = metrics;
        self
    }

    /// This feel with `recipe` for part `part` in finish `finish`.
    #[must_use]
    pub const fn with(mut self, part: Part, finish: Finish, recipe: &'static Recipe) -> Self {
        self.recipes[part as usize][finish as usize] = recipe;
        self
    }

    /// This feel with `recipe` for part `part` in every finish.
    #[must_use]
    pub const fn part(mut self, part: Part, recipe: &'static Recipe) -> Self {
        self.recipes[part as usize] = [recipe; FINISHES];
        self
    }

    /// Whether every recipe stays within its part's cap
    /// ([`Part::cap`]), a part's finishes share one layout, a focus ring's
    /// recipe draws rings only, and scrollbar metrics are finite and positive.
    /// A feel that does not is refused: a built-in one does not compile, and
    /// [`crate::Theme::install`] stops on an app's.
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
        let mut p = 0;
        while p < PARTS {
            let part = Part::ALL[p];
            let first = self.recipes[p][0].layout;
            let mut f = 0;
            while f < FINISHES {
                let recipe = self.recipes[p][f];
                if recipe.most_layers() > part.cap() as usize
                    || !same_layout(recipe.layout, first)
                    || (matches!(part, Part::FocusRing) && !rings_only(recipe))
                {
                    return false;
                }
                f += 1;
            }
            p += 1;
        }
        true
    }
}

/// Whether every state of `recipe` draws rings only.
const fn rings_only(recipe: &Recipe) -> bool {
    let mut s = 0;
    while s < STATES {
        let layers = recipe.states[s].layers;
        let mut l = 0;
        while l < layers.len() {
            if !matches!(layers[l], Layer::Ring { .. }) {
                return false;
            }
            l += 1;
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
}

impl<'r> PartDraw<'r> {
    /// `recipe` in `state` over `rect`, the part's box in the node's local
    /// points, with no focus ring.
    pub const fn new(recipe: &'r Recipe, state: State, rect: [f32; 4]) -> Self {
        Self {
            recipe,
            state,
            rect,
            ring: None,
        }
    }

    /// With the focus ring recipe `ring` around it (`None`: no ring).
    pub const fn ring(mut self, ring: Option<&'r Recipe>) -> Self {
        self.ring = ring;
        self
    }
}

/// Draw `part`, its tokens resolved through `look`. Returns the state's
/// ink, for the part's label.
///
/// Layers are drawn in the recipe's order. A ring that lies wholly
/// outside the part is drawn just before the face, so the face covers
/// where a snapped ring and face meet; one that reaches into the part is
/// drawn after every layer, so the face does not hide it.
pub fn paint_part(cx: &mut PaintCx<'_>, look: Look, part: PartDraw<'_>) -> Token {
    let PartDraw {
        recipe,
        state,
        rect,
        ring,
    } = part;
    let st = recipe.look(state);
    let radii = recipe.radius;
    let (mut under, over) = match ring {
        Some(ring) if outside(ring) => (Some(ring), None),
        ring => (None, ring),
    };
    for layer in st.layers {
        match *layer {
            Layer::Outer(shade) => cx.outer_shadow(rect, radii, shade.shadow(look)),
            Layer::Face(fill) => {
                if let Some(ring) = under.take() {
                    paint_ring(cx, look, ring, rect, radii);
                }
                let fill = look.paint(fidelity::face(fill));
                if st.border == Token::Clear {
                    cx.fill_rrect(rect, radii, fill);
                } else {
                    let border = Border {
                        paint: look.paint(st.border),
                        width: recipe.border_w,
                    };
                    cx.fill_rrect_bordered(rect, radii, fill, border);
                }
            }
            Layer::Inner(shade) => fidelity::inner(cx, look, recipe, rect, shade),
            Layer::Ring { grow, width, token } => {
                ring_at(cx, look, rect, radii, grow, width, token);
            }
        }
    }
    if let Some(ring) = under.or(over) {
        paint_ring(cx, look, ring, rect, radii);
    }
    st.ink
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

/// The renderer's fidelity: faces flat and no inner shadows until it
/// draws gradients and inner shadows. Turning it on changes these two
/// functions and no widget.
pub mod fidelity {
    use kui_core::phase::PaintCx;

    use super::{Fill, Recipe, Shade};
    use crate::look::Look;
    use crate::theme::Token;

    /// Whether inner shadows are drawn: not yet.
    pub const INNER_SHADOWS: bool = false;

    /// Whether faces draw their gradients: not yet; a gradient is drawn
    /// flat at its first stop.
    pub const GRADIENTS: bool = false;

    /// The token a face fills with.
    pub(crate) const fn face(fill: Fill) -> Token {
        match fill {
            Fill::Flat(token) | Fill::Gradient { from: token, .. } => token,
        }
    }

    /// An inner shadow: none yet. Once the renderer draws them, it is
    /// drawn in the face shrunk by the recipe's border.
    pub(crate) const fn inner(
        _cx: &mut PaintCx<'_>,
        _look: Look,
        _recipe: &Recipe,
        _rect: [f32; 4],
        _shade: Shade,
    ) {
    }
}

/// A standalone key's room: 12 pt across and 6 pt down (the prototype's
/// most common `px-3 py-1.5` on `.kui-btn`), at least 30 pt square (the
/// rubber key's class, :1305).
static KEY_LAYOUT: Layout = Layout {
    insets: EdgeInsets {
        top: 6.0,
        right: 12.0,
        bottom: 6.0,
        left: 12.0,
    },
    min: Size::new(30.0, 30.0),
};

/// A ring takes no room: it is drawn outside its control.
static RING_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

/// Rubber's spring-back curve (:1310).
const SPRING: Curve = Curve::Bezier([0.22, 1.0, 0.36, 1.0]);

/// The rubber key's motions (Soft Rubber): press-in instant; release
/// springs the scale back over 150 ms; hover flips; the ink eases 130 ms;
/// selection is instant.
const KEY_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 150,
        curve: SPRING,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 130,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// The Primary dome's motions (the base `.kui-btn` transition, :144):
/// its scale springs back over 110 ms and its ink eases 120 ms.
const DOME_MOTION: [Transition; MOTIONS] = [
    Transition::INSTANT,
    Transition {
        ms: 110,
        curve: SPRING,
        sweep: Sweep::Scale,
    },
    Transition::INSTANT,
    Transition {
        ms: 120,
        curve: Curve::Ease,
        sweep: Sweep::Ink,
    },
    Transition::INSTANT,
];

/// Rubber's recessed interlock (Soft Rubber): every control's disabled
/// and blocked look.
const INTERLOCK: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: 155.0,
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(2.5, 3.5, 3.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-1.5, -1.5, 2.0, Token::ShadowInsetLight)),
];

/// The rubber key held down (Soft Rubber): depth only.
const KEY_PRESSED: &[Layer] = &[
    Layer::Face(Fill::Gradient {
        angle: 145.0,
        from: Token::PressHi,
        to: Token::PressLo,
    }),
    Layer::Inner(Shade::new(5.0, 6.0, 6.5, Token::ShadowInsetDark)),
    Layer::Inner(Shade::new(-3.5, -3.5, 4.0, Token::ShadowInsetLight)),
];

/// Rubber's neutral key (prototype :1305-1338), radius 13, its
/// 1 pt border transparent.
static RUBBER_KEY: Recipe = Recipe {
    radius: CornerRadii::all(13.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(5.0, 6.0, 7.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-3.5, -3.5, 4.5, Token::RubLift)),
                Layer::Face(Fill::Gradient {
                    angle: 145.0,
                    from: Token::RubFaceHi,
                    to: Token::RubFaceLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::RubLift)),
                Layer::Inner(Shade::new(-1.5, -1.5, 1.5, Token::RubShade)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: &[
                Layer::Outer(Shade::new(6.0, 7.0, 8.0, Token::ShadowDrop)),
                Layer::Outer(Shade::new(-4.0, -4.0, 5.0, Token::RubLift)),
                Layer::Face(Fill::Gradient {
                    angle: 145.0,
                    from: Token::RaiseHoverHi,
                    to: Token::RaiseLo,
                }),
                Layer::Inner(Shade::new(1.5, 1.5, 1.5, Token::RubLift)),
            ],
        },
        StateLook {
            border: Token::Clear,
            ink: Token::TextStrong,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::Accent,
            layers: KEY_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.982,
        dy: 0.0,
    },
    motion: KEY_MOTION,
};

/// The dome's idle and hover shadows: its glow, then its drop.
const DOME_GLOW: Shade = Shade::new(0.0, 8.0, 10.0, Token::AccentGlow).spread(-4.0);
const DOME_DROP: Shade = Shade::new(3.0, 5.0, 6.0, Token::ShadowDrop);
/// Its catch-light (`inset 0 1px 1px`).
const DOME_LIGHT: Shade = Shade::new(0.0, 1.0, 0.5, Token::PrimaryLight);

/// The solid Persimmon dome (prototype :170-185), radius 13 under rubber,
/// two gradient stops where the prototype has three. Hover and press
/// bake the prototype's `brightness(1.06)` and `brightness(0.94)` into
/// their face tokens. Disabled is the rubber interlock (Soft Rubber:
/// every control).
static RUBBER_DOME: Recipe = Recipe {
    radius: CornerRadii::all(13.0),
    border_w: 1.0,
    states: [
        StateLook {
            border: Token::PrimaryRim,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: 160.0,
                    from: Token::AccentHi,
                    to: Token::AccentLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimHover,
            ink: Token::AccentInk,
            layers: &[
                Layer::Outer(DOME_GLOW),
                Layer::Outer(DOME_DROP),
                Layer::Face(Fill::Gradient {
                    angle: 160.0,
                    from: Token::PrimaryHovHi,
                    to: Token::PrimaryHovLo,
                }),
                Layer::Inner(DOME_LIGHT),
            ],
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
        },
        StateLook {
            border: Token::PrimaryRimPress,
            ink: Token::AccentInk,
            layers: DOME_PRESSED,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
        StateLook {
            border: Token::Clear,
            ink: Token::MutedDim,
            layers: INTERLOCK,
        },
    ],
    layout: &KEY_LAYOUT,
    press: Press {
        scale: 0.99,
        dy: 1.5,
    },
    motion: DOME_MOTION,
};

/// The dome held down: a close glow, the darker face, a deep inset.
const DOME_PRESSED: &[Layer] = &[
    Layer::Outer(Shade::new(0.0, 0.0, 7.0, Token::AccentGlow)),
    Layer::Face(Fill::Gradient {
        angle: 160.0,
        from: Token::PrimaryPrsHi,
        to: Token::PrimaryPrsLo,
    }),
    Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::PrimaryInset)),
];

/// The standalone focus ring (Soft Rubber): 2 pt of `Accent` from 2 to
/// 4 pt outside the control. No glow, no gap ring.
const RING_LAYERS: &[Layer] = &[Layer::Ring {
    grow: 4.0,
    width: 2.0,
    token: Token::Accent,
}];

const RING_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Accent,
    layers: RING_LAYERS,
};

static FOCUS_RING: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [RING_LOOK; STATES],
    layout: &RING_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Deck takes no default padding or minimum size.
static DECK_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

/// A recessed bay's default room: 8 pt insets.
static BAY_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(8.0),
    min: Size::ZERO,
};

/// A raised slab's default room: 12 pt insets.
static RAISED_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

/// A floating panel's default room: 12 pt insets.
static FLOAT_LAYOUT: Layout = Layout {
    insets: EdgeInsets::all(12.0),
    min: Size::ZERO,
};

const DECK_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Text,
    layers: &[Layer::Face(Fill::Flat(Token::Bg))],
};

/// Depth-0 deck panel: flat `Bg`, square corners, no border or shadow.
static RUBBER_DECK: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [DECK_LOOK; STATES],
    layout: &DECK_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const BAY_LOOK: StateLook = StateLook {
    border: Token::PressRim,
    ink: Token::Text,
    layers: &[
        Layer::Face(Fill::Flat(Token::Bay)),
        Layer::Inner(Shade::new(3.0, 4.0, 5.0, Token::ShadowInsetDark)),
        Layer::Inner(Shade::new(-1.0, -1.0, 1.5, Token::ShadowInsetLight)),
    ],
};

/// Depth-−2 recessed bay (w-design §6, Soft Rubber wells): `Bay` face with
/// 1 pt `PressRim` border and two inner shadows.
static RUBBER_BAY: Recipe = Recipe {
    radius: CornerRadii::all(10.0),
    border_w: 1.0,
    states: [BAY_LOOK; STATES],
    layout: &BAY_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const RAISED_LOOK: StateLook = StateLook {
    border: Token::RaiseRim,
    ink: Token::Text,
    layers: &[
        Layer::Outer(Shade::new(5.0, 7.0, 8.0, Token::ShadowDrop)),
        Layer::Outer(Shade::new(-1.5, -1.5, 2.5, Token::ShadowLift)),
        Layer::Face(Fill::Gradient {
            angle: 145.0,
            from: Token::RaiseHi,
            to: Token::RaiseLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::RaiseRim)),
    ],
};

/// Depth-+1 raised slab (w-design §6, Soft Rubber §2): drop/lift shadows,
/// 145° `RaiseHi`→`RaiseLo` face with 1 pt `RaiseRim` border and catchlight.
static RUBBER_RAISED: Recipe = Recipe {
    radius: CornerRadii::all(12.0),
    border_w: 1.0,
    states: [RAISED_LOOK; STATES],
    layout: &RAISED_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

const FLOAT_LOOK: StateLook = StateLook {
    border: Token::FloatRim,
    ink: Token::Text,
    layers: &[
        Layer::Outer(Shade::new(0.0, 24.0, 25.0, Token::FloatShadowDeep).spread(-10.0)),
        Layer::Outer(Shade::new(0.0, 4.0, 6.0, Token::FloatShadowTight)),
        Layer::Face(Fill::Gradient {
            angle: 155.0,
            from: Token::FloatHi,
            to: Token::FloatLo,
        }),
        Layer::Inner(Shade::new(0.0, 1.0, 0.0, Token::FloatRim)),
    ],
};

/// Depth-+2 float surface (w-design §6, Soft Rubber §1 float ruling): deep drop
/// `(0, 24, σ25, −10)`, tight drop `(0, 4, σ6)`, 155° `FloatHi`→`FloatLo` face
/// with 1 pt `FloatRim` border and catchlight.
static RUBBER_FLOAT: Recipe = Recipe {
    radius: CornerRadii::all(14.0),
    border_w: 1.0,
    states: [FLOAT_LOOK; STATES],
    layout: &FLOAT_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; MOTIONS],
};

/// Soft Rubber's default scrollbar metrics: 6 pt pill track/thumb inset 2 pt
/// from the port edge (10 pt total strip) with a 24 pt minimum thumb length.
const RUBBER_SCROLL_METRICS: ScrollMetrics = ScrollMetrics {
    thickness: 6.0,
    inset: 2.0,
    min_thumb: 24.0,
};

/// Soft Rubber's recipes. A static, as each recipe is, so a recipe has one
/// address: scopes compare recipes by pointer.
static RUBBER: Feel = Feel {
    name: "Soft Rubber",
    recipes: [
        [&RUBBER_KEY, &RUBBER_DOME, &RUBBER_KEY, &RUBBER_KEY],
        [&FOCUS_RING; FINISHES],
        [&RUBBER_DECK; FINISHES],
        [&RUBBER_BAY; FINISHES],
        [&RUBBER_RAISED; FINISHES],
        [&RUBBER_FLOAT; FINISHES],
    ],
    scroll: RUBBER_SCROLL_METRICS,
};

impl Feel {
    /// Soft Rubber, the tactile material. The Smoked finishes draw the
    /// neutral key until they have recipes of their own.
    pub const RUBBER: &'static Self = &RUBBER;
}

const _: () = assert!(Feel::RUBBER.fits(), "RUBBER stays within its parts' caps");
