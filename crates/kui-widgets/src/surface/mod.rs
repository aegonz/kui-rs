//! [`Surface`]: themed elevation panel wrapper (`Deck`, `Bay`, `Raised`,
//! `Float`) drawn from the active [`crate::Feel`].

use kui_core::layout::{Constraints, EdgeInsets, Size};
use kui_core::node::{MountSpec, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, PlaceCx, Rd, lane};
use kui_records::KindId;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::look::WidgetProps;

/// The surface's node kind.
const KIND: NodeKind = NodeKind::new(3);

/// The largest quad cap of any [`Elevation`]'s [`Part`]. Reserving it across
/// all elevations lets a node switch elevation in place without crossing a
/// segment size class or remounting.
const MAX_CAP: u32 = {
    let mut max = Part::Deck.cap();
    if Part::Bay.cap() > max {
        max = Part::Bay.cap();
    }
    if Part::Raised.cap() > max {
        max = Part::Raised.cap();
    }
    if Part::Float.cap() > max {
        max = Part::Float.cap();
    }
    max
};

/// Reserve for any surface elevation.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Quad, MAX_CAP);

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

    /// A depth-0 deck surface ([`Elevation::Deck`]).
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

    /// Mount spec for a surface node: always a non-root segment with
    /// [`RESERVE`], so switching elevation keeps mount flags and chunk class.
    pub(crate) const fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RESERVE,
            ..MountSpec::new(KIND).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }
}

/// [`Surface`]'s zero-sized body: lays out children inside its insets and
/// paints its elevation recipe behind them.
pub struct SurfaceBody;

impl SurfaceBody {
    pub(crate) const fn new() -> Self {
        Self
    }
}

/// `value` rounded to whole device pixels at `scale` (0 for negative/non-finite).
fn pixels(value: f32, scale: f32) -> u64 {
    let px = (value * scale).round();
    if px.is_finite() && px > 0.0 {
        px as u64
    } else {
        0
    }
}

/// `[left, top, right, bottom]` insets in whole device pixels at `scale`.
fn inset_pixels(insets: EdgeInsets, scale: f32) -> [u64; 4] {
    [insets.left, insets.top, insets.right, insets.bottom].map(|inset| pixels(inset, scale))
}

impl Body for SurfaceBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let surface = rd.widget::<Surface>();
        let layout = surface.look.read(rd).layout(rd, surface.elevation.part());
        let insets = surface.padding.unwrap_or(layout.insets);
        let (c, scale) = (cx.constraints(), cx.scale());
        let [left, top, right, bottom] = inset_pixels(insets, scale);
        let (across, down) = (left + right, top + bottom);
        let less = |value: f32, inset: u64| {
            if value.is_finite() {
                pixels(value, scale).saturating_sub(inset) as f32 / scale
            } else {
                value
            }
        };
        let inner = Constraints {
            min: Size::new(less(c.min.width, across), less(c.min.height, down)),
            max: Size::new(less(c.max.width, across), less(c.max.height, down)),
        };
        let mut children = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, inner);
            children = Size::new(
                children.width.max(measured.width),
                children.height.max(measured.height),
            );
        }
        let width = ((pixels(children.width, scale) + across) as f32 / scale).max(layout.min.width);
        let height =
            ((pixels(children.height, scale) + down) as f32 / scale).max(layout.min.height);
        c.constrain(Size::new(width, height))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let surface = rd.widget::<Surface>();
        let insets = surface.padding.unwrap_or_else(|| {
            surface
                .look
                .read(rd)
                .layout(rd, surface.elevation.part())
                .insets
        });
        let scale = cx.scale();
        let [left, top, ..] = inset_pixels(insets, scale);
        let (x, y) = (left as f32 / scale, top as f32 / scale);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, x, y);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let surface = rd.widget::<Surface>();
        let look = surface.look;
        let recipe = look
            .read(rd)
            .recipe(rd, surface.elevation.part(), Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
    }
}
