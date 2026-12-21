//! The sideways scroll of a table that pins its first column
//! ([`crate::Table::pinned`]): its model ([`HScroll`], nested in
//! [`TableState`]), its [`ScrollAt`] ([`TableXScroll`]), and the port that
//! shows a pane's columns through it ([`XPortNode`]).
//!
//! Three ports (the head's, the rows' and the totals row's) read one offset
//! in Props, so a sideways scroll writes three translation rows and paints
//! nothing. Only the rows' port publishes what it scrolls over (its
//! content and its viewport): the others read that extent and the offset.

use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::input::CursorIcon;
use kui_core::layout::{Axis, Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{
    Body, BuildCx, CursorCx, Lens, Marks, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, State, StateCx,
    StateId, lane,
};
use kui_records::{RowIndex, RowKind, RowLocal};
use kui_widgets::{
    Placed, ScrollAt, ScrollAxes, ScrollExtent, ScrollModel, ScrollReads, Shown, Ui, Widget,
    WidgetInput, WidgetProps,
};

use crate::kinds;
use crate::state::TableState;
use crate::table::RESIZE_REACH;

kui_core::state! {
    /// Where a pinned table's other columns are scrolled sideways: the
    /// offset a wheel or a writer asks for, and what the rows' port last
    /// placed (its content and viewport, and the scale it snaps on).
    pub(crate) struct HScroll {
        // The asked offset in points, finite and `>= 0`; drawn clamped to
        // what the placed extent leaves to scroll.
        x: Local<f32>,
        // Written by the rows' port in Place, read in Props. Only its
        // widths mean anything: the rows' port is as tall as the rows'
        // body, which the vertical scroll above it clips.
        placed: Local<Placed>,
    }
}

/// `v` if finite and positive, else 0.
const fn non_negative(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

impl HScroll {
    pub(crate) fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self {
            x: cx.local(0.0),
            placed: cx.local(Placed::default()),
        }
    }

    /// The most the placed extent leaves to scroll.
    fn max_of(placed: &Placed) -> f32 {
        (placed.extent.content.width - placed.extent.viewport.width).max(0.0)
    }

    /// Ask for the offset `x` (not finite or negative: 0); returns whether
    /// it changed. A table that fits holds it at 0: while nothing is
    /// placed (the table is whole) it stores nothing and returns false.
    pub(crate) fn set_x(&mut self, marks: &mut Marks, x: f32) -> bool {
        if self.placed.current().extent.viewport.width <= 0.0 {
            return false;
        }
        self.x.set(marks, non_negative(x))
    }

    /// Back to the start with nothing placed: the panes unmounted, so a
    /// wheel has nothing to scroll until they mount again.
    pub(crate) fn reset(&mut self, marks: &mut Marks) {
        self.x.set(marks, 0.0);
        self.placed.set(marks, Placed::default());
    }

    /// The extent the rows' port last placed (for tests).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) fn extent<R: ScrollReads>(&self, r: &R) -> ScrollExtent {
        r.local(&self.placed).extent
    }
}

impl ScrollModel for HScroll {
    fn bar_extent<R: ScrollReads>(&self, r: &R) -> ScrollExtent {
        r.local(&self.placed).extent
    }

    fn shown<R: ScrollReads>(&self, r: &R, _axes: ScrollAxes) -> Shown {
        let placed = *r.local(&self.placed);
        let max = Self::max_of(&placed);
        // Clamped where it is drawn: a column that narrows, or a table
        // that grows, pulls the panes back in the frame it lays them out.
        let x = r.local(&self.x).min(max);
        Shown {
            offset: [x, 0.0],
            fraction: [if max > 0.0 { x / max } else { 0.0 }, 0.0],
            scale: placed.scale,
            viewport: placed.extent.viewport,
        }
    }

    fn place(&mut self, marks: &mut Marks, placed: Placed) {
        self.placed.set(marks, placed);
    }

    fn scroll_by(&mut self, marks: &mut Marks, _axes: ScrollAxes, d: [f32; 2]) -> [f32; 2] {
        let max = Self::max_of(self.placed.current());
        let cur = *self.x.current();
        let from = cur.min(max);
        let step = if d[0].is_finite() { d[0] } else { 0.0 };
        let next = (from + step).clamp(0.0, max);
        // An offset asked past the end is pulled back even when the drawn
        // one does not move.
        self.x.set(marks, next);
        [next - from, 0.0]
    }

    fn set_fraction(&mut self, marks: &mut Marks, axis: Axis, f: f64) {
        let max = Self::max_of(self.placed.current());
        if axis != Axis::Row || !f.is_finite() || max <= 0.0 {
            return;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a fraction of an f32 extent"
        )]
        let x = (f.clamp(0.0, 1.0) * f64::from(max)) as f32;
        self.x.set(marks, x);
    }
}

/// The [`ScrollAt`] of a table's sideways scroll: its [`HScroll`] in the
/// [`TableState`] a lens names. A horizontal scrollbar would mount over
/// it.
pub(crate) struct TableXScroll<S>(pub(crate) Lens<S, TableState>);

impl<S> Clone for TableXScroll<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TableXScroll<S> {}

impl<S> PartialEq for TableXScroll<S> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<S: State> ScrollAt for TableXScroll<S> {
    type S = S;
    type Model = HScroll;

    #[inline]
    fn state(self) -> StateId<S> {
        self.0.state()
    }

    #[inline]
    fn get(self, state: &S) -> &HScroll {
        self.0.get(state).sideways_ref()
    }

    #[inline]
    fn get_mut(self, state: &mut S) -> &mut HScroll {
        self.0.get_mut(state).sideways_mut()
    }
}

/// A port that shows its one child through the table's sideways scroll:
/// a segment root whose scroll row clips the child to the port's box and
/// translates it by the offset, written in Props, with the same offset
/// for hit tests, so a press lands in the child's content coordinates.
pub(crate) struct XPortNode<S, W> {
    pub(crate) at: TableXScroll<S>,
    /// Whether this port publishes what it scrolls over: the rows' port
    /// alone does.
    pub(crate) publishes: bool,
    /// Whether this port shows the resize cursor within [`RESIZE_REACH`]
    /// of its left edge, where the pinned column's edge is: the head's
    /// port of a resizable table. The scrolled head under it grips that
    /// edge there, but its cursor query sees only its own content's x, not
    /// the port's offset, so the port answers the cursor.
    pub(crate) grip: bool,
    pub(crate) child: W,
}

impl<S, W: Copy> Clone for XPortNode<S, W> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S, W: Copy> Copy for XPortNode<S, W> {}

impl<S, W: PartialEq> PartialEq for XPortNode<S, W> {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at
            && self.publishes == other.publishes
            && self.grip == other.grip
            && self.child == other.child
    }
}

impl<S: State, W: Widget + Copy> Widget for XPortNode<S, W> {
    type Body = XPortBody<S, W>;

    fn spec(&self) -> MountSpec {
        // The head's port of a resizable table answers the cursor query,
        // which asks the pointer's nodes alone.
        let flags = if self.grip {
            NodeFlags::POINTER | NodeFlags::CURSOR
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags,
            reserve: RecordReserve::NONE,
            rows: 1,
            ..MountSpec::new(kinds::XPORT)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        }
    }

    fn make() -> XPortBody<S, W> {
        XPortBody {
            clip: Size::ZERO,
            _marker: PhantomData,
        }
    }
}

/// The body of [`XPortNode`].
pub(crate) struct XPortBody<S, W> {
    /// The port's box as its last Paint found it: what its scroll row
    /// clips the child to.
    clip: Size,
    _marker: PhantomData<fn(&S, W)>,
}

/// `v` on whole device pixels at `scale`, as the renderer snaps a scroll
/// row (kui-widgets' port snaps alike): the three ports share one offset
/// and one scale, so the head, the rows and the totals stay aligned.
fn snap_scroll(v: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        let snapped = (v * scale).round() / scale;
        if snapped.is_finite() {
            return if snapped == 0.0 { 0.0 } else { snapped };
        }
    }
    v
}

impl<S: State, W: Widget + Copy> Body for XPortBody<S, W> {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let port = rd.widget::<XPortNode<S, W>>();
        let mut ui = Ui::new(cx.kids(), rd, port.look);
        ui.add(port.child);
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let c = cx.constraints();
        // Unbounded across, the port's own height down.
        let inner = Constraints {
            min: Size::ZERO,
            max: Size::new(f32::INFINITY, c.max.height),
        };
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let size = cx.measure(child, inner);
            content = Size::new(
                content.width.max(size.width),
                content.height.max(size.height),
            );
        }
        c.constrain(content)
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let port = rd.widget::<XPortNode<S, W>>();
        cx.scrolls();
        let mut content = Size::ZERO;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            cx.place(child, 0.0, 0.0);
            let size = cx.child_size(child);
            content = Size::new(
                content.width.max(size.width),
                content.height.max(size.height),
            );
        }
        if !port.publishes {
            return;
        }
        let placed = Placed {
            extent: ScrollExtent {
                content,
                viewport: cx.size(),
            },
            scale: cx.scale(),
            axes: ScrollAxes::Horizontal,
        };
        let at = port.at;
        cx.update(at.state(), move |root, marks| {
            at.place(root, marks, placed);
        });
    }

    // A resize runs Paint, not Props (the port is a segment root): the
    // clip follows the port's own box, which the head's and the totals
    // row's ports do not publish. It draws nothing. A recheck stores
    // nothing: its ask for Props is dropped, so a stored size would leave
    // the clip behind it.
    fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size != self.clip && !cx.is_recheck() {
            self.clip = size;
            cx.request_props();
        }
    }

    // Over its left edge, the pinned column's edge's right half: the
    // scrolled head under the pointer answers first, with its own edges.
    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let port = cx.widget::<XPortNode<S, W>>()?;
        (port.grip && cx.local().x <= RESIZE_REACH).then_some(CursorIcon::ColResize)
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let port = rd.widget::<XPortNode<S, W>>();
        let model = port.at.get(rd.state(port.at.state()));
        let Shown {
            offset: [x, _],
            scale,
            viewport,
            ..
        } = model.shown(rd, ScrollAxes::Horizontal);
        let tx = snap_scroll(-x, scale);
        if let Some(id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(tx, 0.0);
            // Hidden while the rows' port has placed nothing; else each
            // port clips to its own box: the head's and the totals row's
            // are a row tall, and the rows' is as tall as the rows' body,
            // which the vertical scroll above it clips to the viewport.
            let clip = self.clip;
            if viewport.width <= 0.0 || clip.width <= 0.0 || clip.height <= 0.0 {
                row.opacity = 0.0;
            } else {
                row.params = [0.0, 0.0, clip.width, clip.height];
            }
            cx.delta().write_row(id, row);
        }
        cx.set_child_offset(tx, 0.0);
    }
}
