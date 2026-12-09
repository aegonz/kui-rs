//! [`ScrollPort`]: clipped scroll-row and `child_offset` viewport node of
//! [`super::Scroll`].

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PlaceCx, PropsCx, Rd, StateId, lane};
use kui_records::{RowIndex, RowKind, RowLocal};

use crate::kinds;

use super::{Placed, ScrollAt, ScrollAxes, ScrollExtent, ScrollState, clamp_offset, max_offset};

/// Props of the inner [`ScrollPortBody`] node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollPort<A: ScrollAt = StateId<ScrollState>> {
    pub(crate) state: A,
    pub(crate) axes: ScrollAxes,
}

impl<A: ScrollAt> ScrollPort<A> {
    pub(crate) const fn spec() -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE,
            rows: 1,
            ..MountSpec::new(kinds::SCROLL_PORT)
                .segment(SegmentSpec {
                    overlay: false,
                    root: true,
                })
                .child_row(0)
        }
    }
}

/// Inner scroll viewport body of [`super::Scroll`].
///
/// Owns the `RowKind::Scroll` child row, publishes [`ScrollExtent`] and the
/// scale it was placed at in `Place`, and updates the scroll row plus
/// [`PropsCx::set_child_offset`] in `Props`.
pub struct ScrollPortBody<A: ScrollAt = StateId<ScrollState>>(PhantomData<fn() -> A>);

impl<A: ScrollAt> ScrollPortBody<A> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

/// Snap a logical scroll translation to whole device pixels at `scale`,
/// matching `kui-render`'s `Rows::resolve` (`scroll_step`) so hit-testing
/// (`PropsCx::set_child_offset`) and painted pixels agree.
///
/// `scale` is the one `Place` published with the extent, not
/// `PropsCx::scale`: `Props` does not re-run on a scale change by itself,
/// and the published scale is what makes it.
///
/// Known limit: under an ancestor row that zooms (a `RowKind::Affine` with
/// a linear part other than the identity), the renderer snaps the row on
/// its world scale while this snaps on the window's, so the painted and
/// hit-tested offsets can still differ there, by under half a device
/// pixel.
fn snap_scroll(v: f32, scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        let snapped = (v * scale).round() / scale;
        if snapped.is_finite() {
            return if snapped == 0.0 { 0.0 } else { snapped };
        }
    }
    v
}

impl<A: ScrollAt> Body for ScrollPortBody<A> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let port = rd.props::<ScrollPort<A>>();
        let c = cx.constraints();
        let inner = Constraints {
            min: Size::ZERO,
            max: Size::new(
                if port.axes.scrolls_x() {
                    f32::INFINITY
                } else {
                    c.max.width
                },
                if port.axes.scrolls_y() {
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
        let port = rd.props::<ScrollPort<A>>();
        // Content larger than the port is what it scrolls to, not an
        // overflow.
        cx.scrolls();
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
        let next = Placed {
            extent: ScrollExtent {
                content,
                viewport: cx.size(),
            },
            scale: cx.scale(),
            axes: port.axes,
        };
        let state = port.state;
        cx.update(state.state(), move |root, marks| {
            let st = state.get_mut(root);
            st.placed.set(marks, next);
            if next.extent.viewport.height > 0.0
                && let Some((span, margin)) = st.pending_reveal.get_mut().take()
            {
                st.reveal_y(marks, span, margin);
            }
            // After a reveal too: one that needs no scroll writes no offset,
            // and a state made at a non-zero offset still has its start-up
            // flags. It marks only on a crossing.
            st.sync_at_start(marks);
        });
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let port = rd.props::<ScrollPort<A>>();
        let st = port.state.get(rd.state(port.state.state()));
        let Placed { extent, scale, .. } = *rd.local(&st.placed);
        let raw = *rd.local(&st.stored_offset);
        let max = max_offset(extent, port.axes);
        let [sx, sy] = clamp_offset(raw, max, port.axes);
        let tx = snap_scroll(-sx, scale);
        let ty = snap_scroll(-sy, scale);
        if let Some(scroll_id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(tx, ty);
            if extent.viewport.width <= 0.0 || extent.viewport.height <= 0.0 {
                row.opacity = 0.0;
            } else {
                row.params = [0.0, 0.0, extent.viewport.width, extent.viewport.height];
            }
            cx.delta().write_row(scroll_id, row);
        }
        cx.set_child_offset(tx, ty);
    }
}
