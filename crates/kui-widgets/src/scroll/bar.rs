//! [`ScrollBar`]: foreground scrollbar overlay node of [`super::Scroll`].
//!
//! Mounted last under `ScrollFrame` only when [`super::Scroll::scrollbar`] is
//! `true`. Its segment draws after `ScrollPort`'s entire subtree (over opaque
//! content) and its `origin_row` hangs from the nearest root above
//! `ScrollFrame`, so neither tracks nor thumbs scroll or clip with the port's
//! content.
//!
//! `Paint` reads only `ScrollState::extent` and `ScrollMetrics` (never
//! `offset`), drawing tracks on `origin_row` and each thumb at the start of its
//! track inside its own `RowKind::Affine` group. `Props` moves each active
//! thumb via a single `RowWrite`, so steady scroll frames run zero Paint and
//! upload zero record bytes.

use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{Body, MeasureCx, PaintCx, PropsCx, Rd, StateId, lane};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};

use crate::kinds;
use crate::look::WidgetProps;
use crate::theme::Token;

use super::{BarAxis, ScrollAxes, ScrollState, bar_geometry, clamp_offset, max_offset};

/// Reserve 3 quad runs (up to 2 tracks on `origin_row`, 1 vertical thumb on
/// `row(0)`, 1 horizontal thumb on `row(1)`) so toggling axes or overflow never
/// exceeds segment capacity.
const BAR_RESERVE: RecordReserve = RecordReserve::NONE
    .records(KindId::Quad, 2)
    .records(KindId::Quad, 1)
    .records(KindId::Quad, 1);

/// Props of the foreground [`ScrollBarBody`] node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollBar {
    pub(crate) state: StateId<ScrollState>,
    pub(crate) axes: ScrollAxes,
}

impl ScrollBar {
    pub(crate) const fn spec() -> MountSpec {
        MountSpec {
            // No POINTER flag until thumb dragging lands (W2b), so pointer hits
            // pass straight through to content under the strip while wheel
            // events still hit the ancestor `ScrollFrame`.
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
pub struct ScrollBarBody(());

impl ScrollBarBody {
    pub(crate) const fn new() -> Self {
        Self(())
    }
}

impl Body for ScrollBarBody {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().min
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let bar = rd.widget::<ScrollBar>();
        let look = bar.look;
        let extent = *rd.local(&rd.state(bar.state).extent);
        let metrics = look.scroll_metrics(rd);

        let show_y = bar.axes.scrolls_y()
            && extent.viewport.width > 0.0
            && extent.viewport.height > 0.0
            && extent.content.height > extent.viewport.height;
        let show_x = bar.axes.scrolls_x()
            && extent.viewport.width > 0.0
            && extent.viewport.height > 0.0
            && extent.content.width > extent.viewport.width;
        let both = show_x && show_y;

        let geom_y = show_y
            .then(|| bar_geometry(extent, BarAxis::Vertical, both, metrics))
            .flatten();
        let geom_x = show_x
            .then(|| bar_geometry(extent, BarAxis::Horizontal, both, metrics))
            .flatten();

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
        let bar = rd.widget::<ScrollBar>();
        let st = rd.state(bar.state);
        let extent = *rd.local(&st.extent);
        let raw = *rd.local(&st.offset);
        let metrics = bar.look.scroll_metrics(rd);
        let max = max_offset(extent, bar.axes);
        let [sx, sy] = clamp_offset(raw, max, bar.axes);

        let show_y = bar.axes.scrolls_y()
            && extent.viewport.width > 0.0
            && extent.viewport.height > 0.0
            && extent.content.height > extent.viewport.height;
        let show_x = bar.axes.scrolls_x()
            && extent.viewport.width > 0.0
            && extent.viewport.height > 0.0
            && extent.content.width > extent.viewport.width;
        let both = show_x && show_y;

        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());

        if bar.axes.scrolls_y()
            && let Some(row_y) = cx.row(0)
        {
            let dy = if show_y
                && max[1] > 0.0
                && let Some(gy) = bar_geometry(extent, BarAxis::Vertical, both, metrics)
            {
                (sy / max[1]).clamp(0.0, 1.0) * gy.travel
            } else {
                0.0
            };
            cx.delta().write_row(
                row_y,
                RowLocal::new(parent, RowKind::Affine).with_translation(0.0, dy),
            );
        }

        if bar.axes.scrolls_x()
            && let Some(row_x) = cx.row(1)
        {
            let dx = if show_x
                && max[0] > 0.0
                && let Some(gx) = bar_geometry(extent, BarAxis::Horizontal, both, metrics)
            {
                (sx / max[0]).clamp(0.0, 1.0) * gx.travel
            } else {
                0.0
            };
            cx.delta().write_row(
                row_x,
                RowLocal::new(parent, RowKind::Affine).with_translation(dx, 0.0),
            );
        }
    }
}
