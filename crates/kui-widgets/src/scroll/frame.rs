//! [`ScrollFrame`]: the outer node of [`super::Scroll`], which draws the
//! chassis and takes the wheel and the keys.

use std::marker::PhantomData;

use kui_core::input::{Button, Event, Handled, Key, Modifiers, NamedKey, Point};
use kui_core::layout::{Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, EventCx, MeasureCx, PaintCx, PlaceCx, Rd, StateId, lane};
use kui_records::KindId;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::surface::Elevation;

use super::{
    ScrollAt, ScrollAxes, ScrollModel, ScrollState, chassis_inset, scroll_key, scroll_step,
};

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
    pub(crate) scroll_keys: bool,
    pub(crate) focusable: bool,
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
        if self.scroll_keys {
            flags |= NodeFlags::KEYS;
        }
        if self.focusable {
            flags |= NodeFlags::FOCUSABLE;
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
/// chassis rim and corners, and handles wheel/trackpad scrolling and the
/// keys that scroll, and [`Event::Reveal`] (F-925).
pub struct ScrollFrameBody<A: ScrollAt = StateId<ScrollState>> {
    /// Where the port sits in the frame, as last placed (the chassis
    /// inset). The port's size is the model's placed viewport, which its
    /// own `Place` publishes.
    port: [f32; 2],
    _at: PhantomData<fn() -> A>,
}

impl<A: ScrollAt> ScrollFrameBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            port: [0.0; 2],
            _at: PhantomData,
        }
    }
}

/// A span within this much of a view's edge counts as inside: a fractional
/// origin does not move a scroll by a rounding error.
const EDGE: f32 = 1e-3;

/// How far a view `view` long, from 0, moves to show the span at `start`,
/// `len` long: the least, or to its start when it is longer than the view.
fn least_move(start: f32, len: f32, view: f32) -> f32 {
    if !(start.is_finite() && len.is_finite() && view > 0.0) {
        0.0
    } else if start < -EDGE || len > view + EDGE {
        start
    } else if start + len > view + EDGE {
        start + len - view
    } else {
        0.0
    }
}

/// Show the rect at `at`, `size` big (in the frame), in the port: the least
/// move along `axes`. Then hand on the rect as the moved content holds it,
/// cut to the port, so the scrolls around this one show what this one
/// does. A rect wholly outside the port across an axis it does not scroll
/// ends the walk: no scroll around it can show it.
#[cold]
#[inline(never)]
fn reveal<A: ScrollAt>(
    cx: &mut EventCx<'_>,
    (state, axes): (A, ScrollAxes),
    port: [f32; 2],
    (at, size): (Point, Size),
) -> Handled {
    let view = {
        let lease = cx.lease();
        let Some(root) = lease.state(state.state()) else {
            return Handled::No;
        };
        state.get(root).bar_extent(lease).viewport
    };
    let usable = |v: f32| v.is_finite() && v >= 0.0;
    if !(view.width > 0.0
        && view.height > 0.0
        && usable(size.width)
        && usable(size.height)
        && at.x.is_finite()
        && at.y.is_finite())
    {
        // Not placed yet, or nothing to show: pass it on as it came.
        return Handled::No;
    }
    let (view, len) = ([view.width, view.height], [size.width, size.height]);
    let start = [at.x - port[0], at.y - port[1]];
    let scrolls = [axes.scrolls_x(), axes.scrolls_y()];
    let mut d = [0.0; 2];
    for k in 0..2 {
        if scrolls[k] {
            d[k] = least_move(start[k], len[k], view[k]);
        }
    }
    let moved = if d == [0.0, 0.0] {
        [0.0, 0.0]
    } else {
        cx.lease()
            .update(state.state(), |root, marks| {
                state.scroll_by(root, marks, axes, d)
            })
            .unwrap_or_default()
    };
    // The rect as the moved content holds it, cut to the port.
    let mut cut = [[0.0; 2]; 2];
    for k in 0..2 {
        let lo = start[k] - moved[k];
        if lo + len[k] < 0.0 || lo > view[k] {
            // Wholly outside: nothing of it shows here, or past here.
            return Handled::Yes;
        }
        cut[k] = [lo.clamp(0.0, view[k]), (lo + len[k]).clamp(0.0, view[k])];
    }
    let whole = (0..2).all(|k| cut[k] == [start[k], start[k] + len[k]]);
    if moved == [0.0, 0.0] && whole {
        // Shown whole and unmoved: the next scroll hears it as it came.
        return Handled::No;
    }
    cx.reveal(
        Point::new(port[0] + cut[0][0], port[1] + cut[1][0]),
        Size::new(cut[0][1] - cut[0][0], cut[1][1] - cut[1][0]),
    );
    if moved == [0.0, 0.0] {
        Handled::No
    } else {
        Handled::Yes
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

/// Scroll by `key`, unless it is a focused field's: while one is edited only
/// Page Up and Page Down scroll what it is in.
#[cold]
#[inline(never)]
fn key_down<A: ScrollAt>(
    cx: &mut EventCx<'_>,
    (state, axes): (A, ScrollAxes),
    key: Key,
    modifiers: Modifiers,
) -> Handled {
    let pages = matches!(key, Key::Named(NamedKey::PageUp | NamedKey::PageDown));
    if cx.focus_takes_text() && !pages {
        return Handled::No;
    }
    let moved =
        scroll_key(key, modifiers).is_some_and(|to| scroll_step(cx.lease(), state, axes, to));
    if moved { Handled::Yes } else { Handled::No }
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
            self.port = [dx, dy];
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
        let (scroll_keys, focusable) = (frame.scroll_keys, frame.focusable);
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
                // A wheel delta moves the content: the offset goes the other
                // way. At an end the model moves nothing and the wheel goes
                // on to the page.
                let moved = cx
                    .lease()
                    .update(state.state(), |root, marks| {
                        state.scroll_by(root, marks, axes, [-dx, -dy])
                    })
                    .unwrap_or_default();
                if moved == [0.0, 0.0] {
                    Handled::No
                } else {
                    Handled::Yes
                }
            }
            Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } if scroll_keys => key_down(cx, (state, axes), key, modifiers),
            Event::Reveal { at, size } => reveal(cx, (state, axes), self.port, (at, size)),
            // A press that nothing inside took: the content's.
            Event::Down {
                button: Button::Primary,
                ..
            } if focusable => {
                cx.focus();
                Handled::Yes
            }
            _ => Handled::No,
        }
    }
}
