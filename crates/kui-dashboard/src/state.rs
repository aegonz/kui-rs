//! [`DashState`]: where a dashboard's tiles are.

use std::fmt;

use kui_core::cells::Local;
use kui_core::phase::{Lease, Marks, StateId, Untracked};
use kui_widgets::ScrollState;

use crate::grid::Geometry;
use crate::pack::first_fit;
use crate::spec::{Breakpoints, GridSpec};
use crate::tile::{Rect, TileId, TileKind};
use crate::tiles::{Overflow, Sizing, Tiles};

/// The tiles a [`DashState`] holds unless it is given another capacity.
pub const DEFAULT_CAPACITY: u16 = 64;

/// The most tiles a [`DashState`] holds.
pub const MAX_CAPACITY: u16 = 256;

/// The gesture under way: none, or a drag or a resize of one tile. Each
/// call that changes the tiles ends it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Gesture {
    /// None.
    #[default]
    Idle,
    /// A tile is being dragged.
    Drag(TileId),
    /// A tile is being resized.
    Resize(TileId),
}

/// A tile's handle for a thread that feeds it: its slot and the slot's
/// generation, which changes when the tile is removed, so the handle
/// names no later tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct VisibleToken {
    slot: u16,
    generation: u32,
}

impl VisibleToken {
    /// The tile's slot: its index in the dashboard's per-tile tables.
    #[must_use]
    pub const fn slot(self) -> u16 {
        self.slot
    }

    /// The slot's generation while it holds this tile.
    #[must_use]
    pub const fn generation(self) -> u32 {
        self.generation
    }
}

/// Why a [`DashState`] call changed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum DashError {
    /// The dashboard holds as many tiles as its capacity.
    Full,
    /// A tile has this id already.
    Duplicate(TileId),
    /// No tile has this id.
    Unknown(TileId),
    /// The app's [`Tiles`] does not know this kind.
    UnknownKind(TileKind),
    /// The rect is empty, or ends past the grid's columns or the last row
    /// a [`Rect`] can name.
    OutOfGrid,
    /// The rect overlaps another tile's.
    Overlap,
}

impl fmt::Display for DashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("the dashboard is full"),
            Self::Duplicate(id) => write!(f, "a tile has the id {} already", id.get()),
            Self::Unknown(id) => write!(f, "no tile has the id {}", id.get()),
            Self::UnknownKind(kind) => write!(f, "the app's tiles do not know kind {}", kind.0),
            Self::OutOfGrid => f.write_str("the rect is empty or ends outside the grid"),
            Self::Overlap => f.write_str("the rect overlaps another tile"),
        }
    }
}

impl std::error::Error for DashError {}

/// A tile in the dashboard: its id, kind, slot and, for a scrolling
/// tile, its scroll state.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Member {
    pub(crate) id: TileId,
    pub(crate) kind: TileKind,
    pub(crate) slot: u16,
    pub(crate) scroll: Option<StateId<ScrollState>>,
}

/// What no lane reads: the free slots and their generations, which
/// arrangements were edited, and the geometry the grid last placed at,
/// for the calls and handlers that work in grid space.
pub(crate) struct Model {
    /// Popped from the end: the lowest slot first, until a remove pushes
    /// its slot, which is taken next.
    free: Vec<u16>,
    generations: Box<[u32]>,
    edited: [bool; Breakpoints::MAX],
    pub(crate) geometry: Option<Geometry>,
}

kui_core::state! {
    /// A dashboard's tiles: which there are, in draw order, and where each
    /// sits at each breakpoint.
    ///
    /// Inserted once a dashboard ([`Self::new`]), with every per-tile
    /// table made for its capacity, so adding a tile up to it allocates
    /// nothing here. The grid reads each part in one lane only: its Build
    /// the tiles, its Measure the spans and the extent, its Place the
    /// cells. So a change of place runs the grid's Place alone, and a
    /// breakpoint switch changes no cell: every breakpoint's arrangement
    /// is kept.
    pub struct DashState {
        pub(crate) spec: Local<GridSpec>,
        /// In draw order: the last is drawn on top.
        pub(crate) members: Local<Vec<Member>>,
        /// Each tile's columns and rows, by breakpoint, then slot.
        pub(crate) spans: Local<Box<[[u16; 2]]>>,
        /// Each tile's column and row, by breakpoint, then slot.
        pub(crate) cells: Local<Box<[[u16; 2]]>>,
        /// Each breakpoint's rows: the lowest bottom edge.
        pub(crate) extent: Local<[u32; Breakpoints::MAX]>,
        /// The gesture under way.
        under_way: Local<Gesture>,
        /// Whether the tiles are locked in place.
        lock: Local<bool>,
        pub(crate) model: Untracked<Model>,
    }
}

/// The index of `slot` at `breakpoint` in tables of `capacity` slots.
pub(crate) const fn at(capacity: usize, breakpoint: usize, slot: u16) -> usize {
    breakpoint * capacity + slot as usize
}

impl DashState {
    /// A dashboard of `spec`'s grid, for up to [`DEFAULT_CAPACITY`] tiles.
    pub fn new(lease: &mut Lease<'_>, spec: GridSpec) -> StateId<Self> {
        Self::with_capacity(lease, spec, DEFAULT_CAPACITY)
    }

    /// A dashboard of `spec`'s grid, for up to `capacity` tiles, from 1 to
    /// [`MAX_CAPACITY`] (a capacity outside is taken to the nearer end).
    pub fn with_capacity(lease: &mut Lease<'_>, spec: GridSpec, capacity: u16) -> StateId<Self> {
        let capacity = capacity.clamp(1, MAX_CAPACITY);
        let slots = usize::from(capacity);
        let table = || vec![[0; 2]; slots * Breakpoints::MAX].into_boxed_slice();
        lease.insert_state(|cx| Self {
            spec: cx.local(spec),
            members: cx.local(Vec::with_capacity(slots)),
            spans: cx.local(table()),
            cells: cx.local(table()),
            extent: cx.local([0; Breakpoints::MAX]),
            under_way: cx.local(Gesture::Idle),
            lock: cx.local(false),
            model: Untracked::new(Model {
                free: (0..capacity).rev().collect(),
                generations: vec![0; slots].into_boxed_slice(),
                edited: [false; Breakpoints::MAX],
                geometry: None,
            }),
        })
    }

    /// The state `st`.
    ///
    /// # Panics
    ///
    /// When it was destroyed.
    fn of<'l>(lease: &'l Lease<'_>, st: StateId<Self>) -> &'l Self {
        lease
            .state(st)
            .unwrap_or_else(|| panic!("dashboard state {st:?} was destroyed"))
    }

    /// Add tile `id` of `kind`, drawn on top of the others. At the current
    /// breakpoint it takes `at` when given, or the first place its span
    /// fits; at every other breakpoint it takes the first place its span,
    /// scaled to that breakpoint's columns, fits. A kind whose content
    /// scrolls gets a scroll state of its own. Returns its rect at the
    /// current breakpoint and its token. Ends the gesture.
    ///
    /// # Errors
    ///
    /// When the dashboard is full, `id` is taken, `tiles` does not know
    /// `kind`, or `at` is empty, outside the grid or over another tile;
    /// then nothing changes.
    ///
    /// # Panics
    ///
    /// When `st` was destroyed.
    pub fn add(
        lease: &mut Lease<'_>,
        st: StateId<Self>,
        tiles: &impl Tiles,
        id: TileId,
        kind: TileKind,
        at: Option<Rect>,
    ) -> Result<(Rect, VisibleToken), DashError> {
        let sizing = tiles.sizing(kind).ok_or(DashError::UnknownKind(kind))?;
        let placed = Self::of(lease, st).place(lease, id, sizing, at)?;
        let scroll = match sizing.overflow() {
            Overflow::Scroll(_) => Some(lease.insert_state(ScrollState::new)),
            Overflow::Fit | Overflow::Clip => None,
        };
        let token = lease
            .update(st, |state, marks| {
                state.insert(marks, id, kind, scroll, &placed)
            })
            .expect("read just above");
        Ok((placed.rects[placed.active], token))
    }

    /// Remove tile `id`, and its scroll state. The tiles below it stay
    /// where they are. Ends the gesture.
    ///
    /// # Errors
    ///
    /// When no tile has the id; then nothing changes.
    ///
    /// # Panics
    ///
    /// When `st` was destroyed.
    pub fn remove(lease: &mut Lease<'_>, st: StateId<Self>, id: TileId) -> Result<(), DashError> {
        let state = Self::of(lease, st);
        let members = state.members.get(lease);
        let index = members
            .iter()
            .position(|member| member.id == id)
            .ok_or(DashError::Unknown(id))?;
        let gone = members[index];
        let extent = state.extent_without(lease, Some(gone.slot));
        lease.update(st, |state, marks| {
            state.members.edit(marks, |members| members.remove(index));
            state.extent.set(marks, extent);
            state.under_way.set(marks, Gesture::Idle);
            let model = state.model.get_mut();
            let generation = &mut model.generations[usize::from(gone.slot)];
            *generation = generation.wrapping_add(1);
            model.free.push(gone.slot);
        });
        if let Some(scroll) = gone.scroll {
            let _ = lease.remove_state(scroll);
        }
        Ok(())
    }

    /// Remove the dashboard: every tile's scroll state, then the state
    /// itself. Returns whether it existed. Unmount its [`Dashboard`]
    /// first: a grid still showing it panics on its next lane run.
    ///
    /// [`Dashboard`]: crate::Dashboard
    pub fn destroy(lease: &mut Lease<'_>, st: StateId<Self>) -> bool {
        let Some(state) = lease.state(st) else {
            return false;
        };
        let members = state.members.get(lease).clone();
        for scroll in members.iter().filter_map(|member| member.scroll) {
            let _ = lease.remove_state(scroll);
        }
        lease.remove_state(st)
    }

    /// Lock the tiles in place, or unlock them. Ends the gesture.
    ///
    /// # Panics
    ///
    /// When `st` was destroyed.
    pub fn set_locked(lease: &mut Lease<'_>, st: StateId<Self>, locked: bool) {
        let _ = Self::of(lease, st);
        lease.update(st, |state, marks| {
            state.lock.set(marks, locked);
            state.under_way.set(marks, Gesture::Idle);
        });
    }

    /// Whether the tiles are locked in place.
    #[must_use]
    pub fn locked(lease: &Lease<'_>, st: StateId<Self>) -> bool {
        *Self::of(lease, st).lock.get(lease)
    }

    /// The gesture under way.
    #[must_use]
    pub fn gesture(lease: &Lease<'_>, st: StateId<Self>) -> Gesture {
        *Self::of(lease, st).under_way.get(lease)
    }

    /// The tiles, in draw order: id and kind.
    #[must_use]
    pub fn tiles<'l>(
        lease: &'l Lease<'_>,
        st: StateId<Self>,
    ) -> impl ExactSizeIterator<Item = (TileId, TileKind)> + 'l {
        Self::of(lease, st)
            .members
            .get(lease)
            .iter()
            .map(|member| (member.id, member.kind))
    }

    /// How many tiles it holds at most.
    #[must_use]
    pub fn capacity(lease: &Lease<'_>, st: StateId<Self>) -> u16 {
        Self::of(lease, st).slots(lease) as u16
    }

    /// Tile `id`'s rect at breakpoint `breakpoint` (the narrowest past
    /// the last).
    #[must_use]
    pub fn rect_at(
        lease: &Lease<'_>,
        st: StateId<Self>,
        id: TileId,
        breakpoint: usize,
    ) -> Option<Rect> {
        let state = Self::of(lease, st);
        let member = state.member(lease, id)?;
        let breakpoint = breakpoint.min(state.spec.get(lease).breakpoints.count() - 1);
        Some(state.rect_of(lease, breakpoint, member.slot))
    }

    /// Tile `id`'s rect at the breakpoint the grid last placed at.
    #[must_use]
    pub fn rect(lease: &Lease<'_>, st: StateId<Self>, id: TileId) -> Option<Rect> {
        Self::rect_at(lease, st, id, Self::of(lease, st).active(lease))
    }

    /// The rows at the breakpoint the grid last placed at.
    #[must_use]
    pub fn rows(lease: &Lease<'_>, st: StateId<Self>) -> u32 {
        let state = Self::of(lease, st);
        state.extent.get(lease)[state.active(lease)]
    }

    /// The geometry the grid last placed this state at (`None` before
    /// its first Place).
    #[must_use]
    pub fn geometry(lease: &Lease<'_>, st: StateId<Self>) -> Option<Geometry> {
        Self::of(lease, st).model.get(lease).geometry
    }

    /// Whether an arrangement was edited at `breakpoint`: a tile was added
    /// while the grid was at it. The others are worked out from it.
    #[must_use]
    pub fn edited(lease: &Lease<'_>, st: StateId<Self>, breakpoint: usize) -> bool {
        let edited = Self::of(lease, st).model.get(lease).edited;
        edited.get(breakpoint).copied().unwrap_or(false)
    }

    /// Tile `id`'s scroll state, for a kind whose content scrolls.
    #[must_use]
    pub fn scroll_state(
        lease: &Lease<'_>,
        st: StateId<Self>,
        id: TileId,
    ) -> Option<StateId<ScrollState>> {
        Self::of(lease, st).member(lease, id)?.scroll
    }

    /// Tile `id`'s token.
    #[must_use]
    pub fn token(lease: &Lease<'_>, st: StateId<Self>, id: TileId) -> Option<VisibleToken> {
        let state = Self::of(lease, st);
        let slot = state.member(lease, id)?.slot;
        Some(VisibleToken {
            slot,
            generation: state.model.get(lease).generations[usize::from(slot)],
        })
    }

    /// Its slots: its capacity.
    fn slots(&self, lease: &Lease<'_>) -> usize {
        self.model.get(lease).generations.len()
    }

    fn member(&self, lease: &Lease<'_>, id: TileId) -> Option<Member> {
        self.members
            .get(lease)
            .iter()
            .find(|member| member.id == id)
            .copied()
    }

    /// The breakpoint the grid last placed at, 0 before its first Place.
    fn active(&self, lease: &Lease<'_>) -> usize {
        let count = self.spec.get(lease).breakpoints.count();
        self.model
            .get(lease)
            .geometry
            .map_or(0, |geometry| geometry.breakpoint())
            .min(count - 1)
    }

    fn rect_of(&self, lease: &Lease<'_>, breakpoint: usize, slot: u16) -> Rect {
        let index = at(self.slots(lease), breakpoint, slot);
        let ([x, y], [w, h]) = (self.cells.get(lease)[index], self.spans.get(lease)[index]);
        Rect::new(x, y, w, h)
    }

    /// The rects at `breakpoint` of every tile but the one in `skip`.
    fn rects<'l>(
        &'l self,
        lease: &'l Lease<'_>,
        breakpoint: usize,
        skip: Option<u16>,
    ) -> impl Iterator<Item = Rect> + Clone + 'l {
        self.members
            .get(lease)
            .iter()
            .filter(move |member| Some(member.slot) != skip)
            .map(move |member| self.rect_of(lease, breakpoint, member.slot))
    }

    /// Each breakpoint's rows without the tile in `skip`.
    fn extent_without(&self, lease: &Lease<'_>, skip: Option<u16>) -> [u32; Breakpoints::MAX] {
        let mut extent = [0; Breakpoints::MAX];
        for (breakpoint, rows) in extent
            .iter_mut()
            .enumerate()
            .take(self.spec.get(lease).breakpoints.count())
        {
            *rows = self
                .rects(lease, breakpoint, skip)
                .map(Rect::bottom)
                .max()
                .unwrap_or(0);
        }
        extent
    }

    /// Where a new tile `id` of `sizing` goes at each breakpoint, `at` at
    /// the current one when given; checked, with nothing changed yet.
    fn place(
        &self,
        lease: &Lease<'_>,
        id: TileId,
        sizing: Sizing,
        at: Option<Rect>,
    ) -> Result<Placed, DashError> {
        if self.member(lease, id).is_some() {
            return Err(DashError::Duplicate(id));
        }
        let model = self.model.get(lease);
        let &slot = model.free.last().ok_or(DashError::Full)?;
        let spec = self.spec.get(lease);
        let breakpoints = spec.breakpoints.as_slice();
        let active = self.active(lease);
        let [w, h] = sizing.span();
        let widest = u32::from(breakpoints[0].cols);
        let mut placed = Placed {
            slot,
            active,
            count: breakpoints.len(),
            rects: [Rect::default(); Breakpoints::MAX],
            extent: *self.extent.get(lease),
        };
        for (breakpoint, at_breakpoint) in breakpoints.iter().enumerate() {
            let cols = at_breakpoint.cols;
            let rect = match at {
                Some(rect) if breakpoint == active => {
                    if rect.is_empty()
                        || rect.right() > u32::from(cols)
                        || rect.bottom() > u32::from(u16::MAX)
                    {
                        return Err(DashError::OutOfGrid);
                    }
                    if self
                        .rects(lease, breakpoint, None)
                        .any(|r| r.overlaps(rect))
                    {
                        return Err(DashError::Overlap);
                    }
                    rect
                }
                _ => {
                    // The span at the widest breakpoint, scaled to this one's
                    // columns and rounded to the nearest.
                    let scaled = (u32::from(w) * u32::from(cols) + widest / 2) / widest;
                    let scaled = scaled.clamp(1, u32::from(cols)) as u16;
                    first_fit(self.rects(lease, breakpoint, None), cols.into(), scaled, h)
                        .ok_or(DashError::OutOfGrid)?
                }
            };
            placed.rects[breakpoint] = rect;
            placed.extent[breakpoint] = placed.extent[breakpoint].max(rect.bottom());
        }
        Ok(placed)
    }

    /// Write tile `id` where `placed` says, on top. Returns its token.
    fn insert(
        &mut self,
        marks: &mut Marks,
        id: TileId,
        kind: TileKind,
        scroll: Option<StateId<ScrollState>>,
        placed: &Placed,
    ) -> VisibleToken {
        let capacity = self.model.get_mut().generations.len();
        let slot = placed.slot;
        let rects = &placed.rects[..placed.count];
        self.spans.edit(marks, |spans| {
            for (breakpoint, rect) in rects.iter().enumerate() {
                spans[at(capacity, breakpoint, slot)] = [rect.w, rect.h];
            }
        });
        self.cells.edit(marks, |cells| {
            for (breakpoint, rect) in rects.iter().enumerate() {
                cells[at(capacity, breakpoint, slot)] = [rect.x, rect.y];
            }
        });
        self.extent.set(marks, placed.extent);
        self.members.edit(marks, |members| {
            members.push(Member {
                id,
                kind,
                slot,
                scroll,
            });
        });
        self.under_way.set(marks, Gesture::Idle);
        let model = self.model.get_mut();
        let popped = model.free.pop();
        debug_assert_eq!(popped, Some(slot), "the slot placed is the one taken");
        model.edited[placed.active] = true;
        VisibleToken {
            slot,
            generation: model.generations[usize::from(slot)],
        }
    }
}

/// Where a new tile goes: its slot, and its rect at each breakpoint and
/// the rows each then has.
struct Placed {
    slot: u16,
    active: usize,
    count: usize,
    rects: [Rect; Breakpoints::MAX],
    extent: [u32; Breakpoints::MAX],
}
