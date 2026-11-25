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
    pub fn as_slice(&self) -> &[Track] {
        match self {
            Self::Static(slice) => slice,
            Self::Shared(shared) => shared,
        }
    }

    /// Number of columns.
    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// Whether there are no columns.
    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    /// Cheap handle copy for caching inside [`LaidGrid`]: copies the static
    /// slice pointer or bumps the `Arc` refcount (no slice allocation).
    fn share_handle(&self) -> Self {
        match self {
            Self::Static(slice) => Self::Static(slice),
            Self::Shared(shared) => Self::Shared(shared.share()),
        }
    }

    /// Fast equality check used by [`CachedGrid`] before rebuilding the
    /// underlying [`Grid`].
    fn matches(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Static(a), Self::Static(b)) => std::ptr::eq(*a, *b) || a == b,
            (Self::Shared(a), Self::Shared(b)) => a == b,
            _ => false,
        }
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
/// steady Measure/Place frames (child or viewport resizes) reuse the cached
/// [`Grid`] and allocate nothing.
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
    pub fn columns(&self) -> &[Track] {
        self.columns.as_slice()
    }
}

/// Cached [`Grid`] held inside [`LaidGrid`] so steady-frame Measure and Place
/// allocate nothing.
struct CachedGrid {
    tracks: Option<Tracks>,
    gap: f32,
    grid: Option<Grid>,
}

impl CachedGrid {
    const fn empty() -> Self {
        Self {
            tracks: None,
            gap: 0.0,
            grid: None,
        }
    }

    fn sync(&mut self, props: &GridLayout) -> &mut Grid {
        let same = self.grid.is_some()
            && self.gap.to_bits() == props.gap.to_bits()
            && self
                .tracks
                .as_ref()
                .is_some_and(|cached| cached.matches(&props.columns));
        if !same {
            self.grid = Some(Grid::new(props.columns.as_slice().to_vec(), props.gap));
            self.tracks = Some(props.columns.share_handle());
            self.gap = props.gap;
        }
        self.grid.as_mut().expect("synced above")
    }
}

/// Adapter body for [`crate::Ui::grid`]: caches [`kui_core::layout::Grid`]
/// across steady frames and rebuilds only when [`GridLayout`] props change.
pub(crate) struct LaidGrid {
    inner: RefCell<CachedGrid>,
}

impl LaidGrid {
    pub(crate) const fn new() -> Self {
        Self {
            inner: RefCell::new(CachedGrid::empty()),
        }
    }
}

impl Body for LaidGrid {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let props = rd.props::<GridLayout>();
        if props.columns.is_empty() {
            return cx.constraints().constrain(Size::ZERO);
        }
        self.inner.borrow_mut().sync(props).measure(rd, cx)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let props = rd.props::<GridLayout>();
        // Guard empty columns before delegating: `kui_core::layout::Grid::place`
        // loops without advancing when `n == 0` and children exist.
        if props.columns.is_empty() {
            return;
        }
        self.inner.get_mut().sync(props).place(rd, cx);
    }
}
