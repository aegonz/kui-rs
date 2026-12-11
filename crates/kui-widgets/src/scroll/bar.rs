//! [`ScrollBar`]: foreground scrollbar overlay node of [`super::Scroll`].
//!
//! Mounted last under `ScrollFrame` only when [`super::Scroll::scrollbar`] is
//! `true`. Its segment draws after `ScrollPort`'s entire subtree (over opaque
//! content) and its `origin_row` hangs from the nearest root above
//! `ScrollFrame`, so neither tracks nor thumbs scroll or clip with the port's
//! content.
//!
//! `Paint` reads only the model's [`super::ScrollModel::bar_extent`] and
//! `ScrollMetrics` (never the position), drawing tracks
//! on `origin_row` and each thumb at the start of its track inside its own
//! `RowKind::Affine` group. `Props` moves each active thumb via a single
//! `RowWrite`, so steady scroll frames run zero Paint and upload zero record
//! bytes.

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{Body, MeasureCx, PaintCx, PropsCx, Rd, StateId, lane};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};

use crate::kinds;
use crate::look::WidgetProps;
use crate::theme::Token;

use super::{ScrollAt, ScrollAxes, ScrollModel, ScrollState, bars};

/// Reserve 3 quad runs (up to 2 tracks on `origin_row`, 1 vertical thumb on
/// `row(0)`, 1 horizontal thumb on `row(1)`) so toggling axes or overflow never
/// exceeds segment capacity.
const BAR_RESERVE: RecordReserve = RecordReserve::NONE
    .records(KindId::Quad, 2)
    .records(KindId::Quad, 1)
    .records(KindId::Quad, 1);

/// Props of the foreground [`ScrollBarBody`] node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollBar<A: ScrollAt = StateId<ScrollState>> {
    pub(crate) state: A,
    pub(crate) axes: ScrollAxes,
}

impl<A: ScrollAt> ScrollBar<A> {
    pub(crate) const fn spec() -> MountSpec {
        MountSpec {
            // No POINTER flag: the bar is the port's size, so it would take
            // every click meant for the content under it. Its grips take the
            // presses on a shown track ([`super::grip`]); elsewhere pointer
            // hits pass through to the content, and the wheel reaches the
            // ancestor `ScrollFrame`.
            flags: NodeFlags::NONE,
            reserve: BAR_RESERVE,
            rows: 2,
            ..MountSpec::new(kinds::SCROLL_BAR).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }
}

/// Foreground scrollbar body of [`super::Scroll`].
pub struct ScrollBarBody<A: ScrollAt = StateId<ScrollState>> {
    // Props-private cache of the last `RowLocal` written to `[row(0), row(1)]`
    // so a single-axis scroll under `ScrollAxes::Both` skips rewriting the
    // unchanged (or hidden) sibling thumb row on incremental frames.
    last_rows: [Option<RowLocal>; 2],
    _addr: PhantomData<fn() -> A>,
}

impl<A: ScrollAt> ScrollBarBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            last_rows: [None, None],
            _addr: PhantomData,
        }
    }
}

impl<A: ScrollAt> Body for ScrollBarBody<A> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.constraints().min;
        // Its grip slots ([`super::grip`]) take its size, and `Body::place`'s
        // default puts them at its origin: a grip's drag coordinates along
        // its axis are the bar's.
        let mut next = cx.first_child();
        while let Some(slot) = next {
            next = cx.next_sibling(slot);
            let _ = cx.measure(slot, Constraints::tight(size));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let bar = rd.widget::<ScrollBar<A>>();
        let look = bar.look;
        let model = bar.state.get(rd.state(bar.state.state()));
        // The extent only, never the position: a scroll repaints nothing.
        let extent = model.bar_extent(rd);
        let metrics = look.scroll_metrics(rd);

        let [geom_y, geom_x] = bars(extent, bar.axes, metrics);

        let radius = CornerRadii::all(0.5 * metrics.thickness);
        let track_paint = look.paint(Token::ScrollTrack);
        let thumb_paint = look.paint(Token::ScrollThumb);

        // Draw both tracks first on `origin_row` so they coalesce into one run.
        if let Some(gy) = geom_y {
            cx.fill_rrect(gy.track, radius, track_paint);
        }
        if let Some(gx) = geom_x {
            cx.fill_rrect(gx.track, radius, track_paint);
        }

        // Draw each thumb at the start of its track inside its own affine row
        // (`fill_rrect_soft` so smooth row translations never step by 1 px).
        if let Some(gy) = geom_y
            && let Some(row_y) = cx.row(0)
        {
            let thumb = [
                gy.track[0],
                gy.track[1],
                gy.track[2],
                gy.track[1] + gy.thumb,
            ];
            cx.group(row_y, |cx| {
                cx.fill_rrect_soft(thumb, radius, thumb_paint);
            });
        }
        if let Some(gx) = geom_x
            && let Some(row_x) = cx.row(1)
        {
            let thumb = [
                gx.track[0],
                gx.track[1],
                gx.track[0] + gx.thumb,
                gx.track[3],
            ];
            cx.group(row_x, |cx| {
                cx.fill_rrect_soft(thumb, radius, thumb_paint);
            });
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let bar = rd.widget::<ScrollBar<A>>();
        let model = bar.state.get(rd.state(bar.state.state()));
        let extent = model.bar_extent(rd);
        let [fx, fy] = model.shown(rd, bar.axes).fraction;
        let metrics = bar.look.scroll_metrics(rd);

        let [geom_y, geom_x] = bars(extent, bar.axes, metrics);
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let full = cx.full();

        if bar.axes.scrolls_y()
            && let Some(row_y) = cx.row(0)
        {
            let dy = geom_y.map_or(0.0, |gy| fy * gy.travel);
            let next = RowLocal::new(parent, RowKind::Affine).with_translation(0.0, dy);
            if full || self.last_rows[0] != Some(next) {
                cx.delta().write_row(row_y, next);
                self.last_rows[0] = Some(next);
            }
        }

        if bar.axes.scrolls_x()
            && let Some(row_x) = cx.row(1)
        {
            let dx = geom_x.map_or(0.0, |gx| fx * gx.travel);
            let next = RowLocal::new(parent, RowKind::Affine).with_translation(dx, 0.0);
            if full || self.last_rows[1] != Some(next) {
                cx.delta().write_row(row_x, next);
                self.last_rows[1] = Some(next);
            }
        }
    }
}
