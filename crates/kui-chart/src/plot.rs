//! The plot: the chart's own background, its gridlines, its bars, its
//! target lines and the zero line, in one segment.
//!
//! Its Paint reads the data, the target, the hidden stacks and the tick
//! memo: a write to the data re-records the bars (and the gridlines with
//! them, a dozen lines), and nothing else in the chart. The bars' edges
//! are on whole device pixels ([`crate::bars`]), so a stack shows no seam.
//!
//! **Over and under.** With a target and [`crate::BarChart::over_under`],
//! a chart showing one stack draws each bar in the over or the under
//! colour (above its target or not); one showing more draws its stacks in
//! the series ramp without those two colours, and lays the over colour,
//! soft, on the part of each bar over its target ([`over_part`]).
//!
//! **The pointer.** The plot takes it when the chart has a readout, a pick
//! or the app's hover cell. A move tests what is under it against the bars
//! its last Paint drew and writes the hover cell, which skips an equal
//! value ([`crate::hover`]); a leave and a wheel clear it (the wheel goes on
//! to scroll the page); a click on a bar runs the chart's pick.

use std::cell::Cell as StdCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::input::{Button, Event, Handled, Point};
use kui_core::layout::Size;
use kui_core::node::{MountSpec, NodeFlags, RecordReserve, SegmentSpec};
use kui_core::paint::{Dash, Stroke};
use kui_core::phase::{Body, EventCx, Lens, MeasureCx, PaintCx, PlaceCx, Rd, State, StateId, lane};
use kui_locale::Fixed;
use kui_records::{KindId, Paint};
use kui_widgets::{Look, Widget, WidgetInput, WidgetProps};

use crate::bars::{Bar, Bars, Map, each_bar, each_target, hit};
use crate::chart::{ChartState, Stack, hidden_of};
use crate::data::shown;
use crate::hover::{Hit, Hover, OnPick, Pick, Stamp};
use crate::roles::{Role, SOFT_ALPHA, paint, series_paint, with_alpha};
use crate::ticks::MAX_TARGET;
use crate::{Cats, kinds};

/// The plot's node.
pub(crate) struct Plot<S, P> {
    pub(crate) data: Lens<S, Local<Cats>>,
    pub(crate) target: Option<Lens<S, Local<Cats>>>,
    pub(crate) st: StateId<ChartState>,
    pub(crate) stack: Stack,
    pub(crate) horizontal: bool,
    pub(crate) over_under: bool,
    /// The most bars and categories it may draw (the data's capacity).
    pub(crate) cap: Cap,
    /// The app's hover cell, else the chart's own.
    pub(crate) hover: Option<Lens<S, Local<Hover>>>,
    /// What a click on a bar runs.
    pub(crate) pick: P,
    /// Whether it takes the pointer.
    pub(crate) pointer: bool,
}

/// The most a plot may draw, for its record reserve.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Cap {
    /// Bars: categories × stacks.
    pub(crate) bars: u32,
    /// Categories: one target line each.
    pub(crate) cats: u32,
}

impl<S, P: PartialEq> PartialEq for Plot<S, P> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.target == other.target
            && self.st == other.st
            && self.stack == other.stack
            && self.horizontal == other.horizontal
            && self.over_under == other.over_under
            && self.cap == other.cap
            && self.hover == other.hover
            && self.pick == other.pick
            && self.pointer == other.pointer
    }
}

/// The lines a plot draws besides its bars and targets: a gridline per
/// tick and the zero line.
const LINES: u32 = MAX_TARGET as u32 + 2;

/// A target line's width, in points.
pub const TARGET_WIDTH: f32 = 1.5;

impl<S: State, P: OnPick> Widget for Plot<S, P> {
    type Body = PlotBody<S, P>;

    fn spec(&self) -> MountSpec {
        let targets = if self.target.is_some() {
            self.cap.cats
        } else {
            0
        };
        // With over and under, a bar may lay its over part on top.
        let overlays = if self.over_under { self.cap.bars } else { 0 };
        let flags = if self.pointer {
            NodeFlags::POINTER
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags,
            reserve: RecordReserve::NONE
                .records(
                    KindId::Quad,
                    (self.cap.bars.saturating_add(1)).saturating_add(overlays),
                )
                .records(KindId::Line, LINES.saturating_add(targets)),
            ..MountSpec::new(kinds::PLOT).segment(SegmentSpec {
                overlay: false,
                root: false,
            })
        }
    }

    fn make() -> PlotBody<S, P> {
        PlotBody {
            px: StdCell::new(1.0),
            drawn: None,
            _data: PhantomData,
        }
    }
}

/// The plot's body.
pub(crate) struct PlotBody<S, P> {
    /// Device pixels a point, from its Measure.
    px: StdCell<f32>,
    /// How its last Paint laid the bars out, for the hit test.
    drawn: Option<Drawn>,
    _data: PhantomData<fn(&S, &P)>,
}

/// How a Paint laid the bars out.
#[derive(Clone, Copy, Debug)]
struct Drawn {
    map: Option<Map>,
    how: Bars,
    cross: f32,
    px: f32,
}

/// Tick `i` of `count`'s position along an axis `length` long: evenly
/// spaced, the first at the bottom of a vertical axis (from its top) or at
/// the left of a horizontal one. The value axis places its labels with the
/// same.
pub(crate) fn tick_at(i: u8, count: u8, length: f32, horizontal: bool) -> f32 {
    if count < 2 {
        return if horizontal { 0.0 } else { length };
    }
    let at = f32::from(i) / f32::from(count - 1);
    length * if horizontal { at } else { 1.0 - at }
}

/// Whether amount `raw` at `scale` decimals is over `goal`, exactly,
/// whatever their scales.
fn is_over(raw: i128, scale: u8, goal: Fixed) -> bool {
    let s = scale.max(goal.scale);
    let at =
        |raw: i128, scale: u8| raw.saturating_mul(10_i128.saturating_pow(u32::from(s - scale)));
    at(raw, scale) > at(i128::from(goal.raw), goal.scale)
}

/// Over and under: the target a chart's bars are compared with, and
/// whether one stack shows (then each bar takes the over or the under
/// colour).
#[derive(Clone, Copy)]
pub(crate) struct OverUnder<'a> {
    target: &'a Cats,
    one: bool,
}

impl<'a> OverUnder<'a> {
    /// Over and under against `target`, on data of `stacks` stacks with
    /// those `hidden` hides.
    pub(crate) fn new(target: &'a Cats, stacks: usize, hidden: u16) -> Self {
        let one = (0..stacks).filter(|&k| shown(k, hidden)).count() == 1;
        Self { target, one }
    }

    /// Category `cat`'s target: the target's first stack.
    fn goal(&self, cat: usize) -> Option<Fixed> {
        self.target.value(cat, 0)
    }
}

/// The colour of bar `(cat, stack)` of `data`. With over and under
/// (`over_under`) and one stack shown, the over colour above its
/// category's target and the under colour at or below it; else its stack's
/// colour, in the ramp over and under picks. The plot draws each bar in
/// it, and the readout each line's swatch.
pub(crate) fn bar_ink(
    look: Look,
    data: &Cats,
    (cat, stack): (usize, usize),
    over_under: Option<OverUnder<'_>>,
) -> Paint {
    let Some(ou) = over_under else {
        return series_paint(look, stack as u8, false);
    };
    match ou.goal(cat) {
        Some(goal) if ou.one => {
            let over =
                (data.value(cat, stack)).is_some_and(|v| is_over(i128::from(v.raw), v.scale, goal));
            paint(look, if over { Role::Over } else { Role::Under })
        }
        _ => series_paint(look, stack as u8, true),
    }
}

/// The part of `bar` over its category's target `goal`, if any, on a
/// chart that shows more than one stack.
///
/// A bar above zero is over from the target line up. One below zero is at
/// its amount only at its lower end, so all of it is over or none is, by
/// that end (a stack's: its negative amounts' sum): the line it passes on
/// the way down says nothing. So a bar is over here exactly when
/// [`bar_ink`] gives it the over colour alone.
fn over_part(data: &Cats, how: Bars, bar: &Bar, map: &Map, goal: Fixed) -> Option<[f32; 4]> {
    let raw = *data.row(bar.cat).get(bar.stack)?;
    if raw >= 0 {
        return past(bar.rect, map.at_of(goal, data.scale())?, how.horizontal);
    }
    // No amount below zero is over a target of zero or more.
    if goal.raw >= 0 {
        return None;
    }
    let end = if how.stacked {
        data.stack_sums_shown(bar.cat, how.hidden).0
    } else {
        i128::from(raw)
    };
    is_over(end, data.scale(), goal).then_some(bar.rect)
}

/// The part of `rect` past the target line at `at` (above it, or right of
/// it on a horizontal chart), if any.
fn past(rect: [f32; 4], at: f32, horizontal: bool) -> Option<[f32; 4]> {
    let [x0, y0, x1, y1] = rect;
    if horizontal {
        (x1 > at).then(|| [x0.max(at), y0, x1, y1])
    } else {
        (y0 < at).then(|| [x0, y0, x1, y1.min(at)])
    }
}

impl<S: State, P: OnPick> PlotBody<S, P> {
    /// What is under `at` in `plot`, as its last Paint drew it, with the
    /// stamp of the plot as it is.
    fn hover_at(&self, cx: &mut EventCx<'_>, plot: &Plot<S, P>, at: Point) -> Hover {
        let size = cx.size();
        let Some(drawn) = self.drawn else {
            return Hover::NONE;
        };
        let lease = &*cx.lease();
        let Some(data) = lease.state(plot.data.state()) else {
            return Hover::NONE;
        };
        let data = plot.data.get(data).get(lease);
        let under = hit(
            data,
            drawn.how,
            drawn.map.as_ref(),
            drawn.cross,
            drawn.px,
            [at.x, at.y],
        );
        let at = under.map(|(cat, stack)| Hit {
            index: u32::try_from(cat).unwrap_or(u32::MAX),
            series: stack.map(|s| u32::try_from(s).unwrap_or(u32::MAX)),
        });
        Hover::pointer(at, Stamp::of(plot.st, size, data))
    }
}

/// Writes `hover` to `plot`'s hover cell (the app's, or the chart's own):
/// an equal value marks nothing.
fn write_hover<S: State, P>(cx: &mut EventCx<'_>, plot: &Plot<S, P>, hover: Hover) {
    match plot.hover {
        Some(cell) => {
            let _ = cx.update(cell.state(), move |s: &mut S, marks| {
                cell.get_mut(s).set(marks, hover)
            });
        }
        None => {
            let _ = cx.update(plot.st, move |s: &mut ChartState, marks| {
                s.hover_mut().set(marks, hover)
            });
        }
    }
}

impl<S: State, P: OnPick> Body for PlotBody<S, P> {
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(plot) = cx.widget::<Plot<S, P>>() else {
            return Handled::No;
        };
        let plot = &plot.widget;
        match *event {
            Event::Move { at } => {
                let hover = self.hover_at(cx, plot, at);
                write_hover(cx, plot, hover);
                Handled::No
            }
            // A wheel clears it and goes on, so the page still scrolls.
            Event::Leave | Event::Wheel { .. } => {
                write_hover(cx, plot, Hover::NONE);
                Handled::No
            }
            Event::Click {
                button: Button::Primary,
                at,
                ..
            } if P::RUNS => {
                // The bar under the click itself, not the last hover's.
                let hover = self.hover_at(cx, plot, at);
                write_hover(cx, plot, hover);
                match hover.at {
                    Some(Hit {
                        index,
                        series: Some(stack),
                    }) => {
                        plot.pick.pick(cx.lease(), Pick { cat: index, stack });
                        Handled::Yes
                    }
                    _ => Handled::No,
                }
            }
            _ => Handled::No,
        }
    }

    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.px.set(cx.scale());
        let c = cx.constraints();
        c.constrain(c.max)
    }

    /// With the app's hover cell, keeps the plot's size for the readouts on
    /// that cell ([`ChartState::plot_stamp`]). In Place and not in Measure:
    /// Place sees only the size the plot takes, while a parent may ask a
    /// Measure for a size it does not give, and drop what it writes. The
    /// size's readers are Paints, so they run in this frame.
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let plot = rd.widget::<Plot<S, P>>();
        if plot.hover.is_none() {
            return;
        }
        let Size { width, height } = cx.size();
        cx.update(plot.st, move |s: &mut ChartState, marks| {
            s.plot_size_mut().set(marks, [width, height]);
        });
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        self.drawn = None;
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let plot = rd.widget::<Plot<S, P>>();
        let look = plot.look;
        let horizontal = plot.horizontal;
        let st = rd.state(plot.st);
        let (along, cross) = if horizontal {
            (size.width, size.height)
        } else {
            (size.height, size.width)
        };
        let ticks = *rd
            .memo(st.tick_sets(plot.stack))
            .for_axis(along, horizontal);
        let data = rd.local(rd.field(plot.data));
        let hidden = hidden_of::<S, _>(rd, plot.st).over(data.stacks());
        let target = plot.target.map(|t| rd.local(rd.field(t)));
        let px = self.px.get();

        cx.fill_rect(
            [0.0, 0.0, size.width, size.height],
            paint(look, Role::PlotBg),
        );
        let map = Map::new(&ticks, data.scale(), along, px)
            .map(|m| if horizontal { m.rightward() } else { m });
        let how = Bars {
            stacked: plot.stack == Stack::Stacked,
            hidden,
            horizontal,
        };
        self.drawn = Some(Drawn {
            map,
            how,
            cross,
            px,
        });
        let zero = map.as_ref().map(|m| m.at(0));
        let line = |cx: &mut PaintCx<'_>, at: f32, ink| {
            if horizontal {
                cx.draw_hairline([at, 0.0], [at, size.height], ink);
            } else {
                cx.draw_hairline([0.0, at], [size.width, at], ink);
            }
        };
        let grid = paint(look, Role::Grid);
        for i in 0..ticks.count {
            let at = tick_at(i, ticks.count, along, horizontal);
            // The zero line is drawn on top, in the axis's colour.
            if zero.is_some_and(|z| (z - at).abs() < 0.5 / px) {
                continue;
            }
            line(cx, at, grid);
        }
        let Some(map) = map else {
            return;
        };
        let over_under = (target.filter(|_| plot.over_under))
            .map(|target| OverUnder::new(target, data.stacks().len(), hidden));
        match over_under {
            // Each bar in its stack's colour: nothing to compare it with.
            // `bar_ink`'s plain case, called straight: a bar costs no
            // more than its stack's colour.
            None => each_bar(data, how, &map, cross, px, |Bar { rect, stack, .. }| {
                cx.fill_rect(rect, series_paint(look, stack as u8, false));
            }),
            Some(ou) => {
                let over = with_alpha(paint(look, Role::Over), SOFT_ALPHA);
                each_bar(data, how, &map, cross, px, |bar| {
                    let ink = bar_ink(look, data, (bar.cat, bar.stack), Some(ou));
                    cx.fill_rect(bar.rect, ink);
                    // With more than one stack, the part over the target
                    // in the over colour, soft.
                    if !ou.one
                        && let Some(goal) = ou.goal(bar.cat)
                        && let Some(part) = over_part(data, how, &bar, &map, goal)
                    {
                        cx.fill_rect(part, over);
                    }
                });
            }
        }
        if let Some(target) = target {
            let stroke = Stroke::new(TARGET_WIDTH).dash(Dash::DASHED).unsnapped();
            let ink = paint(look, Role::Target);
            let cats = data.cats().len();
            each_target(
                target,
                data.scale(),
                cats,
                &map,
                cross,
                horizontal,
                |_, a, b| {
                    cx.stroke_line(a, b, stroke, ink);
                },
            );
        }
        if let Some(z) = zero.filter(|z| (0.0..=along).contains(z)) {
            line(cx, z, paint(look, Role::AxisText));
        }
    }
}
