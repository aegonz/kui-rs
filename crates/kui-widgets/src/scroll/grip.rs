//! The thumb drag: one grip per scrolling axis under [`super::ScrollBar`].
//!
//! The bar is the port's size, so it carries no `POINTER`: it would take
//! every click meant for the content under it. Each scrolling axis gets a
//! slot ([`ScrollGripSlotBody`]), the bar's size with no `POINTER`, that
//! holds one grip ([`ScrollGripBody`]): a `POINTER` strip along the axis's
//! track, with no segment and no paint. The strip is the track and the
//! margin between it and the port's edge, the zone a table already keeps
//! clear of its cells while the bar shows.
//!
//! Layout cannot know whether a bar shows: the port publishes its extent at
//! its `Place` boundary, after every Measure and Place has run. So a grip
//! is laid out from the metrics alone, and its slot's `Props`, which reads
//! the extent, moves the grip out of the slot's rect (a child hit offset)
//! while the bar does not show. Out of the rect, the grip takes no hit, and
//! the content under the strip takes the click.
//!
//! Neither reads the position, so a scroll runs neither: a steady scroll
//! frame's visits are what they were. A slot's `Props` runs when the
//! extent or the metrics change; a grip's `Measure` when the metrics or its
//! constraints do.
//!
//! A primary down on the thumb takes the pointer and keeps where on the
//! thumb it went down; each move puts the thumb back under that point
//! through [`ScrollAt::set_fraction`]. A down on the track beside the thumb
//! moves nothing yet (track clicks come with keyboard scrolling, in 1.8),
//! but the grip keeps its press (the down, the up, and the click, drag
//! start or long press it makes) from the page.
//!
//! A handler reads the model as it stands through the lease: the extent the
//! last frame placed, and the position as the last write left it (a wheel
//! earlier in the same input batch included).

use std::cell::Cell;
use std::marker::PhantomData;

use kui_core::input::{Button, Event, Handled, Point};
use kui_core::layout::{Axis, Constraints, Size};
use kui_core::node::{MountSpec, NodeFlags, RecordReserve};
use kui_core::phase::{Body, EventCx, Lease, MeasureCx, PlaceCx, PropsCx, Rd, StateId, lane};

use crate::feel::ScrollMetrics;
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::non_negative;

use super::{BarAxis, BarGeometry, ScrollAt, ScrollAxes, ScrollModel, ScrollState, bars};

/// Props of a [`ScrollGripSlotBody`] and of the [`ScrollGripBody`] it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollGrip<A: ScrollAt = StateId<ScrollState>> {
    pub(crate) state: A,
    pub(crate) axes: ScrollAxes,
    pub(crate) axis: BarAxis,
}

impl<A: ScrollAt> ScrollGrip<A> {
    pub(crate) const fn slot_spec() -> MountSpec {
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: RecordReserve::NONE,
            rows: 0,
            ..MountSpec::new(kinds::SCROLL_GRIP_SLOT)
        }
    }

    pub(crate) const fn grip_spec() -> MountSpec {
        MountSpec {
            flags: NodeFlags::POINTER,
            reserve: RecordReserve::NONE,
            rows: 0,
            ..MountSpec::new(kinds::SCROLL_GRIP)
        }
    }
}

impl BarAxis {
    /// Its index in [`bars`]' `[vertical, horizontal]`.
    const fn bar_index(self) -> usize {
        match self {
            Self::Vertical => 0,
            Self::Horizontal => 1,
        }
    }

    /// Its index in an `[x, y]` pair.
    const fn xy_index(self) -> usize {
        match self {
            Self::Vertical => 1,
            Self::Horizontal => 0,
        }
    }

    /// The layout axis it scrolls along.
    const fn axis(self) -> Axis {
        match self {
            Self::Vertical => Axis::Column,
            Self::Horizontal => Axis::Row,
        }
    }

    /// `p`'s coordinate along it.
    const fn along(self, p: Point) -> f32 {
        match self {
            Self::Vertical => p.y,
            Self::Horizontal => p.x,
        }
    }
}

/// The grip's thickness across its axis: the track and the margin between
/// it and the port's edge.
fn grip_thickness(m: ScrollMetrics) -> f32 {
    non_negative(m.thickness) + non_negative(m.inset)
}

/// Holds one [`ScrollGripBody`] along the bar's edge for its axis, and
/// moves it out of reach while that axis's bar does not show.
pub struct ScrollGripSlotBody<A: ScrollAt = StateId<ScrollState>>(PhantomData<fn() -> A>);

impl<A: ScrollAt> ScrollGripSlotBody<A> {
    pub(crate) const fn new() -> Self {
        Self(PhantomData)
    }
}

impl<A: ScrollAt> Body for ScrollGripSlotBody<A> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let size = cx.constraints().min;
        if let Some(grip) = cx.first_child() {
            let _ = cx.measure(
                grip,
                Constraints {
                    min: Size::ZERO,
                    max: size,
                },
            );
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let slot = rd.widget::<ScrollGrip<A>>();
        let size = cx.size();
        if let Some(grip) = cx.first_child() {
            let g = cx.child_size(grip);
            match slot.axis {
                BarAxis::Vertical => cx.place(grip, size.width - g.width, 0.0),
                BarAxis::Horizontal => cx.place(grip, 0.0, size.height - g.height),
            }
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let slot = rd.widget::<ScrollGrip<A>>();
        let model = slot.state.get(rd.state(slot.state.state()));
        let extent = model.bar_extent(rd);
        let metrics = slot.look.scroll_metrics(rd);
        let shows = bars(extent, slot.axes, metrics)[slot.axis.bar_index()].is_some();
        // The grip sits against the slot's far edge, and its laid-out
        // thickness is this one rounded to the device grid (at most half a
        // pixel more) or the slot's, if smaller. Twice it and a point,
        // outward, takes it out of the slot's rect at any scale.
        let away = if shows {
            0.0
        } else {
            2.0 * grip_thickness(metrics) + 1.0
        };
        match slot.axis {
            BarAxis::Vertical => cx.set_child_offset(away, 0.0),
            BarAxis::Horizontal => cx.set_child_offset(0.0, away),
        }
    }
}

/// The `POINTER` strip along one axis's track that drags its thumb.
pub struct ScrollGripBody<A: ScrollAt = StateId<ScrollState>> {
    /// The metrics its last `Measure` read: a handler has no `Rd` to read
    /// them through.
    metrics: Cell<Option<ScrollMetrics>>,
    /// While a drag holds the pointer: where on the thumb, along the axis,
    /// the press went down.
    grab: Option<f32>,
    _addr: PhantomData<fn() -> A>,
}

impl<A: ScrollAt> ScrollGripBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            metrics: Cell::new(None),
            grab: None,
            _addr: PhantomData,
        }
    }

    /// The bar's geometry for `grip`'s axis and where its thumb sits on its
    /// travel (`0..=1`), as the last frame drew them; `None` while that bar
    /// does not show.
    fn thumb(&self, lease: &Lease<'_>, grip: &ScrollGrip<A>) -> Option<(BarGeometry, f32)> {
        let metrics = self.metrics.get()?;
        let model = grip.state.get(lease.state(grip.state.state())?);
        let extent = model.bar_extent(lease);
        let geometry = bars(extent, grip.axes, metrics)[grip.axis.bar_index()]?;
        let fraction = model.shown(lease, grip.axes).fraction[grip.axis.xy_index()];
        Some((geometry, fraction))
    }
}

/// Where the track starts along `axis`, in the bar's (and the grip's)
/// coordinates: the grip sits at the slot's start along its axis.
const fn track_start(g: &BarGeometry, axis: BarAxis) -> f32 {
    match axis {
        BarAxis::Vertical => g.track[1],
        BarAxis::Horizontal => g.track[0],
    }
}

impl<A: ScrollAt> Body for ScrollGripBody<A> {
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let grip = rd.widget::<ScrollGrip<A>>();
        let metrics = grip.look.scroll_metrics(rd);
        self.metrics.set(Some(metrics));
        let c = cx.constraints();
        let thick = grip_thickness(metrics);
        let size = match grip.axis {
            BarAxis::Vertical => Size::new(thick.min(c.max.width), c.max.height),
            BarAxis::Horizontal => Size::new(c.max.width, thick.min(c.max.height)),
        };
        c.constrain(size)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(grip) = cx.widget::<ScrollGrip<A>>() else {
            return Handled::No;
        };
        let grip: &ScrollGrip<A> = grip;
        match *event {
            Event::Down {
                button: Button::Primary,
                at,
                ..
            } => {
                let Some((g, fraction)) = self.thumb(cx.lease(), grip) else {
                    return Handled::No;
                };
                let along = grip.axis.along(at);
                let start = track_start(&g, grip.axis) + fraction * g.travel;
                if along >= start && along < start + g.thumb {
                    self.grab = Some(along - start);
                    cx.capture();
                }
                Handled::Yes
            }
            Event::Move { at } => {
                let Some(grab) = self.grab else {
                    return Handled::No;
                };
                if let Some((g, _)) = self.thumb(cx.lease(), grip)
                    && g.travel > 0.0
                {
                    let to = grip.axis.along(at) - grab - track_start(&g, grip.axis);
                    let f = f64::from(to) / f64::from(g.travel);
                    let (state, axis) = (grip.state, grip.axis.axis());
                    cx.lease().update(state.state(), |root, marks| {
                        state.set_fraction(root, marks, axis, f);
                    });
                }
                Handled::Yes
            }
            Event::Up {
                button: Button::Primary,
                ..
            } => {
                self.grab = None;
                Handled::Yes
            }
            Event::Cancel => {
                self.grab = None;
                Handled::No
            }
            // The strip's presses are the grip's: none bubbles to a
            // container that would start its own drag from them.
            Event::Click {
                button: Button::Primary,
                ..
            }
            | Event::DragStart {
                button: Button::Primary,
                ..
            }
            | Event::LongPress {
                button: Button::Primary,
                ..
            } => Handled::Yes,
            _ => Handled::No,
        }
    }
}
