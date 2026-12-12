//! [`Scroll`]: a three-node clipped scroll container built on `kui-core`'s
//! `child_row` seam (`R5-3`) and `kui-render`'s `RowKind::Scroll` transform
//! (`F-310`), with a true foreground scrollbar (`W2a-sb`).
//!
//! [`crate::Ui::scroll`] mounts up to three nodes sharing one [`ScrollState`]:
//! - **`ScrollFrame`** ([`ScrollFrameBody`]): non-root segment holding
//!   `POINTER | SCROLLS_X/Y`. Paints the optional [`Elevation`] chassis,
//!   handles [`kui_core::input::Event::Wheel`], and insets its port (and bar)
//!   inside the chassis rim and rounded corners so content never draws over
//!   the chassis border.
//! - **`ScrollPort`** ([`ScrollPortBody`]): segment root with `rows: 1` and
//!   `.child_row(0)`, mounted under fixed key `0`. Measures/places the app's
//!   children, publishes [`ScrollExtent`] into `ScrollState`, emits the
//!   `RowKind::Scroll` row (`opacity = 0.0` when collapsed to zero area), and
//!   updates [`kui_core::phase::PropsCx::set_child_offset`] for hit-testing
//!   and `rehover`.
//! - **`ScrollBar`** ([`ScrollBarBody`]): segment root with `rows: 2` (one
//!   `RowKind::Affine` thumb row per axis) and **no `POINTER` flag**, mounted
//!   last under fixed key `1` only when [`Scroll::scrollbar`] is `true`. Its
//!   tracks draw on its `origin_row` and its thumbs draw in `cx.group(row_k)`
//!   on top of opaque content without scrolling or being clipped by the port.
//!
//! Because [`ScrollBarBody::paint`] reads [`ScrollExtent`] and
//! [`crate::feel::ScrollMetrics`] only (never `stored_offset`), a steady
//! scroll frame with a visible scrollbar runs **`0` Build, `0` Measure, `0`
//! Place, `0` Paint, `2` Props (`ScrollPort` + `ScrollBar`), `0` record bytes, `2`
//! `RowWrite`s (on a single-axis scroll, including under [`ScrollAxes::Both`]),
//! and `0` heap allocations**.

mod bar;
mod frame;
mod port;

use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::phase::{Lease, Lens, Marks, State, StateCx, StateId, Untracked};

use crate::feel::{Recipe, ScrollMetrics};
use crate::non_negative;
use crate::surface::Elevation;

pub use bar::ScrollBarBody;
pub use frame::ScrollFrameBody;
pub use port::ScrollPortBody;

pub(crate) use bar::ScrollBar;
pub(crate) use frame::ScrollFrame;
pub(crate) use port::ScrollPort;

/// The content and viewport dimensions last placed by a [`Scroll`] container's
/// inner port, in logical points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollExtent {
    /// Maximum width and height across the port's direct children.
    pub content: Size,
    /// Committed logical size of the scroll port itself (inside any chassis
    /// rim/corner inset).
    pub viewport: Size,
}

/// Address of a [`ScrollState`] inside a window state [`Self::S`]: either a
/// standalone [`StateId<ScrollState>`] or a projection into a parent state
/// (such as a table state's nested scroll).
///
/// Implementing `ScrollAt` lets a container embed [`ScrollState`] directly
/// inside its own state struct so ingest applies, reducers, and handlers reach
/// both the container's state and its scroll in one `Lease::update`.
pub trait ScrollAt: Copy + PartialEq + Send + 'static {
    /// The window state that owns the [`ScrollState`].
    type S: State;

    /// Handle of the owning window state.
    fn state(self) -> StateId<Self::S>;

    /// Borrow the [`ScrollState`] from `state`.
    fn get(self, state: &Self::S) -> &ScrollState;

    /// Mutably borrow the [`ScrollState`] from `state`.
    fn get_mut(self, state: &mut Self::S) -> &mut ScrollState;
}

impl ScrollAt for StateId<ScrollState> {
    type S = ScrollState;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        self
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ScrollState {
        state
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ScrollState {
        state
    }
}

impl<S: State> ScrollAt for Lens<S, ScrollState> {
    type S = S;

    #[inline]
    fn state(self) -> StateId<Self::S> {
        Lens::state(self)
    }

    #[inline]
    fn get(self, state: &Self::S) -> &ScrollState {
        Lens::get(self, state)
    }

    #[inline]
    fn get_mut(self, state: &mut Self::S) -> &mut ScrollState {
        Lens::get_mut(self, state)
    }
}

/// What `ScrollPort`'s `Place` publishes into [`ScrollState`]: the
/// [`ScrollExtent`], the scale (device pixels per point) it was placed at
/// (which `ScrollPort`'s `Props` snaps the scroll translation on), and the
/// active [`ScrollAxes`] (for clamping [`ScrollState::at_start`]).
///
/// The scale rides in the cell `Props` already reads, so it is a tracked
/// input of the snap: a scale-only change (a window moved between a 2x and
/// a 1x display at the same logical size) re-runs every node's `Place`, and
/// this write then re-runs the snap. A steady or scrolling frame pays
/// nothing for it (no extra read, and `Place` does not run).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub(crate) struct Placed {
    pub(crate) extent: ScrollExtent,
    pub(crate) scale: f32,
    pub(crate) axes: ScrollAxes,
}

kui_core::state! {
    /// Window-scoped scroll state owned at setup (`Lease::insert_state`), or
    /// nested inside another state struct through [`ScrollState::new`] and
    /// addressed via [`ScrollAt`].
    ///
    /// One `ScrollState` belongs to one [`Scroll`] container: `ScrollPort`'s
    /// `Place` records that container's [`ScrollExtent`] into this state so
    /// `ScrollPort`'s `Props`, `ScrollBar`'s `Paint`/`Props`, and
    /// `ScrollFrame`'s wheel handler all derive from the latest content and
    /// viewport bounds.
    ///
    /// `stored_offset` holds the requested logical scroll offset `[x, y]` in
    /// points (`>= 0.0`), never rounded in app state (`F-310`): `kui-render` snaps the
    /// GPU scroll row to whole device pixels at `1x`/`2x` while preserving
    /// sub-pixel accumulation across trackpad events. [`Self::get_offset`]
    /// returns this stored offset (which may exceed the current maximum after
    /// content or viewport shrinks); [`Self::shown_offset`] returns the
    /// clamped offset actually drawn.
    pub struct ScrollState {
        pub(crate) stored_offset: Local<[f32; 2]>,
        // Written in Place, read in Paint (ScrollBar) and Props only: kept
        // private (no `&Local` accessor) so Build/Measure cannot read it and
        // trigger deferred phase-write violations.
        pub(crate) placed: Local<Placed>,
        // Tracked `[x, y]` flags: `true` while the clamped offset on that axis
        // is `0.0`. Written with `Local::edit_if` only when the clamped offset
        // crosses `0.0`, by the offset writers and `ScrollPort`'s `Place`.
        pub(crate) start_flags: [Local<bool>; 2],
        // Pending `[top, bottom]` vertical reveal span plus margin recorded
        // before the first `ScrollPort::place` (when viewport height is 0),
        // applied once inside that `Place`'s queued update closure (MT-D3 §3.6).
        pub(crate) pending_reveal: Untracked<Option<([f32; 2], f32)>>,
    }
}

impl ScrollState {
    /// Scroll state starting at `[0.0, 0.0]`. May be constructed top-level
    /// (`Lease::insert_state(ScrollState::new)`) or nested inside a parent
    /// state (`ScrollState::new(cx)`).
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self::at(cx, 0.0, 0.0)
    }

    /// Scroll state starting at `[x, y]` (clamped to finite non-negative points).
    pub fn at<S: Send + 'static>(cx: &mut StateCx<'_, S>, x: f32, y: f32) -> Self {
        Self {
            stored_offset: cx.local([sanitize_offset(x), sanitize_offset(y)]),
            placed: cx.local(Placed::default()),
            start_flags: [cx.local(true), cx.local(true)],
            pending_reveal: Untracked::new(None),
        }
    }

    /// The `Local<[f32; 2]>` cell holding the stored logical `[x, y]` offset.
    #[must_use]
    pub const fn offset(&self) -> &Local<[f32; 2]> {
        &self.stored_offset
    }

    /// Tracked `[x, y]` cells: `true` while the clamped scroll offset on that
    /// axis is `0.0`.
    ///
    /// Written with `Local::edit_if` only when the clamped offset crosses
    /// `0.0`, by the offset writers and `ScrollPort`'s `Place`. Read in
    /// `Paint` or `Props` only (never `Build` or `Measure`) so `Place` writes
    /// never trigger deferred phase writes.
    #[must_use]
    pub const fn at_start(&self) -> &[Local<bool>; 2] {
        &self.start_flags
    }

    /// Recompute `[x, y]` `at_start` flags against the current clamped offset,
    /// marking each axis with `edit_if` only when it crosses `0.0`.
    pub(crate) fn sync_at_start(&mut self, marks: &mut Marks) {
        let placed = *self.placed.current();
        let raw = *self.stored_offset.current();
        let max = max_offset(placed.extent, placed.axes);
        let clamped = clamp_offset(raw, max, placed.axes);
        let want = [clamped[0] == 0.0, clamped[1] == 0.0];
        for (axis, next) in want.into_iter().enumerate() {
            self.start_flags[axis].edit_if(marks, |cur| {
                if *cur == next {
                    ((), false)
                } else {
                    *cur = next;
                    ((), true)
                }
            });
        }
    }

    /// Write a precise logical `[x, y]` scroll offset (clamped to `>= 0.0`)
    /// directly inside a `Lease::update` / writer closure, marking `Props` only
    /// when the offset changes and [`Self::at_start`] only when a clamped axis
    /// crosses `0.0`.
    ///
    /// It cancels a pending reveal (one recorded while the port has placed no
    /// viewport height), even when the offset is unchanged: the last writer
    /// wins.
    pub fn set_offset_in(&mut self, marks: &mut Marks, x: f32, y: f32) {
        let next = [sanitize_offset(x), sanitize_offset(y)];
        *self.pending_reveal.get_mut() = None;
        self.stored_offset.set(marks, next);
        self.sync_at_start(marks);
    }

    /// Scroll vertically so `span = [top, bottom]` sits at least `margin`
    /// logical points inside the viewport, against the content height the
    /// port last placed. See [`Self::reveal_y_within`].
    ///
    /// While the port has placed no viewport height (before the first
    /// `ScrollPort::place`, or after a collapse to 0), records
    /// `(span, margin)` as a pending reveal that `ScrollPort::place` applies
    /// once in its existing update closure, at the next place with a
    /// viewport height.
    pub fn reveal_y(&mut self, marks: &mut Marks, span: [f32; 2], margin: f32) {
        let content_h = self.placed.current().extent.content.height;
        self.reveal_y_within(marks, span, margin, content_h);
    }

    /// Scroll vertically so `span = [top, bottom]` sits at least `margin`
    /// logical points inside the viewport, for content `content_h` points
    /// tall: a writer that changed the content in the same frame (before the
    /// port places it) passes the height it will have.
    ///
    /// The stored offset is clamped to `max(content_h, bottom) - viewport`,
    /// so no offset past the content's end is kept for later growth to
    /// release. An offset stored past that end is pulled back even when the
    /// span needs no scroll. `bottom` is taken on the port's device grid for
    /// that clamp: a span that ends inside the content's last device pixel
    /// ends with the content, so a `content_h` on the grid (as the port
    /// places it; see [`Self::placed_scale`]) stores the port's own end.
    ///
    /// While the port has placed no viewport height (before the first
    /// `ScrollPort::place`, or after a collapse to 0), records
    /// `(span, margin)` as a pending reveal that `ScrollPort::place` applies
    /// once at the next place with a viewport height, against the content
    /// it places.
    pub fn reveal_y_within(
        &mut self,
        marks: &mut Marks,
        span: [f32; 2],
        margin: f32,
        content_h: f32,
    ) {
        let top = sanitize_offset(span[0]);
        let bottom = sanitize_offset(span[1]).max(top);
        let margin = sanitize_offset(margin);
        let placed = *self.placed.current();
        let vp_h = placed.extent.viewport.height;
        if !vp_h.is_finite() || vp_h <= 0.0 {
            *self.pending_reveal.get_mut() = Some(([top, bottom], margin));
            return;
        }
        *self.pending_reveal.get_mut() = None;
        let raw = *self.stored_offset.current();
        // A port that does not scroll vertically draws y at 0.
        let content_h = if placed.axes.scrolls_y() {
            sanitize_offset(content_h)
        } else {
            0.0
        };
        let cur_y = raw[1].clamp(0.0, (content_h - vp_h).max(0.0));
        let span_h = bottom - top;
        let eff_margin = margin.min(((vp_h - span_h) * 0.5).max(0.0));
        let next_y = if top < cur_y + eff_margin {
            top - eff_margin
        } else if bottom > cur_y + vp_h - eff_margin {
            bottom + eff_margin - vp_h
        } else {
            cur_y
        };
        let max_y = if placed.axes.scrolls_y() {
            // A span that ends inside the content leaves the end at
            // `content_h`, on the grid: only one that ends past it snaps.
            // One compare tells a placed scale (finite and positive) from
            // 0.0. The two save each reveal 12 instructions (F-773).
            let bottom = if bottom > content_h && placed.scale > 0.0 {
                kui_core::layout::snap(bottom, placed.scale)
            } else {
                bottom
            };
            (content_h.max(bottom) - vp_h).max(0.0)
        } else {
            0.0
        };
        let next_y = next_y.clamp(0.0, max_y);
        if next_y != raw[1] {
            self.set_offset_in(marks, raw[0], next_y);
        }
    }

    /// Read the stored (unclamped) vertical offset, as the last writer left
    /// it.
    ///
    /// Takes `&mut self` like [`Self::shown_y`], for writers inside an update
    /// closure.
    #[must_use]
    pub fn stored_y(&mut self) -> f32 {
        self.stored_offset.current()[1]
    }

    /// Read the clamped vertical scroll offset currently drawn for `axes`.
    ///
    /// Takes `&mut self` intentionally so `Build` and `Measure` cannot read
    /// `placed` (written in `Place`).
    #[must_use]
    pub fn shown_y(&mut self, axes: ScrollAxes) -> f32 {
        let placed = *self.placed.current();
        let raw = *self.stored_offset.current();
        clamp_offset(raw, max_offset(placed.extent, axes), axes)[1]
    }

    /// Read the last placed viewport height in logical points (`0.0` before the
    /// first `ScrollPort::place`).
    ///
    /// Takes `&mut self` intentionally so `Build` and `Measure` cannot read
    /// `placed`.
    #[must_use]
    pub fn viewport_h(&mut self) -> f32 {
        self.placed.current().extent.viewport.height
    }

    /// Read the scale (device pixels per point) the port last placed at
    /// (`0.0` before the first `ScrollPort::place`). A placed scale is the
    /// window's, which kui-core keeps finite and positive
    /// (`Phases::set_viewport`), so `> 0.0` alone tells the two apart.
    ///
    /// The port's content and viewport sizes are on this scale's device
    /// grid, so a writer that computes the content's end itself snaps its
    /// own heights with it (`kui_core::layout::snap`) and stores the end the
    /// port will clamp to. Takes `&mut self` like [`Self::viewport_h`].
    #[must_use]
    pub fn placed_scale(&mut self) -> f32 {
        self.placed.current().scale
    }

    /// Drop a reveal recorded while the port has placed no viewport height
    /// (before the first `ScrollPort::place`; see [`Self::reveal_y_within`]),
    /// and return whether one was pending.
    ///
    /// A writer that moved what the pending span showed (rows written
    /// before the first frame) drops it and reveals again at the new span.
    /// Marks nothing: the pending reveal is untracked.
    pub fn cancel_pending_reveal(&mut self) -> bool {
        self.pending_reveal.get_mut().take().is_some()
    }

    /// Read the stored (unclamped) `[x, y]` logical scroll offset through
    /// `lease`.
    ///
    /// After content or viewport shrinks, this retains the previously stored
    /// offset until the next wheel input or [`Self::set_offset`]. Use
    /// [`Self::shown_offset`] for the clamped offset currently drawn.
    #[must_use]
    pub fn get_offset<A: ScrollAt>(lease: &Lease<'_>, state: A) -> [f32; 2] {
        lease
            .state(state.state())
            .map_or([0.0, 0.0], |root| *state.get(root).stored_offset.get(lease))
    }

    /// Read the last placed [`ScrollExtent`] (content and viewport sizes in
    /// logical points) through `lease`.
    #[must_use]
    pub fn extent<A: ScrollAt>(lease: &Lease<'_>, state: A) -> ScrollExtent {
        lease
            .state(state.state())
            .map_or(ScrollExtent::default(), |root| {
                state.get(root).placed.get(lease).extent
            })
    }

    /// Read the clamped `[x, y]` logical scroll offset currently drawn for
    /// `axes`, clamping [`Self::get_offset`] to [`Self::extent`].
    #[must_use]
    pub fn shown_offset<A: ScrollAt>(lease: &Lease<'_>, state: A, axes: ScrollAxes) -> [f32; 2] {
        let raw = Self::get_offset(lease, state);
        let max = max_offset(Self::extent(lease, state), axes);
        clamp_offset(raw, max, axes)
    }

    /// Write a precise logical `[x, y]` scroll offset (clamped to `>= 0.0`),
    /// marking `lane::Props` only when the offset actually changes, and
    /// updating [`Self::at_start`] only when a clamped axis crosses `0.0`.
    ///
    /// Like [`Self::set_offset_in`], it cancels a pending reveal, even when
    /// the offset is unchanged.
    pub fn set_offset<A: ScrollAt>(lease: &mut Lease<'_>, state: A, x: f32, y: f32) {
        let next = [sanitize_offset(x), sanitize_offset(y)];
        let cur = Self::get_offset(lease, state);
        let pending = lease
            .state(state.state())
            .is_some_and(|root| state.get(root).pending_reveal.get(lease).is_some());
        if next != cur || pending {
            lease.update(state.state(), |root, marks| {
                state.get_mut(root).set_offset_in(marks, next[0], next[1]);
            });
        }
    }
}

/// Which axes a [`Scroll`] container scrolls along.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ScrollAxes {
    /// Vertical scrolling only (default).
    #[default]
    Vertical,
    /// Horizontal scrolling only.
    Horizontal,
    /// Both vertical and horizontal scrolling.
    Both,
}

impl ScrollAxes {
    /// Whether horizontal scrolling is enabled.
    #[must_use]
    pub const fn scrolls_x(self) -> bool {
        matches!(self, Self::Horizontal | Self::Both)
    }

    /// Whether vertical scrolling is enabled.
    #[must_use]
    pub const fn scrolls_y(self) -> bool {
        matches!(self, Self::Vertical | Self::Both)
    }
}

/// A clipped scroll container named with [`crate::Ui::scroll`].
///
/// Mounts a three-node structure (`ScrollFrame`, `ScrollPort`, and optional
/// foreground `ScrollBar`) sharing one [`ScrollState`]. Each `Scroll` must own
/// its own [`ScrollState`].
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_widgets::{Elevation, Scroll, ScrollAxes, ScrollState};
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let st = phases.lease().insert_state(ScrollState::new);
/// let sc = Scroll::new(st)
///     .axes(ScrollAxes::Both)
///     .chassis(Elevation::Sunken)
///     .scrollbar(true);
/// assert_eq!(sc.axes, ScrollAxes::Both);
/// assert_eq!(sc.chassis, Some(Elevation::Sunken));
/// assert!(sc.scrollbar);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll<A: ScrollAt = StateId<ScrollState>> {
    /// Address of the [`ScrollState`] dedicated to this container.
    pub state: A,
    /// Scrollable axes (defaults to [`ScrollAxes::Vertical`]).
    pub axes: ScrollAxes,
    /// Optional elevation chassis drawn behind scrolled content; when set, the
    /// scroll port and scrollbar are inset inside the chassis rim and corners.
    pub chassis: Option<Elevation>,
    /// Whether to mount the foreground scrollbar overlay (defaults to `false`).
    pub scrollbar: bool,
}

impl<A: ScrollAt> Scroll<A> {
    /// A vertical scroll container backed by `state`, with no chassis and no
    /// scrollbar.
    #[must_use]
    pub const fn new(state: A) -> Self {
        Self {
            state,
            axes: ScrollAxes::Vertical,
            chassis: None,
            scrollbar: false,
        }
    }

    /// Scroll along `axes`.
    #[must_use]
    pub const fn axes(mut self, axes: ScrollAxes) -> Self {
        self.axes = axes;
        self
    }

    /// Vertical scrolling only.
    #[must_use]
    pub const fn vertical(self) -> Self {
        self.axes(ScrollAxes::Vertical)
    }

    /// Horizontal scrolling only.
    #[must_use]
    pub const fn horizontal(self) -> Self {
        self.axes(ScrollAxes::Horizontal)
    }

    /// Both vertical and horizontal scrolling.
    #[must_use]
    pub const fn both(self) -> Self {
        self.axes(ScrollAxes::Both)
    }

    /// Draw an [`Elevation`] chassis behind scrolled content and inset the
    /// viewport inside its rim and rounded corners.
    #[must_use]
    pub const fn chassis(mut self, elevation: Elevation) -> Self {
        self.chassis = Some(elevation);
        self
    }

    /// Enable or disable the foreground scrollbar overlay.
    #[must_use]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.scrollbar = show;
        self
    }

    pub(crate) const fn frame_props(&self) -> ScrollFrame<A> {
        ScrollFrame {
            state: self.state,
            axes: self.axes,
            chassis: self.chassis,
        }
    }

    pub(crate) const fn port_props(&self) -> ScrollPort<A> {
        ScrollPort {
            state: self.state,
            axes: self.axes,
        }
    }

    pub(crate) const fn bar_props(&self) -> ScrollBar<A> {
        ScrollBar {
            state: self.state,
            axes: self.axes,
        }
    }
}

/// Sanitize a scroll offset coordinate: finite and `>= 0.0`.
pub(crate) const fn sanitize_offset(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Maximum reachable `[x, y]` scroll offset for `extent` and `axes`.
pub(crate) const fn max_offset(extent: ScrollExtent, axes: ScrollAxes) -> [f32; 2] {
    let max_x = if axes.scrolls_x() {
        (extent.content.width - extent.viewport.width).max(0.0)
    } else {
        0.0
    };
    let max_y = if axes.scrolls_y() {
        (extent.content.height - extent.viewport.height).max(0.0)
    } else {
        0.0
    };
    [max_x, max_y]
}

/// Clamp `raw` scroll offset to `[0, max]` along each enabled axis.
pub(crate) fn clamp_offset(raw: [f32; 2], max: [f32; 2], axes: ScrollAxes) -> [f32; 2] {
    [
        if axes.scrolls_x() {
            sanitize_offset(raw[0]).clamp(0.0, max[0])
        } else {
            0.0
        },
        if axes.scrolls_y() {
            sanitize_offset(raw[1]).clamp(0.0, max[1])
        } else {
            0.0
        },
    ]
}

/// The inset, in points, that keeps what a chassis holds inside its rim.
///
/// An axis-aligned box inset by it clears both the recipe's rim
/// (`border_w`) and its rounded corners: a scroll's port and scrollbar,
/// and a dashboard tile's content, sit inside it.
#[must_use]
pub fn chassis_inset(recipe: &Recipe) -> f32 {
    let b = non_negative(recipe.border_w);
    let radii = recipe.radius.radii();
    let r = non_negative(radii.top_left)
        .max(non_negative(radii.top_right))
        .max(non_negative(radii.bottom_right))
        .max(non_negative(radii.bottom_left));
    let r_in = (r - b).max(0.0);
    // At 45 degrees inside a circular corner of outer radius `r` and inner
    // radius `r_in`, an axis-aligned inner box clears the arc when
    // `inset >= r - r_in / sqrt(2)`.
    let corner_clear = (r - r_in * std::f32::consts::FRAC_1_SQRT_2).ceil();
    b.max(corner_clear)
}

/// Axis of a scrollbar track/thumb strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BarAxis {
    Vertical,
    Horizontal,
}

/// Pure track and thumb layout for one scrollbar axis, shared by
/// [`ScrollBarBody`]'s `paint` and `props`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BarGeometry {
    /// Track bounds `[x0, y0, x1, y1]` in `ScrollBar`-local logical points.
    pub(crate) track: [f32; 4],
    /// Thumb length along the scroll axis, in logical points.
    pub(crate) thumb: f32,
    /// Maximum thumb translation along the scroll axis (`track_len - thumb`).
    pub(crate) travel: f32,
}

/// Compute track and thumb geometry for `axis` within `extent.viewport`, or
/// `None` when the axis does not overflow or the viewport has no room.
pub(crate) fn bar_geometry(
    extent: ScrollExtent,
    axis: BarAxis,
    both: bool,
    m: ScrollMetrics,
) -> Option<BarGeometry> {
    let vw = extent.viewport.width;
    let vh = extent.viewport.height;
    if vw <= 0.0 || vh <= 0.0 {
        return None;
    }
    let t = non_negative(m.thickness);
    let inset = non_negative(m.inset);
    let min_thumb = non_negative(m.min_thumb);
    if t <= 0.0 {
        return None;
    }
    let corner = if both { t + inset } else { 0.0 };
    match axis {
        BarAxis::Vertical => {
            if extent.content.height <= vh {
                return None;
            }
            let x1 = vw - inset;
            let x0 = x1 - t;
            let y0 = inset;
            let y1 = vh - inset - corner;
            let track_len = y1 - y0;
            if x0 < 0.0 || x1 <= x0 || track_len <= 0.0 {
                return None;
            }
            let thumb = (track_len * (vh / extent.content.height))
                .max(min_thumb)
                .min(track_len);
            let travel = (track_len - thumb).max(0.0);
            Some(BarGeometry {
                track: [x0, y0, x1, y1],
                thumb,
                travel,
            })
        }
        BarAxis::Horizontal => {
            if extent.content.width <= vw {
                return None;
            }
            let y1 = vh - inset;
            let y0 = y1 - t;
            let x0 = inset;
            let x1 = vw - inset - corner;
            let track_len = x1 - x0;
            if y0 < 0.0 || y1 <= y0 || track_len <= 0.0 {
                return None;
            }
            let thumb = (track_len * (vw / extent.content.width))
                .max(min_thumb)
                .min(track_len);
            let travel = (track_len - thumb).max(0.0);
            Some(BarGeometry {
                track: [x0, y0, x1, y1],
                thumb,
                travel,
            })
        }
    }
}

/// Compute `[vertical, horizontal]` scrollbar geometries for `extent`, `axes`,
/// and `m` (the single source of truth shared by [`ScrollBarBody`]'s `paint`
/// and `props`), reserving the bottom-right corner when both axes show.
pub(crate) fn bars(
    extent: ScrollExtent,
    axes: ScrollAxes,
    m: ScrollMetrics,
) -> [Option<BarGeometry>; 2] {
    let vw = extent.viewport.width;
    let vh = extent.viewport.height;
    if vw <= 0.0 || vh <= 0.0 {
        return [None, None];
    }
    let show_y = axes.scrolls_y() && extent.content.height > vh;
    let show_x = axes.scrolls_x() && extent.content.width > vw;
    let both = show_x && show_y;
    let y = show_y
        .then(|| bar_geometry(extent, BarAxis::Vertical, both, m))
        .flatten();
    let x = show_x
        .then(|| bar_geometry(extent, BarAxis::Horizontal, both, m))
        .flatten();
    [y, x]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feel::{Finish, Part};
    use crate::probe;

    #[test]
    fn chassis_inset_clears_rim_and_rounded_corners() {
        let deck = probe::FEEL.recipe(Part::BASE, Finish::Neutral);
        assert_eq!(chassis_inset(deck), 0.0);

        let bay = probe::FEEL.recipe(Part::SUNKEN, Finish::Neutral);
        let d = chassis_inset(bay);
        assert!(d >= bay.border_w);
        // Corner of the inset port `(d, d)` lies strictly inside `SUNKEN`'s inner
        // corner radius (`r - border_w = 9.0` centered at `(10.0, 10.0)`).
        let r = bay.radius.radii().top_left;
        let r_in = r - bay.border_w;
        let dist_sq = (r - d).powi(2) + (r - d).powi(2);
        assert!(
            dist_sq <= r_in * r_in,
            "d={d} dist_sq={dist_sq} r_in^2={}",
            r_in * r_in
        );
    }

    #[test]
    fn bar_geometry_scales_thumb_and_reserves_corner_when_both() {
        let m = probe::FEEL.scroll_metrics();
        let ext = ScrollExtent {
            content: Size::new(200.0, 400.0),
            viewport: Size::new(200.0, 100.0),
        };
        let g1 = bar_geometry(ext, BarAxis::Vertical, false, m).unwrap();
        assert_eq!(g1.track, [192.0, 2.0, 198.0, 98.0]);
        assert!((g1.thumb - 24.0).abs() < 1e-4);
        assert!((g1.travel - 72.0).abs() < 1e-4);

        // Doubling content halves proportional thumb when above min_thumb.
        let tall_vp = ScrollExtent {
            content: Size::new(200.0, 800.0),
            viewport: Size::new(200.0, 200.0),
        };
        let double_tall = ScrollExtent {
            content: Size::new(200.0, 1600.0),
            viewport: Size::new(200.0, 200.0),
        };
        let ga = bar_geometry(tall_vp, BarAxis::Vertical, false, m).unwrap();
        let gb = bar_geometry(double_tall, BarAxis::Vertical, false, m).unwrap();
        assert!((ga.thumb - 2.0 * gb.thumb).abs() < 1e-3);

        // No overflow or zero viewport returns None.
        assert!(
            bar_geometry(
                ScrollExtent {
                    content: Size::new(200.0, 100.0),
                    viewport: Size::new(200.0, 100.0),
                },
                BarAxis::Vertical,
                false,
                m,
            )
            .is_none()
        );
        assert!(
            bar_geometry(
                ScrollExtent {
                    content: Size::new(200.0, 400.0),
                    viewport: Size::new(200.0, 0.0),
                },
                BarAxis::Vertical,
                false,
                m,
            )
            .is_none()
        );

        // When both axes show, tracks stop short of the bottom-right corner.
        let both_ext = ScrollExtent {
            content: Size::new(600.0, 600.0),
            viewport: Size::new(200.0, 200.0),
        };
        let gv = bar_geometry(both_ext, BarAxis::Vertical, true, m).unwrap();
        let gh = bar_geometry(both_ext, BarAxis::Horizontal, true, m).unwrap();
        assert!(gv.track[3] <= gh.track[1]);
        assert!(gh.track[2] <= gv.track[0]);
    }

    #[test]
    fn bars_computes_visibility_and_corner_consistently() {
        let m = probe::FEEL.scroll_metrics();
        let both_ext = ScrollExtent {
            content: Size::new(600.0, 600.0),
            viewport: Size::new(200.0, 200.0),
        };
        let [vy, vx] = bars(both_ext, ScrollAxes::Vertical, m);
        assert!(vy.is_some());
        assert!(vx.is_none());

        let [hy, hx] = bars(both_ext, ScrollAxes::Horizontal, m);
        assert!(hy.is_none());
        assert!(hx.is_some());

        // Single overflowing axis under ScrollAxes::Both does not reserve corner.
        let y_only_ext = ScrollExtent {
            content: Size::new(200.0, 600.0),
            viewport: Size::new(200.0, 200.0),
        };
        let [vert_only, horiz_only] = bars(y_only_ext, ScrollAxes::Both, m);
        assert_eq!(
            vert_only,
            bar_geometry(y_only_ext, BarAxis::Vertical, false, m)
        );
        assert!(horiz_only.is_none());

        // Both overflowing under ScrollAxes::Both reserves bottom-right corner.
        let [vert_both, horiz_both] = bars(both_ext, ScrollAxes::Both, m);
        let gy = vert_both.unwrap();
        let gx = horiz_both.unwrap();
        assert_eq!(
            gy,
            bar_geometry(both_ext, BarAxis::Vertical, true, m).unwrap()
        );
        assert_eq!(
            gx,
            bar_geometry(both_ext, BarAxis::Horizontal, true, m).unwrap()
        );
        assert!(gy.track[3] <= gx.track[1]);
        assert!(gx.track[2] <= gy.track[0]);
        assert!(gy.track[3] < vy.unwrap().track[3]);
    }
}
