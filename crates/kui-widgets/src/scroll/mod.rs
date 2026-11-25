//! [`Scroll`]: a clipped, wheel- and trackpad-driven scroll container built on
//! `kui-core`'s `child_row` seam (`R5-3`) and `kui-render`'s `RowKind::Scroll`
//! transform (`F-310`).
//!
//! A [`Scroll`] mounts as a segment root with `rows: 1` and `.child_row(0)`:
//! - Its own optional chassis ([`Elevation`]) and optional scrollbar track/thumb
//!   draw on `origin_row`, outside the scroll translation and viewport clip,
//!   using palette [`Token`]s alone (zero literal colours).
//! - Its descendants inherit `row(0)` (`RowKind::Scroll`), so scrolling updates
//!   only [`ScrollState`]'s `Local<[f32; 2]>` offset and runs **`0` Build, `0`
//!   Measure, `0` Place, `0` Paint, `1` Props, `0` record bytes, `1` `RowWrite`,
//!   and `0` steady-frame heap allocations** (when `scrollbar` is off).
//! - `Props` also publishes `(-offset.x, -offset.y)` via
//!   [`PropsCx::set_child_offset`] so pointer hit-testing and
//!   [`kui_core::phase::Phases::rehover`] track scrolled children accurately and
//!   clip hits to `[0, 0, viewport_w, viewport_h]`.

use kui_core::cells::Local;
use kui_core::input::{Event, Handled, Point};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind, RecordReserve, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Body, EventCx, Lease, MeasureCx, PAINT, PaintCx, PlaceCx, PropsCx, Rd, StateCx, StateId, lane,
};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::look::{WidgetInput, WidgetProps};
use crate::surface::Elevation;
use crate::theme::Token;

/// Paint's lane bit, marked when optional scrollbar thumb hover changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// The scroll container's node kind.
const KIND: NodeKind = NodeKind::new(6);

/// Scrollbar track thickness in logical points.
pub const SCROLLBAR_THICKNESS: f32 = 6.0;

/// Scrollbar margin from the viewport edge in logical points.
pub const SCROLLBAR_INSET: f32 = 2.0;

/// Minimum scrollbar thumb length in logical points.
pub const SCROLLBAR_MIN_THUMB: f32 = 24.0;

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

/// Reserve covering any chassis elevation plus up to two scrollbar tracks and
/// two thumbs (vertical + horizontal), so rebinding never grows a chunk.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Quad, CHASSIS_MAX_CAP + 4);

kui_core::state! {
    /// Window-scoped scroll offset owned at setup (`Lease::insert_state`).
    ///
    /// Stores the precise logical scroll offset `[x, y]` in points (`>= 0.0`),
    /// never rounded in app state (`F-310`): `kui-render` snaps the GPU scroll
    /// row to whole device pixels at `1x`/`2x` while preserving sub-pixel
    /// accumulation across trackpad events.
    pub struct ScrollState {
        offset: Local<[f32; 2]>,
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
        }
    }

    /// The `Local<[f32; 2]>` cell holding the precise logical `[x, y]` offset.
    pub const fn offset(&self) -> &Local<[f32; 2]> {
        &self.offset
    }

    /// Read the current `[x, y]` logical scroll offset through `lease`.
    pub fn get_offset(lease: &Lease<'_>, state: StateId<Self>) -> [f32; 2] {
        lease
            .state(state)
            .map_or([0.0, 0.0], |st| *st.offset.get(lease))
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
/// transform while its optional chassis and scrollbar draw on `origin_row`
/// outside the scroll offset and viewport clip.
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
/// assert!(!sc.scrollbar);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scroll {
    /// Window-scoped scroll offset state.
    pub state: StateId<ScrollState>,
    /// Scrollable axes (defaults to [`ScrollAxes::Vertical`]).
    pub axes: ScrollAxes,
    /// Optional elevation chassis drawn on `origin_row` behind scrolled
    /// content.
    pub chassis: Option<Elevation>,
    /// Whether to draw proportional scrollbar track & thumb overlays on
    /// `origin_row` (palette tokens only; `false` by default for strict
    /// `0 Paint` / `0 record bytes` scrolling).
    pub scrollbar: bool,
}

impl Scroll {
    /// A vertical scroll container backed by `state`, with no chassis and
    /// `scrollbar: false`.
    #[must_use]
    pub const fn new(state: StateId<ScrollState>) -> Self {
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

    /// Draw an [`Elevation`] chassis on `origin_row` behind scrolled content.
    #[must_use]
    pub const fn chassis(mut self, elevation: Elevation) -> Self {
        self.chassis = Some(elevation);
        self
    }

    /// Enable or disable the theme-token scrollbar overlay on `origin_row`.
    #[must_use]
    pub const fn scrollbar(mut self, show: bool) -> Self {
        self.scrollbar = show;
        self
    }

    /// Mount spec: segment root with 1 owned row assigned as `child_row(0)`,
    /// pointer + scroll-axis flags, and full chassis + scrollbar quad reserve.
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

/// [`Scroll`]'s body: caches measured content extent from `Place` and transient
/// scrollbar thumb hover state; the scroll offset itself lives in
/// [`ScrollState`].
pub struct ScrollBody {
    content: Size,
    thumb_hovered: bool,
}

impl ScrollBody {
    pub(crate) const fn new() -> Self {
        Self {
            content: Size::ZERO,
            thumb_hovered: false,
        }
    }

    /// Last placed content size in logical points.
    pub const fn content_size(&self) -> Size {
        self.content
    }

    /// Maximum reachable `[x, y]` scroll offset for `viewport` and `axes`.
    pub const fn max_offset(&self, viewport: Size, axes: ScrollAxes) -> [f32; 2] {
        let max_x = if axes.scrolls_x() {
            (self.content.width - viewport.width).max(0.0)
        } else {
            0.0
        };
        let max_y = if axes.scrolls_y() {
            (self.content.height - viewport.height).max(0.0)
        } else {
            0.0
        };
        [max_x, max_y]
    }

    /// Whether `at` (in viewport-local points) lies over the vertical or
    /// horizontal scrollbar strip.
    fn over_scrollbar(&self, at: Point, viewport: Size, axes: ScrollAxes) -> bool {
        let [max_x, max_y] = self.max_offset(viewport, axes);
        let strip = SCROLLBAR_THICKNESS + 2.0 * SCROLLBAR_INSET;
        let hit_y = max_y > 0.0
            && at.x >= viewport.width - strip
            && at.x <= viewport.width
            && at.y >= 0.0
            && at.y <= viewport.height;
        let hit_x = max_x > 0.0
            && at.y >= viewport.height - strip
            && at.y <= viewport.height
            && at.x >= 0.0
            && at.x <= viewport.width;
        hit_y || hit_x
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

/// Paint proportional vertical and/or horizontal scrollbar track + thumb quads
/// on `origin_row` using palette [`Token`]s alone (zero literal colours).
fn paint_scrollbars(
    cx: &mut PaintCx<'_>,
    look: crate::Look,
    viewport: Size,
    content: Size,
    offset: [f32; 2],
    axes: ScrollAxes,
    hovered: bool,
) {
    let radius = CornerRadii::all(SCROLLBAR_THICKNESS * 0.5);
    let track_paint = look.paint(Token::ScrollTrack);
    let thumb_paint = look.paint(if hovered {
        Token::ScrollThumbHover
    } else {
        Token::ScrollThumb
    });
    let both_overflow = axes.scrolls_x()
        && axes.scrolls_y()
        && content.width > viewport.width
        && content.height > viewport.height;
    let corner_pad = if both_overflow {
        SCROLLBAR_THICKNESS + 2.0 * SCROLLBAR_INSET
    } else {
        0.0
    };

    if axes.scrolls_y()
        && content.height > viewport.height
        && viewport.height > 2.0 * SCROLLBAR_INSET
    {
        let track_h = (viewport.height - 2.0 * SCROLLBAR_INSET - corner_pad).max(0.0);
        if track_h > 0.0 {
            let x1 = viewport.width - SCROLLBAR_INSET;
            let x0 = (x1 - SCROLLBAR_THICKNESS).max(0.0);
            let y0 = SCROLLBAR_INSET;
            cx.fill_rrect([x0, y0, x1, y0 + track_h], radius, track_paint);
            let thumb_h = ((viewport.height / content.height) * track_h)
                .clamp(SCROLLBAR_MIN_THUMB.min(track_h), track_h);
            let max_y = (content.height - viewport.height).max(0.0);
            let frac = if max_y > 0.0 {
                (offset[1] / max_y).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let ty0 = y0 + frac * (track_h - thumb_h);
            cx.fill_rrect([x0, ty0, x1, ty0 + thumb_h], radius, thumb_paint);
        }
    }

    if axes.scrolls_x() && content.width > viewport.width && viewport.width > 2.0 * SCROLLBAR_INSET
    {
        let track_w = (viewport.width - 2.0 * SCROLLBAR_INSET - corner_pad).max(0.0);
        if track_w > 0.0 {
            let y1 = viewport.height - SCROLLBAR_INSET;
            let y0 = (y1 - SCROLLBAR_THICKNESS).max(0.0);
            let x0 = SCROLLBAR_INSET;
            cx.fill_rrect([x0, y0, x0 + track_w, y1], radius, track_paint);
            let thumb_w = ((viewport.width / content.width) * track_w)
                .clamp(SCROLLBAR_MIN_THUMB.min(track_w), track_w);
            let max_x = (content.width - viewport.width).max(0.0);
            let frac = if max_x > 0.0 {
                (offset[0] / max_x).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let tx0 = x0 + frac * (track_w - thumb_w);
            cx.fill_rrect([tx0, y0, tx0 + thumb_w, y1], radius, thumb_paint);
        }
    }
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

    fn place(&mut self, _rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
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
        self.content = content;
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let scroll = rd.widget::<Scroll>();
        let look = scroll.look;
        let size = cx.size();
        if let Some(elevation) = scroll.chassis {
            let recipe = look.read(rd).recipe(rd, elevation.part(), Finish::Neutral);
            let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
            let _ink = paint_part(cx, look, part);
        }
        if scroll.scrollbar {
            let raw = *rd.local(&rd.state(scroll.state).offset);
            let max = self.max_offset(size, scroll.axes);
            let clamped = clamp_offset(raw, max, scroll.axes);
            paint_scrollbars(
                cx,
                look,
                size,
                self.content,
                clamped,
                scroll.axes,
                self.thumb_hovered,
            );
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let scroll = rd.widget::<Scroll>();
        let raw = *rd.local(&rd.state(scroll.state).offset);
        let viewport = cx.size();
        let max = self.max_offset(viewport, scroll.axes);
        let [sx, sy] = clamp_offset(raw, max, scroll.axes);
        if let Some(scroll_id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(-sx, -sy);
            row.params = [0.0, 0.0, viewport.width, viewport.height];
            cx.delta().write_row(scroll_id, row);
        }
        cx.set_child_offset(-sx, -sy);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(scroll) = cx.widget::<Scroll>() else {
            return Handled::No;
        };
        let (state, axes, scrollbar) = (scroll.state, scroll.axes, scroll.scrollbar);
        match *event {
            Event::Move { at } if scrollbar => {
                let hovered = self.over_scrollbar(at, cx.size(), axes);
                if hovered != self.thumb_hovered {
                    self.thumb_hovered = hovered;
                    let node = cx.node();
                    cx.lease().dirty(node, PAINT_LANE);
                }
                Handled::No
            }
            Event::Leave if scrollbar => {
                if self.thumb_hovered {
                    self.thumb_hovered = false;
                    let node = cx.node();
                    cx.lease().dirty(node, PAINT_LANE);
                }
                Handled::No
            }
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
                let max = self.max_offset(cx.size(), axes);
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
