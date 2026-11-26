//! [`Scroll`]: a clipped, wheel- and trackpad-driven scroll container built on
//! `kui-core`'s `child_row` seam (`R5-3`) and `kui-render`'s `RowKind::Scroll`
//! transform (`F-310`).
//!
//! A [`Scroll`] mounts as a segment root with `rows: 1` and `.child_row(0)`:
//! - Its optional chassis ([`Elevation`]) draws on `origin_row`, outside the
//!   scroll translation and viewport clip, using palette tokens alone (zero
//!   literal colours).
//! - Its descendants inherit `row(0)` (`RowKind::Scroll`), so scrolling updates
//!   only [`ScrollState`]'s `Local<[f32; 2]>` offset and runs **`0` Build, `0`
//!   Measure, `0` Place, `0` Paint, `1` Props, `0` record bytes, `1`
//!   `RowWrite`, and `0` steady-frame heap allocations**.
//! - `Place` publishes the container's measured [`ScrollExtent`] (content and
//!   viewport sizes) into a private `Local<ScrollExtent>` on [`ScrollState`],
//!   and `Props` reads both `extent` and `offset`. Viewport resizes, content
//!   resizes, and direct-child mounts/unmounts that change the extent therefore
//!   re-run `Props` in the same frame (`0` Paint, `0` deferred writes) while
//!   ignoring sibling edits that leave the extent unchanged.
//! - `Props` publishes `(-offset.x, -offset.y)` via
//!   [`PropsCx::set_child_offset`] so pointer hit-testing and
//!   [`kui_core::phase::Phases::rehover`] track scrolled children accurately
//!   and clip hits to `[0, 0, viewport_w, viewport_h]`. When either viewport
//!   side is `<= 0.0`, `Props` sets the scroll row's opacity to `0.0` so
//!   zero descendant pixels draw.

use kui_core::cells::Local;
use kui_core::input::{Event, Handled, Point};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, NodeKind, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, EventCx, Lease, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, StateCx, StateId, lane,
};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::look::{WidgetInput, WidgetProps};
use crate::surface::Elevation;

/// The scroll container's node kind.
const KIND: NodeKind = NodeKind::new(6);

/// Largest quad cap of any optional chassis [`Elevation`].
const CHASSIS_MAX_CAP: u32 = {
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

/// Reserve covering any chassis elevation so rebinding never grows a chunk.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Quad, CHASSIS_MAX_CAP);

/// The content and viewport dimensions last placed by a [`Scroll`] container,
/// in logical points.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ScrollExtent {
    /// Maximum width and height across the container's direct children.
    pub content: Size,
    /// Committed logical size of the [`Scroll`] container itself.
    pub viewport: Size,
}

kui_core::state! {
    /// Window-scoped scroll state owned at setup (`Lease::insert_state`).
    ///
    /// One `ScrollState` belongs to one [`Scroll`] container: `Place` records
    /// that container's [`ScrollExtent`] into this state so `Props` and wheel
    /// handling can clamp against the latest content and viewport bounds.
    ///
    /// `offset` stores the requested logical scroll offset `[x, y]` in points
    /// (`>= 0.0`), never rounded in app state (`F-310`): `kui-render` snaps the
    /// GPU scroll row to whole device pixels at `1x`/`2x` while preserving
    /// sub-pixel accumulation across trackpad events. [`Self::get_offset`]
    /// returns this stored offset (which may exceed the current maximum after
    /// content or viewport shrinks); [`Self::shown_offset`] returns the
    /// clamped offset actually drawn.
    pub struct ScrollState {
        offset: Local<[f32; 2]>,
        // Written in Place, read in Props only: kept private (no `&Local`
        // accessor) so Build/Measure cannot read it and trigger deferred
        // phase-write violations.
        extent: Local<ScrollExtent>,
    }
}

impl ScrollState {
    /// Scroll state starting at `[0.0, 0.0]`.
    pub fn new(cx: &mut StateCx<'_, Self>) -> Self {
        Self::at(cx, 0.0, 0.0)
    }

    /// Scroll state starting at `[x, y]` (clamped to finite non-negative points).
    pub fn at(cx: &mut StateCx<'_, Self>, x: f32, y: f32) -> Self {
        Self {
            offset: cx.local([sanitize_offset(x), sanitize_offset(y)]),
            extent: cx.local(ScrollExtent::default()),
        }
    }

    /// The `Local<[f32; 2]>` cell holding the stored logical `[x, y]` offset.
    pub const fn offset(&self) -> &Local<[f32; 2]> {
        &self.offset
    }

    /// Read the stored (unclamped) `[x, y]` logical scroll offset through
    /// `lease`.
    ///
    /// After content or viewport shrinks, this retains the previously stored
    /// offset until the next wheel input or [`Self::set_offset`]. Use
    /// [`Self::shown_offset`] for the clamped offset currently drawn.
    pub fn get_offset(lease: &Lease<'_>, state: StateId<Self>) -> [f32; 2] {
        lease
            .state(state)
            .map_or([0.0, 0.0], |st| *st.offset.get(lease))
    }

    /// Read the last placed [`ScrollExtent`] (content and viewport sizes in
    /// logical points) through `lease`.
    pub fn extent(lease: &Lease<'_>, state: StateId<Self>) -> ScrollExtent {
        lease
            .state(state)
            .map_or(ScrollExtent::default(), |st| *st.extent.get(lease))
    }

    /// Read the clamped `[x, y]` logical scroll offset currently drawn for
    /// `axes`, clamping [`Self::get_offset`] to [`Self::extent`].
    pub fn shown_offset(lease: &Lease<'_>, state: StateId<Self>, axes: ScrollAxes) -> [f32; 2] {
        let raw = Self::get_offset(lease, state);
        let max = max_offset(Self::extent(lease, state), axes);
        clamp_offset(raw, max, axes)
    }

    /// Write a precise logical `[x, y]` scroll offset (clamped to `>= 0.0`),
    /// marking `lane::Props` only when the offset actually changes.
    pub fn set_offset(lease: &mut Lease<'_>, state: StateId<Self>, x: f32, y: f32) {
        let next = [sanitize_offset(x), sanitize_offset(y)];
        let cur = Self::get_offset(lease, state);
        if next != cur {
            lease.update(state, |st, marks| {
                st.offset.set(marks, next);
            });
        }
    }
}

/// Sanitize a scroll offset coordinate: finite and `>= 0.0`.
const fn sanitize_offset(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

/// Maximum reachable `[x, y]` scroll offset for `extent` and `axes`.
const fn max_offset(extent: ScrollExtent, axes: ScrollAxes) -> [f32; 2] {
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
    pub const fn scrolls_x(self) -> bool {
        matches!(self, Self::Horizontal | Self::Both)
    }

    /// Whether vertical scrolling is enabled.
    pub const fn scrolls_y(self) -> bool {
        matches!(self, Self::Vertical | Self::Both)
    }
}

/// A clipped scroll container named with [`crate::Ui::scroll`].
///
/// Mounts with `SegmentSpec { root: true, overlay: false }`, `rows: 1`, and
/// `.child_row(0)` so all descendants inherit the container's `RowKind::Scroll`
/// transform while its optional chassis draws on `origin_row` outside the
/// scroll offset and viewport clip.
///
/// Each `Scroll` must own its own [`ScrollState`].
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_widgets::{Elevation, Scroll, ScrollAxes, ScrollState};
///
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let st = phases.lease().insert_state(ScrollState::new);
/// let sc = Scroll::new(st).axes(ScrollAxes::Both).chassis(Elevation::Bay);
/// assert_eq!(sc.axes, ScrollAxes::Both);
/// assert_eq!(sc.chassis, Some(Elevation::Bay));
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    /// Window-scoped scroll state dedicated to this container.
    pub state: StateId<ScrollState>,
    /// Scrollable axes (defaults to [`ScrollAxes::Vertical`]).
    pub axes: ScrollAxes,
    /// Optional elevation chassis drawn on `origin_row` behind scrolled
    /// content.
    ///
    /// Scrolled content currently clips to the container's outer bounds; wrap
    /// children in `ui.padding(...)` when clearance inside a chassis rim or
    /// corner radius is desired.
    pub chassis: Option<Elevation>,
}

impl Scroll {
    /// A vertical scroll container backed by `state`, with no chassis.
    #[must_use]
    pub const fn new(state: StateId<ScrollState>) -> Self {
        Self {
            state,
            axes: ScrollAxes::Vertical,
            chassis: None,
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

    /// Draw an [`Elevation`] chassis on `origin_row` behind scrolled content.
    #[must_use]
    pub const fn chassis(mut self, elevation: Elevation) -> Self {
        self.chassis = Some(elevation);
        self
    }

    /// Mount spec: segment root with 1 owned row assigned as `child_row(0)`,
    /// pointer + scroll-axis flags, and full chassis quad reserve.
    pub(crate) fn spec(&self) -> MountSpec {
        let mut flags = NodeFlags::POINTER;
        if self.axes.scrolls_x() {
            flags |= NodeFlags::SCROLLS_X;
        }
        if self.axes.scrolls_y() {
            flags |= NodeFlags::SCROLLS_Y;
        }
        MountSpec {
            flags,
            reserve: RESERVE,
            rows: 1,
            ..MountSpec::new(KIND)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        }
    }
}

/// [`Scroll`]'s body; scroll offset and placed extent live in [`ScrollState`].
pub struct ScrollBody(());

impl ScrollBody {
    pub(crate) const fn new() -> Self {
        Self(())
    }
}

/// Clamp `raw` scroll offset to `[0, max]` along each enabled axis.
fn clamp_offset(raw: [f32; 2], max: [f32; 2], axes: ScrollAxes) -> [f32; 2] {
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

impl Body for ScrollBody {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let scroll = rd.widget::<Scroll>();
        let c = cx.constraints();
        let inner = Constraints {
            min: Size::ZERO,
            max: Size::new(
                if scroll.axes.scrolls_x() {
                    f32::INFINITY
                } else {
                    c.max.width
                },
                if scroll.axes.scrolls_y() {
                    f32::INFINITY
                } else {
                    c.max.height
                },
            ),
        };
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let measured = cx.measure(child, inner);
            content = Size::new(
                content.width.max(measured.width),
                content.height.max(measured.height),
            );
        }
        c.constrain(content)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let scroll = rd.widget::<Scroll>();
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, 0.0);
            let child_size = cx.child_size(child);
            content = Size::new(
                content.width.max(child_size.width),
                content.height.max(child_size.height),
            );
        }
        let next_extent = ScrollExtent {
            content,
            viewport: cx.size(),
        };
        cx.update(scroll.state, move |st, marks| {
            st.extent.set(marks, next_extent);
        });
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let scroll = rd.widget::<Scroll>();
        if let Some(elevation) = scroll.chassis {
            let look = scroll.look;
            let size = cx.size();
            let recipe = look.read(rd).recipe(rd, elevation.part(), Finish::Neutral);
            let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
            let _ink = paint_part(cx, look, part);
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let scroll = rd.widget::<Scroll>();
        let st = rd.state(scroll.state);
        let extent = *rd.local(&st.extent);
        let raw = *rd.local(&st.offset);
        let max = max_offset(extent, scroll.axes);
        let [sx, sy] = clamp_offset(raw, max, scroll.axes);
        if let Some(scroll_id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(-sx, -sy);
            if extent.viewport.width <= 0.0 || extent.viewport.height <= 0.0 {
                row.opacity = 0.0;
            } else {
                row.params = [0.0, 0.0, extent.viewport.width, extent.viewport.height];
            }
            cx.delta().write_row(scroll_id, row);
        }
        cx.set_child_offset(-sx, -sy);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(scroll) = cx.widget::<Scroll>() else {
            return Handled::No;
        };
        let (state, axes) = (scroll.state, scroll.axes);
        match *event {
            Event::Wheel { delta, .. } => {
                if delta == Point::ZERO {
                    return Handled::No;
                }
                let dx = if axes.scrolls_x() && delta.x.is_finite() {
                    delta.x
                } else {
                    0.0
                };
                let dy = if axes.scrolls_y() && delta.y.is_finite() {
                    delta.y
                } else {
                    0.0
                };
                if dx == 0.0 && dy == 0.0 {
                    return Handled::No;
                }
                let extent = ScrollState::extent(cx.lease(), state);
                let max = max_offset(extent, axes);
                let cur = ScrollState::get_offset(cx.lease(), state);
                let clamped = clamp_offset(cur, max, axes);
                let next = clamp_offset([clamped[0] - dx, clamped[1] - dy], max, axes);
                if next == clamped {
                    return Handled::No;
                }
                cx.lease().update(state, |st, marks| {
                    st.offset.set(marks, next);
                });
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}
