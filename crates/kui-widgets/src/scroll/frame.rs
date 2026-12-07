//! [`ScrollFrame`]: outer chassis and wheel-handling node of [`super::Scroll`].

use std::marker::PhantomData;

use kui_core::input::{Event, Handled, Point};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, EventCx, MeasureCx, PaintCx, PlaceCx, Rd, StateId, lane};
use kui_records::KindId;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::surface::Elevation;

use super::{ScrollAt, ScrollAxes, ScrollState, chassis_inset, clamp_offset, max_offset};

/// Largest quad cap of any optional chassis [`Elevation`].
const CHASSIS_MAX_CAP: u32 = {
    let mut max = Part::BASE.cap();
    if Part::SUNKEN.cap() > max {
        max = Part::SUNKEN.cap();
    }
    if Part::RAISED.cap() > max {
        max = Part::RAISED.cap();
    }
    if Part::FLOAT.cap() > max {
        max = Part::FLOAT.cap();
    }
    max
};

/// Reserve covering any chassis elevation so rebinding never grows a chunk.
const RESERVE: RecordReserve = RecordReserve::NONE.records(KindId::Quad, CHASSIS_MAX_CAP);

/// Props of the outer [`ScrollFrameBody`] node.
///
/// Omits `scrollbar` intentionally so toggling the foreground scrollbar mounts
/// or unmounts the sibling `ScrollBar` without repainting the chassis.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollFrame<A: ScrollAt = StateId<ScrollState>> {
    pub(crate) state: A,
    pub(crate) axes: ScrollAxes,
    pub(crate) chassis: Option<Elevation>,
}

impl<A: ScrollAt> ScrollFrame<A> {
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
            ..MountSpec::new(kinds::SCROLL).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }
}

/// Outer frame body of [`super::Scroll`].
///
/// Paints the optional [`Elevation`] chassis, insets the inner
/// [`super::ScrollPortBody`] and optional [`super::ScrollBarBody`] inside the
/// chassis rim and corners, and handles wheel/trackpad scrolling.
pub struct ScrollFrameBody<A: ScrollAt = StateId<ScrollState>>(PhantomData<fn() -> A>);

impl<A: ScrollAt> ScrollFrameBody<A> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

fn deflate_constraints(c: Constraints, inset: f32) -> Constraints {
    if inset <= 0.0 {
        return c;
    }
    let twice = 2.0 * inset;
    let max_w = if c.max.width.is_finite() {
        (c.max.width - twice).max(0.0)
    } else {
        f32::INFINITY
    };
    let max_h = if c.max.height.is_finite() {
        (c.max.height - twice).max(0.0)
    } else {
        f32::INFINITY
    };
    Constraints {
        min: Size::new(
            (c.min.width - twice).max(0.0),
            (c.min.height - twice).max(0.0),
        ),
        max: Size::new(max_w, max_h),
    }
}

fn frame_inset<A: ScrollAt, L: lane::Lane>(rd: &Rd<'_, L>) -> f32 {
    let frame = rd.widget::<ScrollFrame<A>>();
    frame.chassis.map_or(0.0, |elevation| {
        let recipe = frame.look.recipe(rd, elevation.part(), Finish::Neutral);
        chassis_inset(recipe)
    })
}

impl<A: ScrollAt> Body for ScrollFrameBody<A> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let inset = frame_inset::<A, _>(rd);
        let c = cx.constraints();
        let inner_c = deflate_constraints(c, inset);
        let Some(port) = cx.first_child() else {
            return c.min;
        };
        let port_size = cx.measure(port, inner_c);
        let size = c.constrain(Size::new(
            port_size.width + 2.0 * inset,
            port_size.height + 2.0 * inset,
        ));
        if let Some(bar) = cx.next_sibling(port) {
            let inner_size = Size::new(
                (size.width - 2.0 * inset).max(0.0),
                (size.height - 2.0 * inset).max(0.0),
            );
            let _ = cx.measure(bar, Constraints::tight(inner_size));
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let inset = frame_inset::<A, _>(rd);
        let size = cx.size();
        let dx = inset.min(0.5 * size.width);
        let dy = inset.min(0.5 * size.height);
        if let Some(port) = cx.first_child() {
            cx.place(port, dx, dy);
            if let Some(bar) = cx.next_sibling(port) {
                cx.place(bar, dx, dy);
            }
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let frame = rd.widget::<ScrollFrame<A>>();
        if let Some(elevation) = frame.chassis {
            let look = frame.look;
            let size = cx.size();
            let recipe = look.recipe(rd, elevation.part(), Finish::Neutral);
            let part = PartDraw::new(recipe, State::Idle, [0.0, 0.0, size.width, size.height]);
            let _ink = paint_part(cx, look, part);
        }
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(frame) = cx.widget::<ScrollFrame<A>>() else {
            return Handled::No;
        };
        let (state, axes) = (frame.state, frame.axes);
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
                if next != cur {
                    cx.lease().update(state.state(), |root, marks| {
                        let st = state.get_mut(root);
                        st.stored_offset.set(marks, next);
                        st.sync_at_start(marks);
                    });
                }
                if next == clamped {
                    Handled::No
                } else {
                    Handled::Yes
                }
            }
            _ => Handled::No,
        }
    }
}
