//! [`Surface`]: themed elevation panel wrapper (`Base`, `Sunken`, `Raised`,
//! `Float`) drawn from the active [`crate::Feel`].

use kui_core::layout::{EdgeInsets, Padding, Size, snap_up};
use kui_core::node::{MAX_NODE_ROWS, MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, lane};

use crate::clip::{ClipRow, clip_params, write_clip};
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{Look, WidgetProps};
use crate::scroll::chassis_inset;

/// Reserve across all four [`Elevation`] chassis specs so switching elevation
/// in place never crosses a segment size class or remounts.
const RESERVE: RecordReserve = Part::BASE
    .chassis()
    .reserve
    .max(Part::SUNKEN.chassis().reserve)
    .max(Part::RAISED.chassis().reserve)
    .max(Part::FLOAT.chassis().reserve);

const fn max_u8(a: u8, b: u8) -> u8 {
    if a > b { a } else { b }
}

/// Owned chassis row count across all four [`Elevation`] parts so switching
/// elevation in place keeps mount flags invariant when motion adds rows.
const ROWS: u8 = max_u8(
    max_u8(Part::BASE.chassis().rows, Part::SUNKEN.chassis().rows),
    max_u8(Part::RAISED.chassis().rows, Part::FLOAT.chassis().rows),
);

/// A panel's elevation in the theme's depth hierarchy (w-design §6, ADR-055).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Elevation {
    /// Depth 0: flat base (`Part::BASE`, `Token::Bg`).
    Base,
    /// Depth −2: sunken bay (`Part::SUNKEN`, `Token::Bay` with `PressRim` and
    /// inset depth).
    Sunken,
    /// Depth +1: raised slab (`Part::RAISED`, outer drop/lift with `RaiseHi`
    /// face and `RaiseRim` border).
    #[default]
    Raised,
    /// Depth +2: floating panel/popover (`Part::FLOAT`, deep/tight drop with
    /// `FloatHi` face and `FloatRim` border).
    Float,
}

impl Elevation {
    /// Every elevation, in order.
    pub const ALL: [Self; 4] = [Self::Base, Self::Sunken, Self::Raised, Self::Float];

    /// The feel [`Part`] this elevation draws from.
    #[must_use]
    pub const fn part(self) -> Part {
        match self {
            Self::Base => Part::BASE,
            Self::Sunken => Part::SUNKEN,
            Self::Raised => Part::RAISED,
            Self::Float => Part::FLOAT,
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

    /// A depth-0 deck surface ([`Elevation::Base`]), drawing a flat deck quad
    /// (`Token::Bg`): the window's ground, which [`crate::AppRoot`] names under
    /// an app's view (a window's clear colour follows a scheme switch only
    /// when the window binds a clear slot), or a deck-coloured region nested
    /// inside another surface.
    #[must_use]
    pub const fn deck() -> Self {
        Self::new(Elevation::Base)
    }

    /// A depth-−2 recessed bay surface ([`Elevation::Sunken`]).
    #[must_use]
    pub const fn bay() -> Self {
        Self::new(Elevation::Sunken)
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

    /// This surface, clipping what it holds inside its rim and rounded
    /// corners ([`ClippedSurface`]).
    #[must_use]
    pub const fn clipped(self) -> ClippedSurface {
        ClippedSurface { surface: self }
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

/// A surface's Measure: its children inside its insets, at least its
/// part's minimum size.
fn measure_surface(
    surface: Surface,
    look: Look,
    rd: &Rd<'_, lane::Measure>,
    cx: &mut MeasureCx<'_>,
) -> Size {
    let layout = look.layout(rd, surface.elevation.part());
    let insets = surface.padding.unwrap_or(layout.insets);
    let size = Padding { insets }.measure(rd, cx);
    cx.constraints().constrain(Size::new(
        size.width.max(layout.min.width),
        size.height.max(layout.min.height),
    ))
}

/// A surface's Place: its children inside its insets.
fn place_surface(surface: Surface, look: Look, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
    let insets = surface
        .padding
        .unwrap_or_else(|| look.layout(rd, surface.elevation.part()).insets);
    Padding { insets }.place(rd, cx);
}

impl Body for SurfaceBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let surface = rd.widget::<Surface>();
        measure_surface(surface.widget, surface.look, rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let surface = rd.widget::<Surface>();
        place_surface(surface.widget, surface.look, rd, cx);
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

/// The clip row's index: after the rows a surface reserves for its chassis,
/// so chassis motion can add rows without moving it.
const CLIP_ROW: u8 = ROWS;

const _: () = assert!(
    (CLIP_ROW as usize) < MAX_NODE_ROWS as usize,
    "a clipped surface's clip row must fit a node's rows"
);

/// A [`Surface`] that clips what it holds inside its rim and rounded
/// corners, made with [`Surface::clipped`] and named with
/// [`crate::Ui::surface`] like any surface.
///
/// It lays out and draws as its surface does. Its children hang from one
/// `RowKind::Clip` row whose box is the chassis's inner rect: the surface
/// inset on every side by [`chassis_inset`], rounded up to whole device
/// pixels so the box still clears the rim on the grid. Its own chassis is
/// drawn with its origin row, outside the clip.
///
/// It is its own kind, with its own body: a surface that turns clipped, or
/// stops, is mounted again (its subtree's node state with it), never
/// rebound with other mount flags. An unclipped surface pays nothing for it.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClippedSurface {
    /// The surface it clips inside.
    pub surface: Surface,
}

impl ClippedSurface {
    /// A segment root, so its children can hang from its clip row: the
    /// surface's records and rows, and one row more.
    pub(crate) const fn spec(&self) -> MountSpec {
        let chassis = self.surface.elevation.part().chassis();
        MountSpec {
            reserve: RESERVE,
            rows: ROWS + 1,
            ..MountSpec::new(kinds::SURFACE_CLIPPED)
                .segment(SegmentSpec {
                    overlay: chassis.segment.overlay,
                    root: true,
                })
                .child_row(CLIP_ROW)
        }
    }
}

/// The chassis's inner rect of a surface `size` at `scale`, as `[x0, y0,
/// x1, y1]`: inset by [`chassis_inset`], rounded up to whole device
/// pixels, and at most half the surface on each axis.
#[must_use]
pub fn chassis_clip_box(recipe: &crate::feel::Recipe, size: Size, scale: f32) -> [f32; 4] {
    let inset = snap_up(chassis_inset(recipe), scale);
    let width = size.width.max(0.0);
    let height = size.height.max(0.0);
    let x0 = inset.clamp(0.0, 0.5 * width);
    let y0 = inset.clamp(0.0, 0.5 * height);
    [x0, y0, width - x0, height - y0]
}

/// [`ClippedSurface`]'s body: a surface's, plus its clip row.
pub struct ClippedSurfaceBody {
    /// The clip box Paint last computed, `[x0, y0, x1, y1]`.
    clip: [f32; 4],
    /// What Props last wrote (`None` before the first Props).
    written: Option<ClipRow>,
}

impl ClippedSurfaceBody {
    pub(crate) const fn new() -> Self {
        Self {
            clip: [0.0; 4],
            written: None,
        }
    }
}

impl Body for ClippedSurfaceBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let clipped = rd.widget::<ClippedSurface>();
        measure_surface(clipped.widget.surface, clipped.look, rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let clipped = rd.widget::<ClippedSurface>();
        place_surface(clipped.widget.surface, clipped.look, rd, cx);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let clipped = rd.widget::<ClippedSurface>();
        let look = clipped.look;
        let recipe = look.recipe(rd, clipped.widget.surface.elevation.part(), Finish::Neutral);
        let size = cx.size();
        let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
        let _ink = paint_part(cx, look, part);
        // Paint runs on a resize and on a feel switch (it reads the
        // recipe), Props on neither: ask for the row's new box. A recheck
        // paints with the same recipe, size and scale, so this write leaves
        // the box as it was.
        self.clip = chassis_clip_box(recipe, size, cx.scale());
        if self
            .written
            .is_some_and(|written| written.params != clip_params(self.clip))
        {
            cx.request_props();
        }
    }

    fn props(&mut self, _rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        self.written = write_clip(cx, usize::from(CLIP_ROW), self.clip, self.written);
    }
}

/// What [`crate::Ui::surface`] names: a [`Surface`] or a
/// [`ClippedSurface`]. Sealed: the builder picks the kind and the body
/// from the type, so naming one costs no branch.
pub trait SurfaceProps: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// The node's body.
    #[doc(hidden)]
    type Body: Body;

    /// The node's mount spec.
    #[doc(hidden)]
    fn spec(&self) -> MountSpec;

    /// A new body.
    #[doc(hidden)]
    fn body() -> Self::Body;
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Surface {}
    impl Sealed for super::ClippedSurface {}
}

impl SurfaceProps for Surface {
    type Body = SurfaceBody;

    #[inline]
    fn spec(&self) -> MountSpec {
        Self::spec(self)
    }

    #[inline]
    fn body() -> SurfaceBody {
        SurfaceBody::new()
    }
}

impl SurfaceProps for ClippedSurface {
    type Body = ClippedSurfaceBody;

    #[inline]
    fn spec(&self) -> MountSpec {
        Self::spec(self)
    }

    #[inline]
    fn body() -> ClippedSurfaceBody {
        ClippedSurfaceBody::new()
    }
}
