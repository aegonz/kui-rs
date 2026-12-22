//! The scrollbar's grips: one per scrolling axis under
//! [`super::ScrollBar`], which drags the thumb, and pages toward a press on
//! the track or jumps the thumb to it, as the system's setting says.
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
//! through [`ScrollAt::set_fraction`].
//!
//! A down on the track beside the thumb does what the system's scroll bar
//! setting, "Click in the scroll bar to", says
//! ([`EventCx::scroll_track_jumps`]). Option held, with other keys or
//! without, swaps the two; Shift alone changes nothing. That is KUI's own
//! rule for now: it is meant to match macOS's own scroll bars, and no one
//! has yet checked it against them. Paging (macOS's default) moves a page toward the press
//! (a down past the track's ends moves nothing) and takes the pointer:
//! held, it pages again after 500 ms and then each 50 ms, until the thumb
//! is at the pointer. A pointer that moves on past the thumb, the way the
//! press went, starts it again. Jumping brings the thumb's middle to the
//! press, which goes on as a drag. Each press reads the setting at its
//! down. The press ends at the up or a cancel, when a page moves nothing,
//! and when the bar is gone or hidden; then nothing is armed, so a still
//! window wakes for nothing. Either way the grip keeps its press (the down,
//! the up, and the click, drag start or long press it makes) from the page.
//!
//! **What the bar shows of it.** The grip draws nothing; it tells its bar
//! ([`super::ScrollBarBody`]) when the pointer comes over the strip or
//! leaves it, and when a press on the thumb or the track begins and ends
//! ([`BarTouch`]), and the bar repaints alone, in the theme's look for it
//! ([`crate::feel::BarLook`]). The whole strip is the bar's for this, as it
//! is for a press: a scroll that moves the thumb under a still pointer
//! changes no look and repaints nothing. A press shows until its up or a
//! cancel, wherever the pointer goes, also once a page has nothing left to
//! move. A grip that goes (its bar hides, the scroll unmounts, an axis is
//! dropped) hears the pointer leave and says so, so a bar that comes back
//! is at rest until the pointer is over it again.
//!
//! A handler reads the model as it stands through the lease: the extent the
//! last frame placed, and the position as the last write left it (a wheel
//! earlier in the same input batch included).

use std::cell::Cell;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use kui_core::input::{Button, Event, Handled, Modifiers, Point};
use kui_core::layout::{Axis, Constraints, Size};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, RecordReserve};
use kui_core::phase::{
    Body, EventCx, Lease, MeasureCx, PAINT, PlaceCx, PropsCx, Rd, StateId, lane,
};

use crate::button::inside;
use crate::feel::ScrollMetrics;
use crate::kinds;
use crate::look::{WidgetInput, WidgetProps};
use crate::non_negative;

use super::{
    BarAxis, BarGeometry, BarTouch, ScrollAt, ScrollAxes, ScrollBarBody, ScrollKey, ScrollModel,
    ScrollState, ScrollStep, bars, scroll_step,
};

/// The Paint lane, marked on the bar when its touch changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);
/// How long a press on the track is held before it pages again.
const FIRST_REPEAT: Duration = Duration::from_millis(500);
/// And between the pages after that.
const REPEAT: Duration = Duration::from_millis(50);

/// Props of a [`ScrollGripSlotBody`] and of the [`ScrollGripBody`] it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScrollGrip<A: ScrollAt = StateId<ScrollState>> {
    pub(crate) state: A,
    pub(crate) axes: ScrollAxes,
    pub(crate) axis: BarAxis,
    /// The bar it is under, which draws what the pointer does here.
    pub(crate) bar: NodeId,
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
    pub(super) const fn bar_index(self) -> usize {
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

/// A held press on the track beside the thumb.
#[derive(Debug, Clone, Copy)]
struct TrackPress {
    /// Where the pointer is along the axis.
    at: f32,
    /// Which way it pages: the side of the thumb it went down on.
    forward: bool,
    /// The thumb reached the pointer, so no deadline is armed.
    waits: bool,
}

/// The `POINTER` strip along one axis's track that drags its thumb, and
/// pages toward a press beside it or jumps the thumb to it.
pub struct ScrollGripBody<A: ScrollAt = StateId<ScrollState>> {
    /// The metrics its last `Measure` read: a handler has no `Rd` to read
    /// them through.
    metrics: Cell<Option<ScrollMetrics>>,
    /// While a drag holds the pointer: where on the thumb, along the axis,
    /// the press went down.
    grab: Option<f32>,
    /// While a press on the track beside the thumb holds the pointer.
    track: Option<TrackPress>,
    /// The pointer is over the strip.
    over: bool,
    /// A press that began on the thumb or the track is held.
    held: bool,
    /// What the bar was last told of this axis.
    told: BarTouch,
    _addr: PhantomData<fn() -> A>,
}

impl<A: ScrollAt> ScrollGripBody<A> {
    pub(crate) const fn new() -> Self {
        Self {
            metrics: Cell::new(None),
            grab: None,
            track: None,
            over: false,
            held: false,
            told: BarTouch::Rest,
            _addr: PhantomData,
        }
    }

    /// Tell `bar` what the pointer does on this axis's strip, when it
    /// changed: the bar's Paint, and nothing else, then runs.
    fn tell(&mut self, cx: &mut EventCx<'_>, bar: NodeId, axis: BarAxis) {
        let touch = if self.held {
            BarTouch::Pressed
        } else if self.over {
            BarTouch::Hover
        } else {
            BarTouch::Rest
        };
        if self.told == touch {
            return;
        }
        self.told = touch;
        if let Some(body) = cx.lease().body_mut::<ScrollBarBody<A>>(bar) {
            body.touch[axis.bar_index()] = touch;
            cx.lease().dirty(bar, PAINT_LANE);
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

    /// Put the thumb's `grab` point at `along`.
    #[inline]
    fn drag_to(&self, cx: &mut EventCx<'_>, grip: &ScrollGrip<A>, grab: f32, along: f32) {
        if let Some((g, _)) = self.thumb(cx.lease(), grip)
            && g.travel > 0.0
        {
            let to = along - grab - track_start(&g, grip.axis);
            let f = f64::from(to) / f64::from(g.travel);
            let (state, axis) = (grip.state, grip.axis.axis());
            cx.lease().update(state.state(), |root, marks| {
                state.set_fraction(root, marks, axis, f);
            });
        }
    }

    /// A primary down at `along`, on the track beside `thumb` (its length):
    /// jump there when the system's setting says to jump to the spot that's
    /// clicked, else page toward it; Option, alone or with other keys,
    /// swaps the two.
    #[cold]
    #[inline(never)]
    fn track_down(
        &mut self,
        cx: &mut EventCx<'_>,
        grip: &ScrollGrip<A>,
        (along, forward, thumb): (f32, bool, f32),
        modifiers: Modifiers,
    ) {
        if modifiers.contains(Modifiers::ALT) != cx.scroll_track_jumps() {
            let grab = 0.5 * thumb;
            self.drag_to(cx, grip, grab, along);
            self.grab = Some(grab);
            cx.capture();
        } else if page(cx, grip, forward) {
            cx.capture();
            // Refused (the window holds all it can): the press waits as at
            // the thumb, and a move past the thumb tries again.
            let armed = cx.arm_deadline(Some(cx.now() + FIRST_REPEAT));
            self.track = Some(TrackPress {
                at: along,
                forward,
                waits: !armed,
            });
        }
    }

    /// The pointer of a held track press moved to `along`: one that stopped
    /// at the thumb starts again when the pointer is past it.
    #[cold]
    #[inline(never)]
    fn track_move(&mut self, cx: &mut EventCx<'_>, grip: &ScrollGrip<A>, along: f32) -> Handled {
        let Some(press) = self.track.as_mut() else {
            return Handled::No;
        };
        press.at = along;
        let press = *press;
        if press.waits {
            match self.beyond(cx, grip, press) {
                Some(true) => {
                    let armed = cx.arm_deadline(Some(cx.now() + REPEAT));
                    self.track = Some(TrackPress {
                        waits: !armed,
                        ..press
                    });
                }
                Some(false) => {}
                // The bar went while it waited: the press is over, even if
                // the bar comes back.
                None => self.track = None,
            }
        }
        Handled::Yes
    }

    /// Whether `press` is past the thumb, the way it pages. `None` when the
    /// bar is gone (a hidden scroll places a zero extent, so it has none).
    fn beyond(
        &self,
        cx: &mut EventCx<'_>,
        grip: &ScrollGrip<A>,
        press: TrackPress,
    ) -> Option<bool> {
        let (g, fraction) = self.thumb(cx.lease(), grip)?;
        let start = track_start(&g, grip.axis) + fraction * g.travel;
        Some(if press.forward {
            press.at >= start + g.thumb
        } else {
            press.at < start
        })
    }

    /// The deadline armed for `fired` came due: page again, or stop.
    #[cold]
    #[inline(never)]
    fn track_beat(&mut self, cx: &mut EventCx<'_>, grip: &ScrollGrip<A>, fired: Instant) {
        let Some(press) = self.track else {
            return;
        };
        let pages = match self.beyond(cx, grip, press) {
            Some(true) => page(cx, grip, press.forward),
            Some(false) => {
                self.track = Some(TrackPress {
                    waits: true,
                    ..press
                });
                return;
            }
            None => false,
        };
        if pages {
            // From the instant that fired, so the beat is even. After a
            // stall of a beat or more, a whole beat from now: the missed
            // pages are skipped, never paged at once.
            let now = cx.now();
            let next = if fired + REPEAT > now {
                fired + REPEAT
            } else {
                now + REPEAT
            };
            // Refused (the window holds all it can): the press waits as at
            // the thumb, and a move past the thumb tries again (F-930).
            // Today this cannot happen: the deadline that fired freed its
            // slot before this handler ran, so the beat's own re-arm finds
            // room. The check guards a window that hands the slot on later.
            if !cx.arm_deadline(Some(next)) {
                self.track = Some(TrackPress {
                    waits: true,
                    ..press
                });
            }
        } else {
            self.track = None;
        }
    }

    /// The press ended: no drag, no page, nothing armed.
    fn end_press(&mut self, cx: &mut EventCx<'_>) {
        self.held = false;
        self.grab = None;
        if self.track.take().is_some() {
            let _ = cx.arm_deadline(None);
        }
    }
}

/// Move `grip`'s scroll a page. Returns whether it moved.
fn page<A: ScrollAt>(cx: &mut EventCx<'_>, grip: &ScrollGrip<A>, forward: bool) -> bool {
    let to = ScrollKey {
        axis: grip.axis.axis(),
        forward,
        step: ScrollStep::Page,
    };
    scroll_step(cx.lease(), grip.state, grip.axes, to)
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
        // A grip that has unmounted hears its last `Leave` with its props
        // still at hand, so a bar that lives on rests on this axis.
        let Some(grip) = cx.widget::<ScrollGrip<A>>().map(|grip| **grip) else {
            return Handled::No;
        };
        let handled = self.take(cx, &grip, event);
        self.tell(cx, grip.bar, grip.axis);
        handled
    }
}

impl<A: ScrollAt> ScrollGripBody<A> {
    /// Take `event`, `grip` its props.
    fn take(&mut self, cx: &mut EventCx<'_>, grip: &ScrollGrip<A>, event: &Event<'_>) -> Handled {
        // By the position, at every button and every move: while a second
        // button keeps the capture, no Enter and no Leave says it.
        if let Event::Down { at, .. } | Event::Move { at } | Event::Up { at, .. } = *event {
            self.over = inside(at, cx.size());
        }
        match *event {
            Event::Enter => {
                self.over = true;
                Handled::No
            }
            Event::Leave => {
                // A captor hears no Leave, so a press it had is over, and
                // its up will not come here: the core ends the capture of a
                // captor that hides, with no Cancel when another node's
                // button went down first.
                self.over = false;
                self.end_press(cx);
                Handled::No
            }
            Event::Down {
                button: Button::Primary,
                at,
                modifiers,
                ..
            } => {
                let Some((g, fraction)) = self.thumb(cx.lease(), grip) else {
                    return Handled::No;
                };
                let along = grip.axis.along(at);
                let track = track_start(&g, grip.axis);
                let start = track + fraction * g.travel;
                if along >= start && along < start + g.thumb {
                    self.grab = Some(along - start);
                    cx.capture();
                } else if along >= track && along < track + g.travel + g.thumb {
                    let press = (along, along >= start, g.thumb);
                    self.track_down(cx, grip, press, modifiers);
                }
                self.held = self.grab.is_some() || self.track.is_some();
                // Past the track (its end margins, the corner between two
                // bars) a press moves nothing, as past a scroller's slot.
                Handled::Yes
            }
            Event::Move { at } => {
                let along = grip.axis.along(at);
                let Some(grab) = self.grab else {
                    if self.track.is_none() {
                        return Handled::No;
                    }
                    return self.track_move(cx, grip, along);
                };
                self.drag_to(cx, grip, grab, along);
                Handled::Yes
            }
            Event::Up {
                button: Button::Primary,
                ..
            } => {
                self.end_press(cx);
                Handled::Yes
            }
            Event::Cancel => {
                self.end_press(cx);
                Handled::No
            }
            Event::Deadline { at } => {
                self.track_beat(cx, grip, at);
                Handled::Yes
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
