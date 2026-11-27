//! Containers: kui-core's layout bodies, bound as props.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::sync::Arc;

use kui_core::cells::ByPtr;
use kui_core::layout::{AlignBox, Flex, Grid, Padding, Size, SizedBox, Stack, Track};
use kui_core::phase::{Body, MeasureCx, PlaceCx, Rd, lane};

/// A layout container's configuration: one of kui-core's layout bodies.
///
/// Its fields configure it ([`Flex`], [`Stack`], [`Padding`],
/// [`SizedBox`], [`AlignBox`]). The builder ([`crate::Ui::container`])
/// binds it as the node's props, and the node's body reads them in
/// Measure and Place, so a changed gap re-runs that container's Measure
/// and Place alone. kui-core's own bodies keep their configuration in
/// their fields, made once, so they would ignore a later change.
///
/// Only the container's Measure and Place run: the node's body is an
/// adapter that calls those two, so a `Container` that also paints,
/// handles input or writes property rows would do none of it, and its
/// node is mounted with no flags and no reserve.
pub trait Container: Body + Copy + PartialEq {}

impl Container for Flex {}
impl Container for Stack {}
impl Container for Padding {}
impl Container for SizedBox {}
impl Container for AlignBox {}

/// A container node's body: `C`'s layout, read from its props.
pub(crate) struct Laid<C>(PhantomData<fn() -> C>);

impl<C> Laid<C> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<C: Container> Body for Laid<C> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        rd.props::<C>().measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut container = *rd.props::<C>();
        container.place(rd, cx);
    }
}

/// Column track definitions for [`GridLayout`] / [`crate::Ui::grid`].
///
/// Static slices (`&[Track::Fixed(100.0), Track::Fraction(1)]`) allocate
/// nothing and compare by value; [`Self::Shared`] carries dynamic column sets
/// compared by pointer ([`ByPtr`]) so warm builds allocate nothing.
#[derive(Debug, PartialEq)]
pub enum Tracks {
    /// A static slice of column tracks (zero allocation).
    Static(&'static [Track]),
    /// A runtime-allocated slice of tracks, compared by pointer.
    Shared(ByPtr<Arc<[Track]>>),
}

impl Tracks {
    /// The tracks as a slice.
    #[must_use]
    pub fn as_slice(&self) -> &[Track] {
        match self {
            Self::Static(slice) => slice,
            Self::Shared(shared) => shared,
        }
    }

    /// Number of columns.
    #[must_use]
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// Whether there are no columns.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

impl From<&'static [Track]> for Tracks {
    fn from(slice: &'static [Track]) -> Self {
        Self::Static(slice)
    }
}

impl<const N: usize> From<&'static [Track; N]> for Tracks {
    fn from(array: &'static [Track; N]) -> Self {
        Self::Static(array.as_slice())
    }
}

impl From<ByPtr<Arc<[Track]>>> for Tracks {
    fn from(shared: ByPtr<Arc<[Track]>>) -> Self {
        Self::Shared(shared)
    }
}

/// Configuration for [`crate::Ui::grid`]: column [`Tracks`] and cell gap,
/// bound as node props so the grid adapter body delegates to
/// [`kui_core::layout::Grid`].
///
/// Changing `columns` or `gap` re-runs only this grid's Measure and Place;
/// updating `gap` or swapping to a column slice no longer than the cached
/// capacity reuses the underlying [`Grid`]'s buffers in place with zero
/// allocations. Passing an empty column slice while the grid has children is
/// a caller error (caught by `debug_assert!` in debug builds; collapses to
/// minimum size without placing children in release builds).
///
/// ```
/// use kui_core::layout::Track;
/// use kui_widgets::GridLayout;
///
/// let grid = GridLayout::new(&[Track::Fixed(120.0), Track::Fraction(1)]).gap(8.0);
/// assert_eq!(grid.columns().len(), 2);
/// assert_eq!(grid.gap, 8.0);
/// ```
#[derive(Debug, PartialEq)]
pub struct GridLayout {
    /// Column tracks (`Fixed`, `Fraction`, `Auto`).
    pub columns: Tracks,
    /// Gap between adjacent columns and adjacent rows, in logical points.
    pub gap: f32,
}

impl GridLayout {
    /// A grid with `columns` and zero gap.
    #[must_use]
    pub fn new(columns: impl Into<Tracks>) -> Self {
        Self {
            columns: columns.into(),
            gap: 0.0,
        }
    }

    /// With `gap` logical points between columns and between rows.
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// The configured column tracks.
    #[must_use]
    pub fn columns(&self) -> &[Track] {
        self.columns.as_slice()
    }
}

/// Adapter body for [`crate::Ui::grid`]: holds a reusable
/// [`kui_core::layout::Grid`] updated in place via [`Grid::set`].
pub(crate) struct LaidGrid {
    grid: RefCell<Grid>,
}

impl LaidGrid {
    pub(crate) fn new() -> Self {
        Self {
            grid: RefCell::new(Grid::new(Vec::new(), 0.0)),
        }
    }
}

impl Body for LaidGrid {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.props::<GridLayout>();
        if props.columns.is_empty() {
            debug_assert!(
                cx.first_child().is_none(),
                "GridLayout with empty columns must not have children"
            );
            return cx.constraints().constrain(Size::ZERO);
        }
        let mut grid = self.grid.borrow_mut();
        grid.set(props.columns.as_slice(), props.gap);
        grid.measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let props = rd.props::<GridLayout>();
        if props.columns.is_empty() {
            debug_assert!(
                cx.first_child().is_none(),
                "GridLayout with empty columns must not have children"
            );
            return;
        }
        let grid = self.grid.get_mut();
        grid.set(props.columns.as_slice(), props.gap);
        grid.place(rd, cx);
    }
}
