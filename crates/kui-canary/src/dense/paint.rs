//! Dense chart painting: four panes, per-bar series, grid, axes and drawings.
//!
//! Every series primitive is emitted per bar on every paint, uncached, as
//! client-app's chart does (`workloads.md` §5 B1, "App-faithful costs kept").

use kui::layout::{Point, Rect, Size};
use kui::render::RenderContext;
use kui::style::{Color, Stroke, TextStyle};

use crate::chart::model::{Candle, ChartModelReplica};
use crate::chart::paint::{
    AXIS_WIDTH, ChartGeometry, PAD, TIME_AXIS_HEIGHT, paint_candles, price_range,
};

/// Share of the plot height the price pane takes.
pub const PRICE_SHARE: f32 = 0.62;
/// Share of the plot height the volume pane takes.
pub const VOLUME_SHARE: f32 = 0.12;
/// Drawings per chart.
pub const DRAWINGS: usize = 10;
/// Series primitives per visible bar (`design.md` §1: 3 + 9).
pub const OUTPUTS_PER_BAR: usize = 12;
/// Overlay symbols of the chart in compare mode.
pub const COMPARE_SYMBOLS: usize = 2;

/// A value band of one pane.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lane {
    /// The pane.
    pub rect: Rect,
    /// Value at the bottom.
    pub low: f64,
    /// Value at the top.
    pub high: f64,
}

impl Lane {
    /// y of `value`.
    pub fn y(&self, value: f64) -> f32 {
        let span = (self.high - self.low).max(1e-9);
        let fraction = ((value - self.low) / span) as f32;
        self.rect.origin.y + self.rect.size.height * (1.0 - fraction)
    }
}

/// The four panes of one paint; `price` carries the shared x axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Panes {
    /// Candles, overlays, drawings and the crosshair.
    pub price: ChartGeometry,
    /// Volume bars.
    pub volume: Lane,
    /// RSI.
    pub rsi: Lane,
    /// MACD, its signal and its histogram.
    pub macd: Lane,
}

/// The plot of an element of `size`: the replica chart's insets.
pub fn plot_area(size: Size) -> Rect {
    Rect::from_xywh(
        PAD,
        PAD,
        (size.width - AXIS_WIDTH - 2.0 * PAD).max(1.0),
        (size.height - TIME_AXIS_HEIGHT - 2.0 * PAD).max(1.0),
    )
}

/// The price pane of an element of `size`.
pub fn price_pane(size: Size) -> Rect {
    let plot = plot_area(size);
    Rect::from_xywh(
        plot.origin.x,
        plot.origin.y,
        plot.size.width,
        (plot.size.height * PRICE_SHARE).max(1.0),
    )
}

impl Panes {
    /// Panes for `visible` bars in an element of `size`, the price range
    /// scaled by `price_scale` about its middle (the axis drag).
    pub fn new(size: Size, visible: &[Candle], price_scale: f64) -> Self {
        let plot = plot_area(size);
        let price = price_pane(size);
        let volume_height = (plot.size.height * VOLUME_SHARE).max(1.0);
        let oscillator_height =
            ((plot.size.height - price.size.height - volume_height) * 0.5).max(1.0);
        let band =
            |top: f32, height: f32| Rect::from_xywh(plot.origin.x, top, plot.size.width, height);
        let (low, high) = price_range(visible);
        let middle = (low + high) * 0.5;
        let half = (high - low) * 0.5 * price_scale.max(1e-3);
        let volume_top = price.bottom();
        let rsi_top = volume_top + volume_height;
        let max_volume = visible
            .iter()
            .fold(1.0_f64, |max, candle| max.max(candle.volume));
        Self {
            price: ChartGeometry {
                size,
                plot: price,
                low: middle - half,
                high: middle + half,
                slots: visible.len().max(1),
                scroll_px: 0.0,
            },
            volume: Lane {
                rect: band(volume_top, volume_height),
                low: 0.0,
                high: max_volume,
            },
            rsi: Lane {
                rect: band(rsi_top, oscillator_height),
                low: 0.0,
                high: 100.0,
            },
            macd: Lane {
                rect: band(rsi_top + oscillator_height, oscillator_height),
                low: -6.0,
                high: 6.0,
            },
        }
    }

    /// The whole plot: all four panes.
    pub fn plot(&self) -> Rect {
        let top = self.price.plot.origin.y;
        Rect::from_xywh(
            self.price.plot.origin.x,
            top,
            self.price.plot.size.width,
            self.macd.rect.bottom() - top,
        )
    }
}

/// The nine indicator outputs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    /// Simple moving average (also the Bollinger middle band).
    Sma,
    /// Bollinger upper band.
    BollingerUpper,
    /// Bollinger lower band.
    BollingerLower,
    /// Exponential moving average.
    Ema,
    /// Volume-weighted average price.
    Vwap,
    /// Relative strength index.
    Rsi,
    /// MACD line.
    Macd,
    /// MACD signal line.
    MacdSignal,
    /// MACD histogram (one rect per bar).
    MacdHistogram,
}

impl Output {
    /// Paint order.
    pub const ALL: [Self; 9] = [
        Self::Sma,
        Self::BollingerUpper,
        Self::BollingerLower,
        Self::Ema,
        Self::Vwap,
        Self::Rsi,
        Self::Macd,
        Self::MacdSignal,
        Self::MacdHistogram,
    ];

    /// The model indicator series this output reads.
    pub const fn series(self) -> usize {
        match self {
            Self::Sma | Self::BollingerUpper | Self::BollingerLower => 0,
            Self::Ema => 1,
            Self::Vwap => 2,
            Self::Rsi => 3,
            Self::Macd | Self::MacdSignal | Self::MacdHistogram => 4,
        }
    }

    fn color(self) -> Color {
        match self {
            Self::Sma => Color::rgb(0xf9, 0xe2, 0xaf),
            Self::BollingerUpper | Self::BollingerLower => Color::rgba(0x89, 0xdc, 0xeb, 0xaa),
            Self::Ema => Color::rgb(0xcb, 0xa6, 0xf7),
            Self::Vwap => Color::rgb(0xfa, 0xb3, 0x87),
            Self::Rsi => Color::rgb(0x94, 0xe2, 0xd5),
            Self::Macd => Color::rgb(0x89, 0xb4, 0xfa),
            Self::MacdSignal => Color::rgb(0xf3, 0x8b, 0xa8),
            Self::MacdHistogram => Color::rgba(0xa6, 0xe3, 0xa1, 0x99),
        }
    }

    /// y at a bar of `candle` whose indicator deviation is `value`.
    ///
    /// The deviation is within ±5, so a price-pane output stays within 0.4
    /// of the close. A synthetic, snapshot, played-back or deck bar's high
    /// and low, a cold deck tile's placeholder included, are at least 0.4
    /// from its close. A print can make the forming bar's close its high or
    /// low, but keeps it within 737 ± 1.2, and every window that holds the
    /// forming bar is the newest 80 or more bars, whose unscaled price range
    /// spans at least 733.6..740.1. Either way the output stays inside the
    /// pane's price range at scale 1. A smaller price scale narrows the
    /// range about its middle, so the output can leave the pane: the app's
    /// clipped plot hides it there, but this element pushes no clip and
    /// draws it.
    fn y(self, panes: &Panes, candle: &Candle, value: f64) -> f32 {
        match self {
            Self::Sma => panes.price.y_of(value.mul_add(0.08, candle.close)),
            Self::BollingerUpper => panes.price.y_of(candle.close + band(value)),
            Self::BollingerLower => panes.price.y_of(candle.close - band(value)),
            Self::Ema => panes.price.y_of(value.mul_add(0.06, candle.close)),
            Self::Vwap => panes.price.y_of(value.mul_add(-0.04, candle.close)),
            Self::Rsi => panes.rsi.y(value.mul_add(8.0, 50.0)),
            Self::Macd => panes.macd.y(value),
            Self::MacdSignal => panes.macd.y(value * 0.8),
            Self::MacdHistogram => panes.macd.y(value * 0.2),
        }
    }
}

/// Distance of the Bollinger bands from the close at deviation `value`:
/// 0.2 to 0.4 for a deviation within ±5.
fn band(value: f64) -> f64 {
    value.abs().mul_add(0.04, 0.2)
}

/// Deviation of indicator `series` at absolute bar `bar`; the model's
/// series oscillate about 737.
pub fn indicator(model: &ChartModelReplica, series: usize, bar: usize) -> f64 {
    model
        .indicators
        .get(series % model.indicators.len().max(1))
        .and_then(|points| points.get(bar % points.len().max(1)))
        .map_or(0.0, |value| value - 737.0)
}

/// `HH:MM` of `time_s`, formatted on every paint as client-app formats its
/// time labels per frame.
pub fn clock_label(time_s: i64) -> String {
    let minutes = time_s.div_euclid(60).rem_euclid(1_440);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

fn label_style() -> TextStyle {
    TextStyle::new()
        .font_size(11.0)
        .color(Color::rgb(0x9c, 0xa3, 0xaf))
}

fn grid_stroke() -> Stroke {
    Stroke::new(Color::rgba(0x94, 0xa3, 0xb8, 0x33), 1.0)
}

/// Cached: the element background and the four pane fills.
pub fn paint_background(ctx: &mut RenderContext, panes: &Panes) {
    ctx.fill_rect(
        Rect::new(Point::ZERO, panes.price.size),
        Color::rgb(0x0f, 0x14, 0x1c),
    );
    for rect in [
        panes.price.plot,
        panes.volume.rect,
        panes.rsi.rect,
        panes.macd.rect,
    ] {
        ctx.fill_rect(rect, Color::rgb(0x11, 0x18, 0x22));
    }
}

/// Cached: the time grid across all panes, `lines` lines over `bars` bars.
pub fn paint_time_grid(ctx: &mut RenderContext, panes: &Panes, bars: usize, lines: usize) {
    let plot = panes.plot();
    let step = (bars / lines.max(1)).max(1);
    for index in (0..bars).step_by(step).take(lines) {
        let x = panes.price.x_of(index);
        ctx.draw_line(
            Point::new(x, plot.origin.y),
            Point::new(x, plot.bottom()),
            grid_stroke(),
        );
    }
}

/// The two ends of drawing `index`, a trend line in the price pane `plot`.
pub fn drawing_segment(plot: Rect, index: usize) -> (Point, Point) {
    let at = |x: f32, y: f32| {
        Point::new(
            plot.origin.x + plot.size.width * x,
            plot.origin.y + plot.size.height * y,
        )
    };
    let step = index as f32 / DRAWINGS as f32;
    (
        at(0.7f32.mul_add(step, 0.05), 0.6f32.mul_add(step, 0.15)),
        at(0.7f32.mul_add(step, 0.25), 0.5f32.mul_add(step, 0.25)),
    )
}

/// How close the pointer must be to a drawing to grab it.
pub const NEAR_DRAWING: f32 = 4.0;

/// Whether `at` is within [`NEAR_DRAWING`] of a drawing in the price pane `plot`.
pub fn near_drawing(plot: Rect, at: Point) -> bool {
    (0..DRAWINGS).any(|index| {
        let (from, to) = drawing_segment(plot, index);
        distance_to_segment(at, from, to) <= NEAR_DRAWING
    })
}

fn distance_to_segment(at: Point, from: Point, to: Point) -> f32 {
    let (dx, dy) = (to.x - from.x, to.y - from.y);
    let length_squared = dx.mul_add(dx, dy * dy);
    let along = if length_squared <= f32::EPSILON {
        0.0
    } else {
        ((at.x - from.x).mul_add(dx, (at.y - from.y) * dy) / length_squared).clamp(0.0, 1.0)
    };
    let nearest = Point::new(along.mul_add(dx, from.x), along.mul_add(dy, from.y));
    (at.x - nearest.x).hypot(at.y - nearest.y)
}

/// Cached: the drawings, one line each.
pub fn paint_drawings(ctx: &mut RenderContext, panes: &Panes) {
    let stroke = Stroke::new(Color::rgb(0xf2, 0xcd, 0xcd), 1.5);
    for index in 0..DRAWINGS {
        let (from, to) = drawing_segment(panes.price.plot, index);
        ctx.draw_line(from, to, stroke);
    }
}

/// Uncached: the horizontal price grid, `lines` lines across the price
/// pane.
pub fn paint_price_grid(ctx: &mut RenderContext, panes: &Panes, lines: usize) {
    let plot = panes.plot();
    let price = &panes.price;
    for line in 0..lines {
        let value = price.low + (price.high - price.low) * ((line as f64 + 0.5) / lines as f64);
        let y = price.y_of(value);
        ctx.draw_line(
            Point::new(plot.origin.x, y),
            Point::new(plot.right(), y),
            grid_stroke(),
        );
    }
}

/// Uncached: candles (wick and body) and volume, 3 per bar.
pub fn paint_bars(ctx: &mut RenderContext, panes: &Panes, visible: &[Candle]) {
    paint_candles(ctx, &panes.price, visible);
    let body = panes.price.slot_width() * 0.6;
    let floor = panes.volume.rect.bottom();
    for (index, candle) in visible.iter().enumerate() {
        let x = panes.price.x_of(index);
        let top = panes.volume.y(candle.volume);
        let color = if candle.close >= candle.open {
            Color::rgba(0xa6, 0xe3, 0xa1, 0x88)
        } else {
            Color::rgba(0xf3, 0x8b, 0xa8, 0x88)
        };
        ctx.fill_rect(
            Rect::from_xywh(x - body * 0.5, top, body, (floor - top).max(1.0)),
            color,
        );
    }
}

/// Uncached: the nine outputs. Eight lines of one segment per bar after
/// the first, and the MACD histogram's rect per bar.
pub fn paint_outputs(
    ctx: &mut RenderContext,
    panes: &Panes,
    model: &ChartModelReplica,
    start: usize,
    visible: &[Candle],
) {
    let body = panes.price.slot_width() * 0.6;
    let zero = panes.macd.y(0.0);
    for output in Output::ALL {
        let stroke = Stroke::new(output.color(), 1.0);
        let mut previous: Option<Point> = None;
        for (index, candle) in visible.iter().enumerate() {
            let x = panes.price.x_of(index);
            let value = indicator(model, output.series(), start + index);
            let y = output.y(panes, candle, value);
            if output == Output::MacdHistogram {
                ctx.fill_rect(
                    Rect::from_xywh(x - body * 0.5, y.min(zero), body, (y - zero).abs().max(1.0)),
                    output.color(),
                );
            } else {
                let point = Point::new(x, y);
                if let Some(from) = previous {
                    ctx.draw_line(from, point, stroke);
                }
                previous = Some(point);
            }
        }
    }
}

/// Uncached: compare mode, one line per overlay symbol, within 0.4 of the
/// close as the price-pane outputs are.
pub fn paint_compare(
    ctx: &mut RenderContext,
    panes: &Panes,
    model: &ChartModelReplica,
    start: usize,
    visible: &[Candle],
) {
    let stroke = Stroke::new(Color::rgba(0xf5, 0xc2, 0xe7, 0xcc), 1.0);
    for symbol in 0..COMPARE_SYMBOLS {
        let mut previous: Option<Point> = None;
        for (index, candle) in visible.iter().enumerate() {
            let value = indicator(model, 5 + symbol, start + index);
            let point = Point::new(
                panes.price.x_of(index),
                panes.price.y_of(value.mul_add(0.08, candle.close)),
            );
            if let Some(from) = previous {
                ctx.draw_line(from, point, stroke);
            }
            previous = Some(point);
        }
    }
}

/// Uncached: the price and time axes with labels formatted this paint:
/// `lines + 1` price labels, the last-price tag (a rect and a label) and
/// `lines` time labels, so `2·lines + 2` text runs.
pub fn paint_axes(
    ctx: &mut RenderContext,
    panes: &Panes,
    visible: &[Candle],
    lines: usize,
    last_price: f64,
) {
    let price = &panes.price;
    let axis = Rect::from_xywh(price.plot.right(), 0.0, AXIS_WIDTH, price.size.height);
    ctx.fill_rect(axis, Color::rgb(0x14, 0x1b, 0x26));
    let style = label_style();
    for line in 0..=lines {
        let value = price.low + (price.high - price.low) * (line as f64 / lines.max(1) as f64);
        ctx.draw_text(
            &format!("{value:.2}"),
            Point::new(axis.origin.x + 6.0, price.y_of(value) - 6.0),
            &style,
        );
    }
    let y = price.y_of(last_price);
    ctx.fill_rect(
        Rect::from_xywh(axis.origin.x + 2.0, y - 8.0, AXIS_WIDTH - 4.0, 16.0),
        Color::rgb(0x89, 0xb4, 0xfa),
    );
    ctx.draw_text(
        &format!("{last_price:.2}"),
        Point::new(axis.origin.x + 6.0, y - 6.0),
        &style,
    );
    let step = (visible.len() / lines.max(1)).max(1);
    let bottom = panes.plot().bottom();
    for (index, candle) in visible.iter().enumerate().step_by(step).take(lines) {
        ctx.draw_text(
            &clock_label(candle.time_s),
            Point::new(price.x_of(index) - 16.0, bottom + 6.0),
            &style,
        );
    }
}

#[cfg(test)]
mod tests {
    use kui::render::Primitive;

    use super::*;
    use crate::chart::model::synthetic_candle;
    use crate::dense::RESIDENT_BARS;
    use crate::dense::deck::Deck;
    use crate::dense::feed::{SNAPSHOT_BARS, snapshot_candle};
    use crate::weights::ReplicaWeights;

    fn bars(count: usize) -> Vec<Candle> {
        (0..count).map(synthetic_candle).collect()
    }

    const SIZE: Size = Size::new(500.0, 450.0);

    #[test]
    fn the_series_are_twelve_primitives_per_bar_less_eight() {
        let model = ChartModelReplica::synthetic(&ReplicaWeights::default());
        let visible = model.visible(2_000);
        let start = model.candles.len() - 2_000;
        let panes = Panes::new(SIZE, visible, 1.0);
        let mut series = RenderContext::new();
        paint_bars(&mut series, &panes, visible);
        paint_outputs(&mut series, &panes, &model, start, visible);
        assert_eq!(series.primitive_count(), OUTPUTS_PER_BAR * 2_000 - 8);
        let mut compare = RenderContext::new();
        paint_compare(&mut compare, &panes, &model, start, visible);
        assert_eq!(compare.primitive_count(), COMPARE_SYMBOLS * 1_999);
    }

    /// Every candle's wick, output point and compare segment of the newest
    /// 80, 500 and 2,000 bars of `model` lies inside its pane.
    fn assert_inside_panes(model: &ChartModelReplica, case: &str) {
        let inside = |pane: Rect, y: f32| (pane.origin.y..=pane.bottom()).contains(&y);
        for bars in [80, 500, 2_000] {
            let visible = model.visible(bars);
            let start = model.candles.len() - bars;
            let panes = Panes::new(SIZE, visible, 1.0);
            for (index, candle) in visible.iter().enumerate() {
                let (high, low) = (panes.price.y_of(candle.high), panes.price.y_of(candle.low));
                assert!(
                    inside(panes.price.plot, high) && inside(panes.price.plot, low),
                    "{case}: the candle at bar {index} of {bars} spans y {high} to {low}, \
                     outside {:?}",
                    panes.price.plot
                );
            }
            for output in Output::ALL {
                let pane = match output {
                    Output::Rsi => panes.rsi.rect,
                    Output::Macd | Output::MacdSignal | Output::MacdHistogram => panes.macd.rect,
                    _ => panes.price.plot,
                };
                for (index, candle) in visible.iter().enumerate() {
                    let value = indicator(model, output.series(), start + index);
                    let y = output.y(&panes, candle, value);
                    assert!(
                        inside(pane, y),
                        "{case}: {output:?} at bar {index} of {bars}: y {y} outside {pane:?}"
                    );
                }
            }
            let mut compare = RenderContext::new();
            paint_compare(&mut compare, &panes, model, start, visible);
            for primitive in compare.primitives() {
                let Primitive::Line(line) = primitive else {
                    panic!("compare mode draws lines only");
                };
                assert!(
                    inside(panes.price.plot, line.start.y) && inside(panes.price.plot, line.end.y),
                    "{case}: a compare segment of {bars} bars leaves the price pane: {:?} to {:?}",
                    line.start,
                    line.end
                );
            }
        }
    }

    #[test]
    fn every_series_point_stays_inside_its_pane() {
        let synthetic = ChartModelReplica::synthetic(&ReplicaWeights::default());
        assert_inside_panes(&synthetic, "synthetic");
        // Prints 16,366 and 8,529 land within 1e-7 of the print range's
        // ends, 737 ∓ 1.2. Each moves the forming bar's close past its low
        // or its high, which then equals the close.
        let mut printed = synthetic.clone();
        printed.apply_tick(16_366);
        let forming = printed.candles.last().expect("candles");
        assert_eq!(forming.low, forming.close, "the print sets the low");
        assert_inside_panes(&printed, "the lowest print");
        // Every window of this model is bars that playback walked on.
        let mut played = synthetic.clone();
        played.append_bars(2_000, 1);
        assert_inside_panes(&played, "playback");
        let mut snapshot = synthetic;
        let page: Vec<Candle> = (0..SNAPSHOT_BARS)
            .map(|index| snapshot_candle(1, index))
            .collect();
        snapshot.replace_tail(&page);
        assert_inside_panes(&snapshot, "a snapshot");
        snapshot.apply_tick(8_529);
        let forming = snapshot.candles.last().expect("candles");
        assert_eq!(forming.high, forming.close, "the print sets the high");
        assert_inside_panes(&snapshot, "a snapshot and the highest print");
    }

    #[test]
    fn a_deck_window_over_a_cold_tile_stays_inside_its_panes() {
        // Tiles 10 and 90 start cold. The first two windows end inside them,
        // so their newest 925 and 757 bars are placeholders, held at bar
        // 9,999's and 89,999's close; the last ends five bars into tile 11.
        for (seed, last) in [(0, 10_924), (3, 90_756), (0, 11_004)] {
            let deck = Deck::new(seed);
            let mut window = vec![deck.bar(0); RESIDENT_BARS];
            deck.window(last, &mut window);
            let mut model = ChartModelReplica::synthetic(&ReplicaWeights::default());
            model.rewrite_window(&window);
            assert_inside_panes(&model, &format!("deck {seed}'s window to bar {last}"));
        }
    }

    #[test]
    fn the_axes_format_two_text_runs_per_grid_line_plus_two() {
        let visible = bars(500);
        let panes = Panes::new(SIZE, &visible, 1.0);
        let mut axes = RenderContext::new();
        paint_axes(&mut axes, &panes, &visible, 12, visible[499].close);
        let texts = axes
            .primitives()
            .iter()
            .filter(|primitive| matches!(primitive, Primitive::Text(_)))
            .count();
        assert_eq!(texts, 2 * 12 + 2);
        let mut grid = RenderContext::new();
        paint_price_grid(&mut grid, &panes, 12);
        assert_eq!(grid.primitive_count(), 12);
    }

    #[test]
    fn ten_drawings_sit_in_the_price_pane() {
        let visible = bars(80);
        let panes = Panes::new(SIZE, &visible, 1.0);
        let mut drawings = RenderContext::new();
        paint_drawings(&mut drawings, &panes);
        assert_eq!(drawings.primitive_count(), DRAWINGS);
        assert_eq!(panes.price.plot, price_pane(SIZE));
        for index in 0..DRAWINGS {
            let (from, to) = drawing_segment(panes.price.plot, index);
            assert!(
                panes.price.plot.contains(from) && panes.price.plot.contains(to),
                "drawing {index}"
            );
        }
    }

    #[test]
    fn a_point_on_a_drawing_is_near_it_and_a_corner_is_not() {
        let plot = price_pane(SIZE);
        let (from, to) = drawing_segment(plot, 3);
        let middle = Point::new((from.x + to.x) * 0.5, (from.y + to.y) * 0.5 + 3.0);
        assert!(near_drawing(plot, middle));
        assert!(!near_drawing(
            plot,
            Point::new(plot.right() - 1.0, plot.origin.y + 1.0)
        ));
        let past_the_end = Point::new(
            (to.x - from.x).mul_add(0.5, to.x),
            (to.y - from.y).mul_add(0.5, to.y),
        );
        assert!(
            !near_drawing(plot, past_the_end),
            "a drawing ends at its end points, not on its line beyond them"
        );
    }

    #[test]
    fn a_larger_price_scale_widens_the_range_about_its_middle() {
        let visible = bars(500);
        let narrow = Panes::new(SIZE, &visible, 1.0);
        let wide = Panes::new(SIZE, &visible, 2.0);
        let middle = (narrow.price.low + narrow.price.high) * 0.5;
        let widened = wide.price.high - middle;
        assert!((widened - 2.0 * (narrow.price.high - middle)).abs() < 1e-9);
    }
}
