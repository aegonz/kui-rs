//! [`ScrollPort`]: clipped scroll-row and `child_offset` viewport node of
//! [`super::Scroll`].

use std::marker::PhantomData;

use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, MeasureCx, PlaceCx, PropsCx, Rd, StateId, lane};
use kui_records::{RowIndex, RowKind, RowLocal};

use crate::kinds;

use super::{Placed, ScrollAt, ScrollAxes, ScrollExtent, ScrollModel, ScrollState, Shown};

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
        // A virtual list's body takes the viewport as its min on the
        // scrolling axis (`ScrollModel::VIEWPORT_MIN`); compiled out for a
        // plain scroll.
        let fill = |scrolls: bool, max: f32| {
            if A::Model::VIEWPORT_MIN && scrolls && max.is_finite() {
                max
            } else {
                0.0
            }
        };
        // Under an unbounded size it has no viewport to realize rows for.
        if A::Model::VIEWPORT_MIN
            && cfg!(debug_assertions)
            && ((port.axes.scrolls_x() && !c.max.width.is_finite())
                || (port.axes.scrolls_y() && !c.max.height.is_finite()))
        {
            unbounded_list();
        }
        let inner = Constraints {
            min: Size::new(
                fill(port.axes.scrolls_x(), c.max.width),
                fill(port.axes.scrolls_y(), c.max.height),
            ),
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
            state.place(root, marks, next);
        });
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let port = rd.props::<ScrollPort<A>>();
        let model = port.state.get(rd.state(port.state.state()));
        let Shown {
            offset: [sx, sy],
            scale,
            viewport,
            ..
        } = model.shown(rd, port.axes);
        let tx = snap_scroll(-sx, scale);
        let ty = snap_scroll(-sy, scale);
        if let Some(scroll_id) = cx.row(0) {
            let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
            let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(tx, ty);
            if viewport.width <= 0.0 || viewport.height <= 0.0 {
                row.opacity = 0.0;
            } else {
                row.params = [0.0, 0.0, viewport.width, viewport.height];
            }
            cx.delta().write_row(scroll_id, row);
        }
        cx.set_child_offset(tx, ty);
    }
}

/// A virtual list measured under an unbounded size on its scrolling axis
/// (an auto track asked for its intrinsic size): it realizes its overscan
/// rows only. Said once, in debug builds.
#[cold]
#[inline(never)]
fn unbounded_list() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
        eprintln!(
            "kui-widgets: a virtual list is measured with an unbounded height, so it shows only \
             its overscan rows; give it a bounded one (a flex share or a fixed size)"
        );
    }
}
