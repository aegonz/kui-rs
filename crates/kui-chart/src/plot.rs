//! The plot: the chart's own background, its gridlines, its bars and the
//! zero line, in one segment.
//!
//! Its Paint reads the data and the tick memo: a write to the data
//! re-records the bars (and the gridlines with them, a dozen lines), and
//! nothing else in the chart. The bars' edges are on whole device pixels
//! ([`crate::bars`]), so a stack shows no seam.

use std::cell::Cell as StdCell;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::layout::Size;
use kui_core::node::{MountSpec, RecordReserve, SegmentSpec};
use kui_core::phase::{Body, Lens, MeasureCx, PaintCx, Rd, State, StateId, lane};
use kui_records::KindId;
use kui_widgets::{Widget, WidgetProps};

use crate::bars::{Map, each_bar};
use crate::chart::{ChartState, Stack};
use crate::roles::{Role, paint};
use crate::ticks::MAX_TARGET;
use crate::{Cats, kinds};

/// The plot's node.
pub(crate) struct Plot<S> {
    pub(crate) data: Lens<S, Local<Cats>>,
    pub(crate) st: StateId<ChartState>,
    pub(crate) stack: Stack,
    /// The most bars it may draw (the data's capacity).
    pub(crate) cap: u32,
}

impl<S> PartialEq for Plot<S> {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
            && self.st == other.st
            && self.stack == other.stack
            && self.cap == other.cap
    }
}

/// The lines a plot draws besides its bars: a gridline per tick and the
/// zero line.
const LINES: u32 = MAX_TARGET as u32 + 2;

impl<S: State> Widget for Plot<S> {
    type Body = PlotBody<S>;

    fn spec(&self) -> MountSpec {
        MountSpec {
            reserve: RecordReserve::NONE
                .records(KindId::Quad, self.cap.saturating_add(1))
                .records(KindId::Line, LINES),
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

/// Tick `i` of `count`'s height in a plot `height` tall, from its top:
/// evenly spaced, the first at the bottom. The value axis places its
/// labels with the same.
pub(crate) fn tick_y(i: u8, count: u8, height: f32) -> f32 {
    if count < 2 {
        return height;
    }
    height * (1.0 - f32::from(i) / f32::from(count - 1))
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
        let st = rd.state(plot.st);
        let ticks = *rd.memo(st.tick_sets(plot.stack)).for_length(size.height);
        let data = rd.local(rd.field(plot.data));
        let px = self.px.get();

        cx.fill_rect(
            [0.0, 0.0, size.width, size.height],
            paint(look, Role::PlotBg),
        );
        let map = Map::new(&ticks, data.scale(), size.height, px);
        let zero = map.as_ref().map(|m| m.y(0));
        let grid = paint(look, Role::Grid);
        for i in 0..ticks.count {
            let y = tick_y(i, ticks.count, size.height);
            // The zero line is drawn on top, in the axis's colour.
            if zero.is_some_and(|z| (z - y).abs() < 0.5 / px) {
                continue;
            }
            cx.draw_hairline([0.0, y], [size.width, y], grid);
        }
        let Some(map) = map else {
            return;
        };
        let stacked = plot.stack == Stack::Stacked;
        each_bar(data, stacked, &map, size.width, px, |rect, stack| {
            cx.fill_rect(rect, paint(look, Role::Series(stack as u8)));
        });
        if let Some(z) = zero.filter(|z| (0.0..=size.height).contains(z)) {
            cx.draw_hairline([0.0, z], [size.width, z], paint(look, Role::AxisText));
        }
    }
}
