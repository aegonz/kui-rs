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
//! soft, on the part of each bar past its target.

use std::cell::Cell as StdCell;
use std::cmp::Ordering;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::paint::{Dash, Stroke};
use kui_core::phase::{Body, Lens, MeasureCx, PaintCx, Rd, State, StateId, lane};
use kui_locale::Fixed;
use kui_records::KindId;
use kui_widgets::{Widget, WidgetProps};

use crate::bars::{Bar, Bars, Map, each_bar, each_target};
use crate::chart::{ChartState, Stack};
use crate::data::shown;
use crate::roles::{Role, SOFT_ALPHA, paint, series_paint, with_alpha};
use crate::ticks::MAX_TARGET;
use crate::{Cats, kinds};

/// The plot's node.
pub(crate) struct Plot<S> {
    pub(crate) data: Lens<S, Local<Cats>>,
    pub(crate) target: Option<Lens<S, Local<Cats>>>,
    pub(crate) st: StateId<ChartState>,
    pub(crate) stack: Stack,
    pub(crate) horizontal: bool,
    pub(crate) over_under: bool,
    /// The most bars and categories it may draw (the data's capacity).
    pub(crate) cap: Cap,
}

/// The most a plot may draw, for its record reserve.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Cap {
    /// Bars: categories × stacks.
    pub(crate) bars: u32,
    /// Categories: one target line each.
    pub(crate) cats: u32,
}

impl<S> PartialEq for Plot<S> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.target == other.target
            && self.st == other.st
            && self.stack == other.stack
            && self.horizontal == other.horizontal
            && self.over_under == other.over_under
            && self.cap == other.cap
    }
}

/// The lines a plot draws besides its bars and targets: a gridline per
/// tick and the zero line.
const LINES: u32 = MAX_TARGET as u32 + 2;

/// A target line's width, in points.
pub const TARGET_WIDTH: f32 = 1.5;

impl<S: State> Widget for Plot<S> {
    type Body = PlotBody<S>;

    fn spec(&self) -> MountSpec {
        let targets = if self.target.is_some() {
            self.cap.cats
        } else {
            0
        };
        // With over and under, a bar may lay its over part on top.
        let overlays = if self.over_under { self.cap.bars } else { 0 };
        MountSpec {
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

    fn make() -> PlotBody<S> {
        PlotBody {
            px: StdCell::new(1.0),
            _data: PhantomData,
        }
    }
}

/// The plot's body.
pub(crate) struct PlotBody<S> {
    /// Device pixels a point, from its Measure.
    px: StdCell<f32>,
    _data: PhantomData<fn(&S)>,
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

/// `a` against `b`, exactly, whatever their scales.
fn cmp_fixed(a: Fixed, b: Fixed) -> Ordering {
    let s = a.scale.max(b.scale);
    let at =
        |v: Fixed| i128::from(v.raw).saturating_mul(10_i128.saturating_pow(u32::from(s - v.scale)));
    at(a).cmp(&at(b))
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

impl<S: State> Body for PlotBody<S> {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        self.px.set(cx.scale());
        let c = cx.constraints();
        c.constrain(c.max)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let plot = rd.widget::<Plot<S>>();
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
        let hidden = rd.local(st.hidden_cell()).over(data.stacks());
        let target = plot.target.map(|t| rd.local(rd.field(t)));
        let px = self.px.get();

        cx.fill_rect(
            [0.0, 0.0, size.width, size.height],
            paint(look, Role::PlotBg),
        );
        let map = Map::new(&ticks, data.scale(), along, px)
            .map(|m| if horizontal { m.rightward() } else { m });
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
        let how = Bars {
            stacked: plot.stack == Stack::Stacked,
            hidden,
            horizontal,
        };
        let over_under = plot.over_under && target.is_some();
        if !over_under {
            // Each bar in its stack's colour: nothing to compare it with.
            each_bar(data, how, &map, cross, px, |Bar { rect, stack, .. }| {
                cx.fill_rect(rect, series_paint(look, stack as u8, false));
            });
        }
        let one = (0..data.stacks().len())
            .filter(|&k| shown(k, hidden))
            .count()
            == 1;
        let over = with_alpha(paint(look, Role::Over), SOFT_ALPHA);
        let over_under_bars = |Bar { rect, cat, stack }: Bar| {
            let goal = target.and_then(|t| t.value(cat, 0));
            let ink = match goal {
                Some(goal) if one => {
                    let v = data.value(cat, stack).unwrap_or(goal);
                    if cmp_fixed(v, goal) == Ordering::Greater {
                        paint(look, Role::Over)
                    } else {
                        paint(look, Role::Under)
                    }
                }
                _ => series_paint(look, stack as u8, true),
            };
            cx.fill_rect(rect, ink);
            if !one
                && let Some(goal) = goal
                && let Some(at) = map.at_of(goal, data.scale())
                && let Some(part) = past(rect, at, horizontal)
            {
                cx.fill_rect(part, over);
            }
        };
        if over_under {
            each_bar(data, how, &map, cross, px, over_under_bars);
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
