//! Replica chart painting: geometry, the six section painters and the uncached layers.

use kui::layout::{Point, Rect, Size};
use kui::render::RenderContext;
use kui::style::{Color, DashPattern, Stroke, TextStyle};

use super::model::{BAR_SECONDS, Candle, ChartModelReplica, synthetic_candle};

/// Width of the price axis.
pub const AXIS_WIDTH: f32 = 64.0;
/// Height of the time axis.
pub const TIME_AXIS_HEIGHT: f32 = 24.0;
/// Plot inset.
pub const PAD: f32 = 8.0;
/// Session length for the separators.
pub const SESSION_SECONDS: i64 = 1_800;

/// Plot geometry of one paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartGeometry {
    /// Element size.
    pub size: Size,
    /// Plot area.
    pub plot: Rect,
    /// Price at the plot bottom.
    pub low: f64,
    /// Price at the plot top.
    pub high: f64,
    /// Bar slots across the plot.
    pub slots: usize,
    /// Replay scroll in pixels.
    pub scroll_px: f32,
}

impl ChartGeometry {
    /// Geometry for `visible` bars in an element of `size`.
    pub fn new(size: Size, visible: &[Candle], scroll_px: u32) -> Self {
        let plot = Rect::from_xywh(
            PAD,
            PAD,
            (size.width - AXIS_WIDTH - 2.0 * PAD).max(1.0),
            (size.height - TIME_AXIS_HEIGHT - 2.0 * PAD).max(1.0),
        );
        let (low, high) = price_range(visible);
        Self {
            size,
            plot,
            low,
            high,
            slots: visible.len().max(1),
            scroll_px: scroll_px as f32,
        }
    }

    /// Width of one bar slot.
    pub fn slot_width(&self) -> f32 {
        self.plot.size.width / self.slots as f32
    }

    /// Center x of bar `index`.
    pub fn x_of(&self, index: usize) -> f32 {
        let slot = self.slot_width();
        self.plot.origin.x + (index as f32 + 0.5) * slot - self.scroll_px.rem_euclid(slot)
    }

    /// y of `price`.
    pub fn y_of(&self, price: f64) -> f32 {
        let span = (self.high - self.low).max(1e-9);
        let fraction = ((price - self.low) / span) as f32;
        self.plot.origin.y + self.plot.size.height * (1.0 - fraction)
    }

    /// Price at `y`.
    pub fn price_at(&self, y: f32) -> f64 {
        let fraction = f64::from(
            (self.plot.origin.y + self.plot.size.height - y) / self.plot.size.height.max(1.0),
        );
        self.low + (self.high - self.low) * fraction
    }

    /// Fingerprint part for the price range.
    pub fn price_bucket(&self) -> u64 {
        ((self.low * 100.0).round() as i64 as u64).rotate_left(21)
            ^ ((self.high * 100.0).round() as i64 as u64)
    }

    /// Fingerprint parts for the size (size-dependent sections).
    pub fn size_key(&self) -> [u64; 2] {
        [
            u64::from(self.size.width.to_bits()),
            u64::from(self.size.height.to_bits()),
        ]
    }

    /// Fingerprint part for the replay scroll.
    pub fn scroll_key(&self) -> u64 {
        u64::from(self.scroll_px.to_bits())
    }
}

/// Padded low/high of `visible`.
pub fn price_range(visible: &[Candle]) -> (f64, f64) {
    let (low, high) = visible
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(low, high), candle| {
            (low.min(candle.low), high.max(candle.high))
        });
    if low.is_finite() && high.is_finite() && high > low {
        let pad = (high - low) * 0.02;
        (low - pad, high + pad)
    } else {
        (736.0, 738.0)
    }
}

fn label_style() -> TextStyle {
    TextStyle::new()
        .font_size(11.0)
        .color(Color::rgb(0x9c, 0xa3, 0xaf))
}

fn grid_stroke() -> Stroke {
    Stroke::new(Color::rgba(0x94, 0xa3, 0xb8, 0x33), 1.0)
}

fn clock_label(time_s: i64) -> String {
    let minutes = time_s.div_euclid(60).rem_euclid(1_440);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}

/// Section 1: background.
pub fn paint_background(ctx: &mut RenderContext, geometry: &ChartGeometry) {
    ctx.fill_rect(
        Rect::new(Point::ZERO, geometry.size),
        Color::rgb(0x0f, 0x14, 0x1c),
    );
    ctx.fill_rect(geometry.plot, Color::rgb(0x11, 0x18, 0x22));
}

/// Section 2: price gridlines and labels.
pub fn paint_horizontal_grid(ctx: &mut RenderContext, geometry: &ChartGeometry, lines: usize) {
    let style = label_style();
    for line in 0..lines {
        let price =
            geometry.low + (geometry.high - geometry.low) * ((line as f64 + 0.5) / lines as f64);
        let y = geometry.y_of(price);
        ctx.draw_dashed_line(
            Point::new(geometry.plot.origin.x, y),
            Point::new(geometry.plot.right(), y),
            grid_stroke(),
            DashPattern::new(3.0, 3.0),
        );
        ctx.draw_text(
            &format!("{price:.2}"),
            Point::new(geometry.plot.origin.x + 4.0, y - 12.0),
            &style,
        );
    }
}

/// Section 3: time gridlines and labels.
pub fn paint_vertical_grid(
    ctx: &mut RenderContext,
    geometry: &ChartGeometry,
    visible: &[Candle],
    lines: usize,
) {
    let style = label_style();
    let step = (visible.len() / lines.max(1)).max(1);
    for (index, candle) in visible.iter().enumerate().step_by(step) {
        let x = geometry.x_of(index);
        ctx.draw_line(
            Point::new(x, geometry.plot.origin.y),
            Point::new(x, geometry.plot.bottom()),
            grid_stroke(),
        );
        ctx.draw_text(
            &clock_label(candle.time_s),
            Point::new(x - 16.0, geometry.plot.bottom() + 6.0),
            &style,
        );
    }
}

/// Section 4: session separators.
pub fn paint_session_separators(
    ctx: &mut RenderContext,
    geometry: &ChartGeometry,
    visible: &[Candle],
) {
    let stroke = Stroke::new(Color::rgba(0xf9, 0xe2, 0xaf, 0x55), 1.0);
    for (index, candle) in visible.iter().enumerate() {
        if candle.time_s.rem_euclid(SESSION_SECONDS) < BAR_SECONDS {
            let x = geometry.x_of(index);
            ctx.draw_dashed_line(
                Point::new(x, geometry.plot.origin.y),
                Point::new(x, geometry.plot.bottom()),
                stroke,
                DashPattern::new(6.0, 4.0),
            );
        }
    }
}

/// Section 5: price axis with the last-price tag.
pub fn paint_price_axis(
    ctx: &mut RenderContext,
    geometry: &ChartGeometry,
    lines: usize,
    last_price: f64,
) {
    let axis = Rect::from_xywh(geometry.plot.right(), 0.0, AXIS_WIDTH, geometry.size.height);
    ctx.fill_rect(axis, Color::rgb(0x14, 0x1b, 0x26));
    let style = label_style();
    for line in 0..=lines {
        let price =
            geometry.low + (geometry.high - geometry.low) * (line as f64 / lines.max(1) as f64);
        ctx.draw_text(
            &format!("{price:.2}"),
            Point::new(axis.origin.x + 6.0, geometry.y_of(price) - 6.0),
            &style,
        );
    }
    let y = geometry.y_of(last_price);
    ctx.fill_rounded_rect(
        Rect::from_xywh(axis.origin.x + 2.0, y - 8.0, AXIS_WIDTH - 4.0, 16.0),
        3.0,
        Color::rgb(0x89, 0xb4, 0xfa),
    );
    ctx.draw_text(
        &format!("{last_price:.2}"),
        Point::new(axis.origin.x + 6.0, y - 6.0),
        &TextStyle::new()
            .font_size(11.0)
            .color(Color::rgb(0x11, 0x11, 0x1b)),
    );
}

/// Section 6: the size-dependent backfill strip (client-app `pipeline/mod.rs:512`).
pub fn paint_backfill(
    ctx: &mut RenderContext,
    geometry: &ChartGeometry,
    model: &ChartModelReplica,
) {
    let Some(series) = model.indicators.first() else {
        return;
    };
    let columns = ((geometry.plot.size.width / 4.0) as usize).max(2);
    let strip_top = geometry.plot.bottom() - 36.0;
    let points: Vec<Point> = (0..columns)
        .map(|column| {
            let sample = series[column * series.len() / columns];
            let fraction = ((sample - 732.0) / 10.0).clamp(0.0, 1.0) as f32;
            Point::new(
                geometry.plot.origin.x + column as f32 * 4.0,
                strip_top + 32.0 * (1.0 - fraction),
            )
        })
        .collect();
    ctx.fill_rect(
        Rect::from_xywh(
            geometry.plot.origin.x,
            strip_top,
            geometry.plot.size.width,
            36.0,
        ),
        Color::rgba(0x89, 0xb4, 0xfa, 0x14),
    );
    ctx.draw_path(
        &points,
        false,
        Some(Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0)),
    );
    ctx.draw_text(
        "history loaded",
        Point::new(geometry.plot.origin.x + 6.0, strip_top + 2.0),
        &label_style(),
    );
}

/// Uncached: the candle series.
pub fn paint_candles(ctx: &mut RenderContext, geometry: &ChartGeometry, visible: &[Candle]) {
    let body = geometry.slot_width() * 0.6;
    let wick = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    for (index, candle) in visible.iter().enumerate() {
        let x = geometry.x_of(index);
        ctx.draw_line(
            Point::new(x, geometry.y_of(candle.high)),
            Point::new(x, geometry.y_of(candle.low)),
            wick,
        );
        let top = geometry.y_of(candle.open.max(candle.close));
        let bottom = geometry.y_of(candle.open.min(candle.close));
        let color = if candle.close >= candle.open {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        };
        ctx.fill_rect(
            Rect::from_xywh(x - body * 0.5, top, body, (bottom - top).max(1.0)),
            color,
        );
    }
}

/// Uncached: crosshair lines, price tag and OHLC readout.
pub fn paint_crosshair(
    ctx: &mut RenderContext,
    geometry: &ChartGeometry,
    at: Point,
    model: &ChartModelReplica,
) {
    let stroke = Stroke::new(Color::rgba(0xff, 0xff, 0xff, 0x66), 1.0);
    let dash = DashPattern::new(4.0, 4.0);
    ctx.draw_dashed_line(
        Point::new(at.x, geometry.plot.origin.y),
        Point::new(at.x, geometry.plot.bottom()),
        stroke,
        dash,
    );
    ctx.draw_dashed_line(
        Point::new(geometry.plot.origin.x, at.y),
        Point::new(geometry.plot.right(), at.y),
        stroke,
        dash,
    );
    let price = geometry.price_at(at.y);
    ctx.fill_rounded_rect(
        Rect::from_xywh(
            geometry.plot.right() + 2.0,
            at.y - 8.0,
            AXIS_WIDTH - 4.0,
            16.0,
        ),
        3.0,
        Color::rgb(0x45, 0x47, 0x5a),
    );
    ctx.draw_text(
        &format!("{price:.2}"),
        Point::new(geometry.plot.right() + 6.0, at.y - 6.0),
        &label_style(),
    );
    let readout = model.candles.last().map_or_else(String::new, |candle| {
        format!(
            "O {:.2}  H {:.2}  L {:.2}  C {:.2}  V {:.0}",
            candle.open, candle.high, candle.low, candle.close, candle.volume
        )
    });
    ctx.draw_text(
        &readout,
        Point::new(geometry.plot.origin.x + 6.0, geometry.plot.origin.y + 4.0),
        &label_style(),
    );
}

/// A static chart panel (RS-03 dashboard, RS-04 static panels).
pub fn paint_static_panel(ctx: &mut RenderContext, size: Size, seed: u64) {
    let offset = (seed as usize) * 97;
    let visible: Vec<Candle> = (offset..offset + 120).map(synthetic_candle).collect();
    let geometry = ChartGeometry::new(size, &visible, 0);
    paint_background(ctx, &geometry);
    paint_horizontal_grid(ctx, &geometry, 6);
    paint_candles(ctx, &geometry, &visible);
}
