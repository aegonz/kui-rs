//! `SingleChartCrosshairScene` — the canonical "one live chart + crosshair
//! at 120 Hz" workload, modeled as a realistic **deep view tree**.
//!
//! Unlike `chart_grid_stress` / `realistic_dashboard` (both a single
//! `CanvasView`, so their rebuild/layout phases are trivial and only the
//! render/tessellation path is exercised), this scene builds the tree the
//! client-terminal actually has around one chart, and drives the two
//! per-frame mutations the user sees:
//!
//! - **Live candle**: a chart leaf (`CanvasView`) that repaints every frame
//!   from a *peeked* atomic phase — mirrors `ChartElement::render` reading
//!   `model.peek()`. It does NOT subscribe the view tree, so a candle update
//!   marks nothing rebuild-dirty.
//! - **OHLC readout**: an overlay row of [`reactive_text()`] cells bound to a
//!   paint-only `Observable<Ohlc>` — mirrors `chart_ohlc_overlay`. A value
//!   change is `DirtyKind::Paint`: it must skip rebuild + layout.
//! - **Toolbar clock**: a `reactive_text` clock cell (paint-only).
//! - **Crosshair**: a per-frame `move_mouse` in [`Scene::drive_input`].
//!
//! What it isolates: with nothing marked rebuild-dirty (paint-only OHLC +
//! peeked candle + redraw-only crosshair), a correct framework should show
//! ~0 rebuild and ~0 layout per frame, paying only primitive collection.
//! Any rebuild / layout cost measured here is the per-frame full-tree waste
//! the profile fingered — this scene is the regression gate for fixing it.

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui::component::AnyView;
use kui::composites::reactive_text;
use kui::layout::{Point, Rect, Size};
use kui::render::RenderContext;
use kui::state::Observable;
use kui::style::{Color, DashPattern, Stroke};
use kui::{
    CanvasView, HStack, LayoutModifiers, Reactive, ReactiveContext, RectView, Spacer, TextView,
    VStack, VisualModifiers,
};

use crate::scene::Scene;

const CANDLES: usize = 150;

/// Minimal OHLC readout payload — the paint-only value the overlay cells
/// re-render from each frame.
#[derive(Clone, Default, PartialEq)]
struct Ohlc {
    o: f64,
    h: f64,
    l: f64,
    c: f64,
    vol: f64,
}

pub struct SingleChartCrosshairScene {
    /// Live-candle phase, peeked by the chart `CanvasView` each paint —
    /// NOT an Observable subscription, so it never dirties the tree.
    candle_phase: Arc<AtomicU64>,
    /// Paint-only OHLC readout feeding the overlay's `reactive_text` cells.
    ohlc: Observable<Ohlc>,
    /// Paint-only replay clock feeding the toolbar's `reactive_text` cell.
    clock: Observable<u64>,
    size: (f32, f32),
}

impl SingleChartCrosshairScene {
    pub fn new() -> Self {
        Self {
            candle_phase: Arc::new(AtomicU64::new(0)),
            ohlc: Observable::new(Ohlc::default()),
            clock: Observable::new(0),
            // A single chart fills the window — the user's exact scenario.
            size: (1600.0, 900.0),
        }
    }
}

impl Default for SingleChartCrosshairScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for SingleChartCrosshairScene {
    fn name(&self) -> &'static str {
        "single_chart_crosshair"
    }

    fn size(&self) -> (f32, f32) {
        self.size
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let candle = Arc::clone(&self.candle_phase);
        let ohlc = self.ohlc.clone();
        let clock = self.clock.clone();

        // OHLC readout row — paint-only `reactive_text` cells. A value
        // change marks `needs_paint`, never `needs_rebuild` / `needs_layout`.
        let ohlc_row = HStack::new((
            ohlc_cell(&ohlc, "O", |r| r.o),
            ohlc_cell(&ohlc, "H", |r| r.h),
            ohlc_cell(&ohlc, "L", |r| r.l),
            ohlc_cell(&ohlc, "C", |r| r.c),
            ohlc_cell(&ohlc, "Vol", |r| r.vol),
        ))
        .spacing(14.0)
        .padding(10.0);

        // Toolbar chrome — static ticker label + paint-only clock cell.
        let toolbar = HStack::new((
            TextView::new("REPLAY SPY · 1m")
                .font_size(13.0)
                .color(Color::rgb(0xcd, 0xd6, 0xf4)),
            Spacer::min(10.0),
            reactive_text(clock, |ms: &u64| {
                format!("09:31:{:02}.{:03}", ms / 1000 % 60, ms % 1000)
            })
            .color_fn(|_| Color::rgb(0xf9, 0xe2, 0xaf))
            .candidates(vec![Cow::Borrowed("09:31:59.999")]),
        ))
        .spacing(8.0)
        .padding(8.0);

        // Chart leaf — repaints every frame from the peeked atomic. The
        // overlay rides on top (the OHLC readout), exactly like the app.
        let chart = CanvasView::new(move |ctx, size| {
            let phase = candle.load(Ordering::Relaxed);
            draw_candles(ctx, size, phase);
        })
        .fill_width()
        .fill_height()
        .overlay(ohlc_row);

        // VStack(toolbar, chart) on a background panel, padded — the
        // wrapping layers a real grid cell would add.
        let root = VStack::new((toolbar, chart))
            .spacing(6.0)
            .padding(12.0)
            .background(RectView::new().fill(Color::rgb(0x11, 0x18, 0x22)));

        Box::new(root)
    }

    fn tick(&self, frame: u64) {
        // Live candle: bump the peeked phase (drives the chart repaint
        // without dirtying the tree).
        self.candle_phase.store(frame, Ordering::Relaxed);

        // OHLC readout + clock: paint-only observable writes (the values
        // the crosshair/last-candle would publish each tick).
        let base = 737.0 + (frame as f64 * 0.013).sin() * 1.5;
        self.ohlc.set(Ohlc {
            o: base,
            h: base + 0.21,
            l: base - 0.18,
            c: base + (frame as f64 * 0.05).cos() * 0.1,
            vol: 7000.0 + (frame % 500) as f64,
        });
        self.clock.set(frame.wrapping_mul(16));
    }

    fn drive_input(&self, harness: &mut kui_test::Harness, frame: u64) {
        // Crosshair: sweep the pointer across the chart each frame. In the
        // app this is a plain-field write + `EventOutcome::redraw()` — here
        // it exercises the per-move hit-test against a static tree (the
        // stationary-bounds spatial-index skip should hold).
        let (w, h) = self.size;
        let x = 40.0 + (frame % 600) as f32 / 600.0 * (w - 80.0);
        harness.move_mouse(x, h * 0.5);
    }
}

/// Variant of [`SingleChartCrosshairScene`] where **one leaf rebuild-dirties
/// every frame**
///
/// (a `TextView` bound to a scoped `Observable<u64>` read), exactly
/// like the real chart's per-tick `model.update()` (`DirtyKind::Rebuild`).
///
/// Geometry is static (the clock text uses a stable width), so a *correct*
/// framework should re-measure only the dirtied leaf + its ancestor chain and
/// cache-hit every clean sibling subtree. If instead the whole tree
/// re-measures (`layout_cache_misses` ≈ element count), that is the
/// O(tree-size)-per-frame bug the profile fingered: a localized content change
/// forces a full-tree relayout. This scene is the regression gate for the fix.
pub struct SingleChartRelayoutChurnScene {
    candle_phase: Arc<AtomicU64>,
    /// Rebuild-kind observable: a `Reactive::scope` subscriber rebuild-dirties
    /// every time this is `set()`, tripping the global `needs_layout`.
    rebuild_tick: Observable<u64>,
    size: (f32, f32),
}

impl SingleChartRelayoutChurnScene {
    pub fn new() -> Self {
        Self {
            candle_phase: Arc::new(AtomicU64::new(0)),
            rebuild_tick: Observable::new(0),
            size: (1600.0, 900.0),
        }
    }
}

impl Default for SingleChartRelayoutChurnScene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene for SingleChartRelayoutChurnScene {
    fn name(&self) -> &'static str {
        "single_chart_relayout_churn"
    }

    fn size(&self) -> (f32, f32) {
        self.size
    }

    fn root_blueprint(&self) -> Box<dyn AnyView> {
        let candle = Arc::clone(&self.candle_phase);
        let rebuild_tick = self.rebuild_tick.clone();
        let clock = Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            // REBUILD subscription: each `rebuild_tick.set()` marks only this
            // leaf scope rebuild-dirty — the framework analogue of the chart's
            // per-tick `model.update()`.
            let tick = ctx.read(&rebuild_tick);
            // Stable-width clock string (HH:MM:SS.mmm is fixed width) so the
            // change is size-neutral — yet it rides a rebuild subscription.
            TextView::new(format!("09:31:{:02}.{:03}", tick / 1000 % 60, tick % 1000))
                .font_size(13.0)
                .color(Color::rgb(0xf9, 0xe2, 0xaf))
        });

        let toolbar = HStack::new((
            TextView::new("REPLAY SPY · 1m")
                .font_size(13.0)
                .color(Color::rgb(0xcd, 0xd6, 0xf4)),
            Spacer::min(10.0),
            clock,
        ))
        .spacing(8.0)
        .padding(8.0);

        let chart = CanvasView::new(move |ctx, size| {
            draw_candles(ctx, size, candle.load(Ordering::Relaxed));
        })
        .fill_width()
        .fill_height();

        Box::new(
            VStack::new((toolbar, chart))
                .spacing(6.0)
                .padding(12.0)
                .background(RectView::new().fill(Color::rgb(0x11, 0x18, 0x22))),
        )
    }

    fn tick(&self, frame: u64) {
        self.candle_phase.store(frame, Ordering::Relaxed);
        // Rebuild-dirty one leaf every frame (size-neutral text change).
        self.rebuild_tick.set(frame.wrapping_mul(16));
    }
}

/// One labeled OHLC cell: a small static label + a paint-only value.
fn ohlc_cell(
    obs: &Observable<Ohlc>,
    label: &'static str,
    field: fn(&Ohlc) -> f64,
) -> impl kui::component::View {
    HStack::new((
        TextView::new(label)
            .font_size(11.0)
            .color(Color::rgb(0x6c, 0x70, 0x86)),
        reactive_text(obs.clone(), move |r: &Ohlc| format!("{:.2}", field(r)))
            .color_fn(|_| Color::rgb(0xcd, 0xd6, 0xf4))
            .candidates(vec![Cow::Borrowed("99999.99")]),
    ))
    .spacing(5.0)
}

/// Draw a candlestick series + a crosshair. ~150 candles → ~450 primitives,
/// representative of a real single-chart frame. Cheap relative to the
/// framework overhead we are measuring; the point is the tree around it.
#[allow(clippy::many_single_char_names)]
pub(crate) fn draw_candles(ctx: &mut RenderContext, size: Size, phase: u64) {
    let pad = 16.0;
    let inner_x = pad;
    let inner_y = pad;
    let inner_w = (size.width - 2.0 * pad).max(1.0);
    let inner_h = (size.height - 2.0 * pad).max(1.0);
    let p = phase as f32 * 0.05;

    let body_w_outer = inner_w / CANDLES as f32;
    let body_w = body_w_outer * 0.6;
    let wick_stroke = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    for i in 0..CANDLES {
        let cx = inner_x + (i as f32 + 0.5) * body_w_outer;
        let t = p + i as f32 * 0.3;
        let mid = inner_y + inner_h * 0.5;
        let high = mid - inner_h * 0.30 + t.sin() * inner_h * 0.10;
        let low = mid + inner_h * 0.30 + t.cos() * inner_h * 0.10;
        let open = mid + (t * 1.5).cos() * inner_h * 0.18;
        let close = mid + (t * 2.0).sin() * inner_h * 0.18;

        ctx.draw_line(Point::new(cx, high), Point::new(cx, low), wick_stroke);

        let body_top = open.min(close);
        let body_bot = open.max(close);
        let body_color = if close < open {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        };
        ctx.fill_rect(
            Rect::from_xywh(
                cx - body_w * 0.5,
                body_top,
                body_w,
                (body_bot - body_top).max(1.0),
            ),
            body_color,
        );
    }

    // Crosshair vertical line, swept by the peeked phase.
    let cross_x = inner_x + (phase % 600) as f32 / 600.0 * inner_w;
    ctx.draw_dashed_line(
        Point::new(cross_x, inner_y),
        Point::new(cross_x, inner_y + inner_h),
        Stroke::new(Color::rgba(0xff, 0xff, 0xff, 0x66), 1.0),
        DashPattern::new(4.0, 4.0),
    );
}
