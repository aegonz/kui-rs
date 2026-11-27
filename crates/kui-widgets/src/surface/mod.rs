//! [`Surface`]: themed elevation panel wrapper (`Deck`, `Bay`, `Raised`,
//! `Float`) drawn from the active [`crate::Feel`].

use kui_core::layout::{EdgeInsets, Padding, Size};
use kui_core::node::{MountSpec, RecordReserve};
use kui_core::phase::{Body, MeasureCx, PaintCx, PlaceCx, Rd, lane};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::WidgetProps;

/// Reserve across all four [`Elevation`] chassis specs so switching elevation
/// in place never crosses a segment size class or remounts.
const RESERVE: RecordReserve = Part::Deck
    .chassis()
    .reserve
    .max(Part::Bay.chassis().reserve)
    .max(Part::Raised.chassis().reserve)
    .max(Part::Float.chassis().reserve);

const fn max_u8(a: u8, b: u8) -> u8 {
    if a > b { a } else { b }
}

/// Owned chassis row count across all four [`Elevation`] parts so switching
/// elevation in place keeps mount flags invariant when motion adds rows.
const ROWS: u8 = max_u8(
    max_u8(Part::Deck.chassis().rows, Part::Bay.chassis().rows),
    max_u8(Part::Raised.chassis().rows, Part::Float.chassis().rows),
);

/// A panel's elevation in the theme's depth hierarchy (w-design §6, ADR-055).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Elevation {
    /// Depth 0: flat deck (`Part::Deck`, `Token::Bg`).
    Deck,
    /// Depth −2: recessed bay (`Part::Bay`, `Token::Bay` with `PressRim` and
    /// inset depth).
    Bay,
    /// Depth +1: raised slab (`Part::Raised`, outer drop/lift with `RaiseHi`
    /// face and `RaiseRim` border).
    #[default]
    Raised,
    /// Depth +2: floating panel/popover (`Part::Float`, deep/tight drop with
    /// `FloatHi` face and `FloatRim` border).
    Float,
}

impl Elevation {
    /// Every elevation, in order.
    pub const ALL: [Self; 4] = [Self::Deck, Self::Bay, Self::Raised, Self::Float];

    /// The feel [`Part`] this elevation draws from.
    #[must_use]
    pub const fn part(self) -> Part {
        match self {
            Self::Deck => Part::Deck,
            Self::Bay => Part::Bay,
            Self::Raised => Part::Raised,
            Self::Float => Part::Float,
        }
    }
}

/// A themed panel wrapper named with [`crate::Ui::surface`].
///
/// Its chassis (corner radii, border, outer/inner shadows and fill) and its
/// default padding and minimum size come from its [`Elevation`]'s [`Part`] in
/// the active [`crate::Feel`], resolved through the node's [`crate::Look`].
/// Because the surface is the parent node of its children, its chassis paints
/// behind them in tree order; a scheme switch updates it through the palette
/// without re-recording, and a feel switch repaints only the surfaces whose
/// part recipe changed.
///
/// ```
/// use kui_core::layout::EdgeInsets;
/// use kui_widgets::{Elevation, Surface};
///
/// assert_eq!(Surface::raised().elevation, Elevation::Raised);
/// assert_eq!(Surface::bay().padding(EdgeInsets::all(16.0)).padding, Some(EdgeInsets::all(16.0)));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Surface {
    /// Which elevation recipe this surface draws.
    pub elevation: Elevation,
    /// Optional padding override; `None` uses the feel's [`crate::feel::Layout::insets`].
    pub padding: Option<EdgeInsets>,
}

impl Surface {
    /// A surface at `elevation`, using the feel's layout insets.
    #[must_use]
    pub const fn new(elevation: Elevation) -> Self {
        Self {
            elevation,
            padding: None,
        }
    }

    /// A depth-0 deck surface ([`Elevation::Deck`]), drawing a flat deck quad
    /// (`Token::Bg`): the window's ground, which [`crate::AppRoot`] names under
    /// an app's view (the window's clear colour is fixed when it opens, so it
    /// does not follow a scheme switch), or a deck-coloured region nested
    /// inside another surface.
    #[must_use]
    pub const fn deck() -> Self {
        Self::new(Elevation::Deck)
    }

    /// A depth-−2 recessed bay surface ([`Elevation::Bay`]).
    #[must_use]
    pub const fn bay() -> Self {
        Self::new(Elevation::Bay)
    }

    /// A depth-+1 raised panel slab ([`Elevation::Raised`]).
    #[must_use]
    pub const fn raised() -> Self {
        Self::new(Elevation::Raised)
    }

    /// A depth-+2 floating surface ([`Elevation::Float`]).
    #[must_use]
    pub const fn float() -> Self {
        Self::new(Elevation::Float)
    }

    /// Override the feel's default insets with `insets`.
    #[must_use]
    pub const fn padding(mut self, insets: EdgeInsets) -> Self {
        self.padding = Some(insets);
        self
    }

    /// Mount spec for a surface node: reads rows and segment settings from the
    /// elevation's [`Part::chassis`] with [`RESERVE`], so switching elevation
    /// keeps mount flags and chunk class.
    pub(crate) const fn spec(&self) -> MountSpec {
        let chassis = self.elevation.part().chassis();
        MountSpec {
            reserve: RESERVE,
            rows: ROWS,
            ..MountSpec::new(kinds::SURFACE).segment(chassis.segment)
        }
    }
}

/// [`Surface`]'s zero-sized body: lays out children inside its insets via
/// [`kui_core::layout::Padding`] and paints its elevation recipe behind them.
pub struct SurfaceBody;

impl SurfaceBody {
    pub(crate) const fn new() -> Self {
        Self
    }
}

impl Body for SurfaceBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let surface = rd.widget::<Surface>();
        let layout = surface.look.layout(rd, surface.elevation.part());
        let insets = surface.padding.unwrap_or(layout.insets);
        let size = Padding { insets }.measure(rd, cx);
        cx.constraints().constrain(Size::new(
            size.width.max(layout.min.width),
            size.height.max(layout.min.height),
        ))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let surface = rd.widget::<Surface>();
        let insets = surface
            .padding
            .unwrap_or_else(|| surface.look.layout(rd, surface.elevation.part()).insets);
        Padding { insets }.place(rd, cx);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let surface = rd.widget::<Surface>();
        let look = surface.look;
        let recipe = look.recipe(rd, surface.elevation.part(), Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
    }
}
