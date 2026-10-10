//! Heavy profiling stress fixture: a 24×16 grid of denser candlestick charts
//! plus an animated scrolling banner wrapped in a Gaussian blur group.
//!
//! Companion to [`chart_grid_stress`] — same shape, much higher pressure:
//!
//! - **~30 720 primitives per frame** baseline (vs. ~3 840 in the lighter
//!   example — about 8× the load). Defaults are 24 cols × 16 rows × ~80
//!   primitives per chart (15 dashed gridlines, 32 candle wicks, 32 filled
//!   rect bodies, 1 stroked moving-average polyline). Tuned so the M4-class
//!   GPU still animates smoothly at ≥30 fps; push `--charts 30 20` for the
//!   ~50 k-primitive over-budget capture mode (will run at ~24 fps and may
//!   look frozen because the OS throttles redraws once the app misses vsync
//!   on every frame).
//! - **Scrolling overlay banner** that translates by a non-integer pixel
//!   offset every frame, defeating `PrimitiveDamageTracker`'s content-hash
//!   cache — every frame is a fresh layout/diff for the banner region.
//! - **Backdrop-blur group** wraps the banner so the renderer captures it
//!   into an offscreen scratch texture every frame and runs a separable
//!   Gaussian blur. Exercises `unified::render_blur_jobs` +
//!   `unified::backdrop_blur_composite` continuously.
//! - **Pipeline-grouped emission** — the chart grid emits primitives in
//!   four pipeline-grouped passes (LineAA dashed → LineAA solid →
//!   Unified → PathAA) instead of per-cell interleaved. The renderer's
//!   `DrawBatch` coalescer collapses the entire grid into ≤ 4 draw
//!   calls per frame this way. The per-cell interleaved emission that
//!   the example originally used produced ~25 000 pipeline switches per
//!   frame and ~10 ms p50 in `CommandEncoder::finish`; the grouped
//!   pattern brings that down to ~320 µs. Any KUI app that batches by
//!   pipeline first and by visual layer second pays a tiny fraction of
//!   the command-encoder cost compared to interleaved emission.
//!
//! Keep [`chart_grid_stress`] alongside this one so future perf changes can
//! be measured against **both** workloads: a "moderate" baseline that
//! shouldn't regress and a "heavy" baseline that should reveal real wins.
//!
//! Run plain:
//! ```bash
//! cargo run --release --example chart_grid_stress_heavy
//! ```
//!
//! Run with the puffin profiling backend (then connect `puffin_viewer` to
//! `127.0.0.1:8585`):
//! ```bash
//! cargo run --release --example chart_grid_stress_heavy --features profile-with-puffin
//! ```
//!
//! Auto-exit + capture for scripted runs:
//! ```bash
//! cargo run --release --features profile-with-puffin --example chart_grid_stress_heavy \
//!     -- --duration 15 --save /tmp/heavy.puffin
//! ```
//!
//! Tune the load (defaults shown):
//! ```bash
//! cargo run --release --example chart_grid_stress_heavy -- \
//!     --charts 24 16 --no-blur --no-scroll
//! ```
//!
//! Over-budget capture mode (will not animate visibly, only meaningful for
//! comparing puffin captures before/after a perf change):
//! ```bash
//! cargo run --release --features profile-with-puffin --example chart_grid_stress_heavy \
//!     -- --charts 30 20 --duration 15 --save /tmp/over_budget.puffin
//! ```

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kui::interaction::ElementId;
use kui::layout::{Point, Rect, Size};
use kui::render::{BoundaryCaptureId, RenderContext};
use kui::state::Observable;
use kui::{
    App, CanvasView, Color, DashPattern, Reactive, ReactiveContext, Stroke, WindowInstancePolicy,
    WindowOpenRequest, WindowOptions,
};

// Defaults aim for "noticeably heavier than the light example, but still
// animating smoothly on modest hardware." 24 × 16 charts × ~80 primitives
// each ≈ 30 720 chart primitives per frame (≈ 8× the light example).
// Cranking past `--charts 30 20` pushes past ~48 k primitives where the
// M4 Pro starts to miss vsync on every frame; the OS then throttles
// redraws aggressively and the animation looks frozen even though the
// app is still rendering. Use that mode for capture-only comparisons.
const DEFAULT_COLS: usize = 24;
const DEFAULT_ROWS: usize = 16;
const CANDLES_PER_CHART: usize = 32;
const GRIDLINES_PER_CHART: usize = 16;
const BANNER_HEIGHT: f32 = 88.0;
const BANNER_TILES: usize = 20;
const BLUR_RADIUS: f32 = 6.0;
/// Stable id base for per-cell `RepaintBoundary` ids in `--boundaries`
/// / `--boundaries-cached` mode. Sits in a high range the framework's
/// sequential `ElementId` allocator is extremely unlikely to reach.
const BOUNDARY_ID_BASE: u64 = 1_000_000;
/// Tick quantum for `--boundaries-cached`. At ~60 fps with a quantum of
/// 30 ticks, the per-cell phase advances about twice per second, so
/// ~29 out of every 30 frames per cell are cache-hit replays — visible
/// motion plus a meaningful hit rate against the Phase 2 per-boundary
/// geometry cache. Matches the light example for cross-comparison.
const BOUNDARIES_QUANTUM_TICKS: u64 = 30;

/// Whether the chart grid wraps each cell in a `RepaintBoundary`, and if
/// so whether the animation phase is quantized so most consecutive frames
/// per cell hit the renderer's tessellation cache.
///
/// - `Off`: today's four-pipeline-pass emission with no boundaries
///   (baseline; tests pipeline-coalescing).
/// - `Snapshot`: every cell wrapped in a boundary, animation runs every
///   frame, `cache_hit = false` always. Exercises Phase 2's snapshot
///   path under the heavy primitive count.
/// - `Cached`: same wrapping with a slow-quantized phase + per-cell
///   `last_phase` Vec. Cells producing byte-identical primitives report
///   `cache_hit = true`, exercising the replay path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryMode {
    Off,
    Snapshot,
    Cached,
}

fn main() {
    let args = Args::parse_or_exit();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    match kui::profile::start_puffin_server() {
        Ok(()) => {
            eprintln!("chart_grid_stress_heavy: puffin_http listening on 127.0.0.1:8585");
            eprintln!(
                "  connect with `puffin_viewer --url 127.0.0.1:8585` to view live flame charts"
            );
        }
        Err(err) => eprintln!("Failed to start puffin_http server: {err}"),
    }

    #[cfg(feature = "profile-with-puffin")]
    let frame_view = args
        .save_path
        .as_ref()
        .map(|_| std::sync::Arc::new(puffin::GlobalFrameView::default()));
    #[cfg(feature = "profile-with-puffin")]
    if frame_view.is_some() {
        puffin::set_scopes_on(true);
    }

    if let Some(secs) = args.duration_secs {
        eprintln!("chart_grid_stress_heavy: will exit after {secs}s");

        #[cfg(feature = "profile-with-puffin")]
        let save = args.save_path.clone().zip(frame_view.clone());
        #[cfg(not(feature = "profile-with-puffin"))]
        let save: Option<()> = if args.save_path.is_some() {
            eprintln!(
                "chart_grid_stress_heavy: --save ignored without `profile-with-puffin` feature"
            );
            None
        } else {
            None
        };

        thread::spawn(move || {
            thread::sleep(Duration::from_secs(secs));
            #[cfg(feature = "profile-with-puffin")]
            if let Some((path, view)) = save {
                save_puffin_snapshot(&path, &view);
            }
            #[cfg(not(feature = "profile-with-puffin"))]
            let _ = save;
            eprintln!("chart_grid_stress_heavy: --duration {secs}s elapsed, exiting");
            std::process::exit(0);
        });
    } else if args.save_path.is_some() {
        eprintln!(
            "chart_grid_stress_heavy: --save requires --duration (no other shutdown trigger)"
        );
    }

    let tick = Observable::new(0u64);
    let tick_driver = tick.clone();
    thread::spawn(move || {
        let mut frame = 0u64;
        loop {
            thread::sleep(Duration::from_millis(16));
            frame = frame.wrapping_add(1);
            tick_driver.set(frame);
        }
    });

    let boundary_mode = args.boundary_mode();
    let scene = SceneConfig {
        cols: args.cols,
        rows: args.rows,
        scroll: !args.no_scroll,
        blur: !args.no_blur,
        boundaries: boundary_mode,
    };
    eprintln!(
        "chart_grid_stress_heavy: charts={}x{} scroll={} blur={} boundaries={:?}",
        scene.cols, scene.rows, scene.scroll, scene.blur, scene.boundaries
    );

    // Per-cell `cache_hit` lifecycle for `BoundaryMode::Cached`: this
    // example draws through a `CanvasView` closure, so we mint stable
    // boundary ids ourselves and detect cache_hit by comparing each
    // cell's current quantized phase against its last-rendered value.
    // NaN sentinel for the first-draw priming pass (NaN never equals
    // itself), so the first frame always reports `cache_hit = false`.
    let cell_last_phase: Arc<Mutex<Vec<CellCapture>>> = Arc::new(Mutex::new(
        (0..scene.cols * scene.rows)
            .map(|_| CellCapture::unseen())
            .collect(),
    ));

    App::new()
        .window_scene("chart-stress-heavy", WindowInstancePolicy::Singleton, {
            let tick = tick.clone();
            let cell_last_phase = cell_last_phase.clone();
            move |_session| {
                let tick = tick.clone();
                let cell_last_phase = cell_last_phase.clone();
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let current_tick = ctx.read(&tick);
                    // `Cached` mode advances the phase only every
                    // `BOUNDARIES_QUANTUM_TICKS` ticks so most consecutive
                    // frames per cell are byte-identical. `Snapshot` and
                    // `Off` modes both animate every frame at the standard
                    // cadence.
                    let phase = match boundary_mode {
                        BoundaryMode::Cached => {
                            (current_tick / BOUNDARIES_QUANTUM_TICKS) as f32 * 0.5
                        }
                        BoundaryMode::Off | BoundaryMode::Snapshot => {
                            (current_tick % 600) as f32 / 60.0
                        }
                    };
                    let cell_last_phase = cell_last_phase.clone();
                    CanvasView::new(move |canvas, size| {
                        draw_scene(canvas, size, phase, scene, &cell_last_phase);
                    })
                })
            }
        })
        .open_initial_window(WindowOpenRequest::new(
            "chart-stress-heavy",
            WindowOptions::new("Chart Grid Stress (Heavy)").size(1600, 1000),
        ))
        .run();
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SceneConfig {
    cols: usize,
    rows: usize,
    scroll: bool,
    blur: bool,
    boundaries: BoundaryMode,
}

fn draw_scene(
    ctx: &mut RenderContext,
    size: Size,
    phase: f32,
    scene: SceneConfig,
    cell_last_phase: &Arc<Mutex<Vec<CellCapture>>>,
) {
    let banner_visible = scene.scroll;
    let chart_area_height = if banner_visible {
        (size.height - BANNER_HEIGHT).max(1.0)
    } else {
        size.height
    };
    let chart_size = Size::new(size.width, chart_area_height);
    match scene.boundaries {
        BoundaryMode::Off => {
            draw_chart_grid(ctx, chart_size, phase, scene.cols, scene.rows);
        }
        BoundaryMode::Snapshot | BoundaryMode::Cached => {
            draw_chart_grid_with_boundaries(
                ctx,
                chart_size,
                phase,
                scene.cols,
                scene.rows,
                scene.boundaries,
                cell_last_phase,
            );
        }
    }

    if banner_visible {
        let banner_y = size.height - BANNER_HEIGHT;
        let banner_rect = Rect::from_xywh(0.0, banner_y, size.width, BANNER_HEIGHT);
        if scene.blur {
            ctx.with_blur(BLUR_RADIUS, |inner| {
                draw_scrolling_banner(inner, banner_rect, phase);
            });
        } else {
            draw_scrolling_banner(ctx, banner_rect, phase);
        }
    }
}

/// Layout of one chart cell — geometry constants computed once from the
/// grid position so the four pipeline-grouped passes share the same
/// inner-rect math without recomputing it.
#[derive(Clone, Copy)]
struct CellLayout {
    inner_x: f32,
    inner_y: f32,
    inner_w: f32,
    inner_h: f32,
    body_w_outer: f32,
    body_w: f32,
    phase: f32,
}

impl CellLayout {
    fn new(col: usize, row: usize, cell_w: f32, cell_h: f32, grid_phase: f32) -> Self {
        let pad = 4.0;
        let x = col as f32 * cell_w;
        let y = row as f32 * cell_h;
        let inner_x = x + pad;
        let inner_y = y + pad;
        let inner_w = (cell_w - 2.0 * pad).max(1.0);
        let inner_h = (cell_h - 2.0 * pad).max(1.0);
        let body_w_outer = inner_w / CANDLES_PER_CHART as f32;
        let body_w = body_w_outer * 0.6;
        Self {
            inner_x,
            inner_y,
            inner_w,
            inner_h,
            body_w_outer,
            body_w,
            phase: grid_phase,
        }
    }
}

/// Emit the chart grid as four pipeline-grouped passes so the renderer's
/// `DrawBatch` coalescer can collapse all 30 k+ primitives into a handful
/// of draw calls.
///
/// **Why four passes instead of per-cell:** the renderer batches adjacent
/// primitives only when they share a pipeline + scissor + contiguous
/// index range. The previous per-chart emission interleaved LineAA
/// (gridlines / wicks) with Unified (rect bodies) and PathAA (moving
/// avg), forcing one pipeline switch per primitive — 25 k draw calls
/// per frame on the heavy default, ~10 ms in
/// `CommandEncoder::finish`. By emitting all LineAA first, then
/// Unified, then PathAA, those switches collapse to ≤ 3 per frame.
///
/// Visual correctness across the four passes: each chart cell is at a
/// distinct screen position with no inter-cell overlap, so cross-cell
/// reordering is invisible. Within a cell the layer order matches the
/// old per-chart drawing — gridlines beneath wicks, wicks beneath
/// bodies, bodies beneath the moving-average polyline.
fn draw_chart_grid(ctx: &mut RenderContext, size: Size, phase: f32, cols: usize, rows: usize) {
    let cell_w = size.width / cols as f32;
    let cell_h = size.height / rows as f32;

    let grid_stroke = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
    let grid_dash = DashPattern::new(4.0, 4.0);
    let wick_stroke = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    let ma_stroke = Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5);

    // Pass 1 (LineAA, dashed): all gridlines for every cell.
    for row in 0..rows {
        for col in 0..cols {
            let cell_phase = phase + (row * cols + col) as f32 * 0.03;
            let cell = CellLayout::new(col, row, cell_w, cell_h, cell_phase);
            for i in 1..GRIDLINES_PER_CHART {
                let gy = cell.inner_y + cell.inner_h * (i as f32 / GRIDLINES_PER_CHART as f32);
                ctx.draw_dashed_line(
                    Point::new(cell.inner_x, gy),
                    Point::new(cell.inner_x + cell.inner_w, gy),
                    grid_stroke,
                    grid_dash,
                );
            }
        }
    }

    // Pass 2 (LineAA, solid): all candle wicks for every cell.
    for row in 0..rows {
        for col in 0..cols {
            let cell_phase = phase + (row * cols + col) as f32 * 0.03;
            let cell = CellLayout::new(col, row, cell_w, cell_h, cell_phase);
            for i in 0..CANDLES_PER_CHART {
                let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
                let t = cell.phase + i as f32 * 0.2;
                let mid = cell.inner_y + cell.inner_h * 0.5;
                let high = mid - cell.inner_h * 0.30 + t.sin() * cell.inner_h * 0.10;
                let low = mid + cell.inner_h * 0.30 + t.cos() * cell.inner_h * 0.10;
                ctx.draw_line(Point::new(cx, high), Point::new(cx, low), wick_stroke);
            }
        }
    }

    // Pass 3 (Unified): all candle body rects for every cell.
    for row in 0..rows {
        for col in 0..cols {
            let cell_phase = phase + (row * cols + col) as f32 * 0.03;
            let cell = CellLayout::new(col, row, cell_w, cell_h, cell_phase);
            for i in 0..CANDLES_PER_CHART {
                let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
                let t = cell.phase + i as f32 * 0.2;
                let mid = cell.inner_y + cell.inner_h * 0.5;
                let open = mid + (t * 1.5).cos() * cell.inner_h * 0.18;
                let close = mid + (t * 2.0).sin() * cell.inner_h * 0.18;
                let body_top = open.min(close);
                let body_bot = open.max(close);
                let body_color = if close < open {
                    Color::rgb(0xa6, 0xe3, 0xa1)
                } else {
                    Color::rgb(0xf3, 0x8b, 0xa8)
                };
                ctx.fill_rect(
                    Rect::from_xywh(
                        cx - cell.body_w * 0.5,
                        body_top,
                        cell.body_w,
                        (body_bot - body_top).max(1.0),
                    ),
                    body_color,
                );
            }
        }
    }

    // Pass 4 (PathAA): all moving-average polylines for every cell.
    for row in 0..rows {
        for col in 0..cols {
            let cell_phase = phase + (row * cols + col) as f32 * 0.03;
            let cell = CellLayout::new(col, row, cell_w, cell_h, cell_phase);
            let mut ma_points = Vec::with_capacity(CANDLES_PER_CHART);
            for i in 0..CANDLES_PER_CHART {
                let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
                let t = cell.phase + i as f32 * 0.2;
                let cy = cell.inner_y + cell.inner_h * 0.5 + (t * 1.5).sin() * cell.inner_h * 0.15;
                ma_points.push(Point::new(cx, cy));
            }
            ctx.draw_path(&ma_points, false, Some(ma_stroke));
        }
    }
}

/// What a boundary-wrapped cell was last drawn with.
///
/// `phase` decides `cache_hit`: a cell drawn again with the phase it was
/// last drawn with emits the same primitives. `capture_id` names that
/// drawing for the renderer ([`BoundaryCaptureId`]): a new id each time the
/// cell's primitives change, the same id for as long as they repeat.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CellCapture {
    phase: f32,
    capture_id: BoundaryCaptureId,
}

impl CellCapture {
    /// A cell that has not been drawn: NaN never compares equal, so its
    /// first draw is a cache miss and takes its own capture id.
    fn unseen() -> Self {
        Self {
            phase: f32::NAN,
            capture_id: BoundaryCaptureId::next(),
        }
    }

    /// Record a draw at `phase`. Returns whether it repeats the last draw
    /// (`cache_hit`) and the id of the capture it shows.
    fn draw(&mut self, phase: f32) -> (bool, BoundaryCaptureId) {
        let cache_hit = self.phase == phase;
        if !cache_hit {
            *self = Self {
                phase,
                capture_id: BoundaryCaptureId::next(),
            };
        }
        (cache_hit, self.capture_id)
    }
}

/// Boundary-wrapped chart grid for Phase 2 cache verification at the
/// heavy primitive count.
///
/// Trades the four-pipeline-pass emission (`draw_chart_grid` above) for
/// per-cell emission so each cell's primitives can be wrapped in
/// `ctx.with_repaint_boundary(...)`. The renderer's per-boundary
/// geometry cache then either:
///
/// - `Cached` mode: replays the cell's tessellated vertices/indices
///   when `cache_hit = true` (phase quantum unchanged since last frame).
/// - `Snapshot` mode: re-tessellates and re-snapshots every frame
///   (`cache_hit = false` always), exercising the snapshot path under
///   load.
///
/// The four-pipeline-pass coalescing trick is **incompatible** with
/// per-boundary caching — boundaries need contiguous primitive runs
/// per cell, not interleaved across the entire grid. That's fine:
/// boundary mode's win comes from cache replay (no tessellation),
/// not from pipeline coalescing. The renderer's `DrawBatch` coalescer
/// still collapses adjacent same-pipeline draws produced by replay,
/// so a cached-mode run with 100% hit rate ends up with a small
/// number of draws per pipeline regardless of cell ordering.
fn draw_chart_grid_with_boundaries(
    ctx: &mut RenderContext,
    size: Size,
    phase: f32,
    cols: usize,
    rows: usize,
    mode: BoundaryMode,
    cell_last_phase: &Arc<Mutex<Vec<CellCapture>>>,
) {
    debug_assert!(matches!(
        mode,
        BoundaryMode::Snapshot | BoundaryMode::Cached
    ));
    let cell_w = size.width / cols as f32;
    let cell_h = size.height / rows as f32;
    let grid_stroke = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
    let grid_dash = DashPattern::new(4.0, 4.0);
    let wick_stroke = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    let ma_stroke = Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5);

    let mut last_phase = cell_last_phase
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    // Resize on first call or when --charts changes the grid size.
    let needed = cols * rows;
    if last_phase.len() != needed {
        last_phase.clear();
        last_phase.resize_with(needed, CellCapture::unseen);
    }

    for row in 0..rows {
        for col in 0..cols {
            let cell_index = row * cols + col;
            let cell_phase = phase + cell_index as f32 * 0.03;
            let cell = CellLayout::new(col, row, cell_w, cell_h, cell_phase);

            let (cache_hit, capture_id) = match mode {
                // Exact-equality compare is intentional: the renderer
                // demands byte-identical primitives between snapshot
                // and replay, and any phase drift would change the
                // tessellated output.
                BoundaryMode::Cached => last_phase[cell_index].draw(cell_phase),
                // Every frame is its own capture.
                BoundaryMode::Snapshot => (false, BoundaryCaptureId::next()),
                BoundaryMode::Off => unreachable!(),
            };

            let boundary_id = ElementId::from_raw(BOUNDARY_ID_BASE + cell_index as u64);
            ctx.with_repaint_boundary(boundary_id, capture_id, cache_hit, |inner| {
                draw_one_cell(inner, cell, grid_stroke, grid_dash, wick_stroke, ma_stroke);
            });
        }
    }
}

/// One cell's full content (gridlines, wicks, bodies, moving average)
/// in natural top-to-bottom order. Used only by the boundary-wrapped
/// path; the baseline four-pipeline-pass path keeps its inlined emission
/// for the pipeline-coalescing optimization the file-level comment calls out.
fn draw_one_cell(
    ctx: &mut RenderContext,
    cell: CellLayout,
    grid_stroke: Stroke,
    grid_dash: DashPattern,
    wick_stroke: Stroke,
    ma_stroke: Stroke,
) {
    for i in 1..GRIDLINES_PER_CHART {
        let gy = cell.inner_y + cell.inner_h * (i as f32 / GRIDLINES_PER_CHART as f32);
        ctx.draw_dashed_line(
            Point::new(cell.inner_x, gy),
            Point::new(cell.inner_x + cell.inner_w, gy),
            grid_stroke,
            grid_dash,
        );
    }
    for i in 0..CANDLES_PER_CHART {
        let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
        let t = cell.phase + i as f32 * 0.2;
        let mid = cell.inner_y + cell.inner_h * 0.5;
        let high = mid - cell.inner_h * 0.30 + t.sin() * cell.inner_h * 0.10;
        let low = mid + cell.inner_h * 0.30 + t.cos() * cell.inner_h * 0.10;
        ctx.draw_line(Point::new(cx, high), Point::new(cx, low), wick_stroke);
    }
    for i in 0..CANDLES_PER_CHART {
        let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
        let t = cell.phase + i as f32 * 0.2;
        let mid = cell.inner_y + cell.inner_h * 0.5;
        let open = mid + (t * 1.5).cos() * cell.inner_h * 0.18;
        let close = mid + (t * 2.0).sin() * cell.inner_h * 0.18;
        let body_top = open.min(close);
        let body_bot = open.max(close);
        let body_color = if close < open {
            Color::rgb(0xa6, 0xe3, 0xa1)
        } else {
            Color::rgb(0xf3, 0x8b, 0xa8)
        };
        ctx.fill_rect(
            Rect::from_xywh(
                cx - cell.body_w * 0.5,
                body_top,
                cell.body_w,
                (body_bot - body_top).max(1.0),
            ),
            body_color,
        );
    }
    let mut ma_points = Vec::with_capacity(CANDLES_PER_CHART);
    for i in 0..CANDLES_PER_CHART {
        let cx = cell.inner_x + (i as f32 + 0.5) * cell.body_w_outer;
        let t = cell.phase + i as f32 * 0.2;
        let cy = cell.inner_y + cell.inner_h * 0.5 + (t * 1.5).sin() * cell.inner_h * 0.15;
        ma_points.push(Point::new(cx, cy));
    }
    ctx.draw_path(&ma_points, false, Some(ma_stroke));
}

/// Translates the banner content by a non-integer pixel offset every frame.
/// The damage tracker's content-hash cache catches no-op rebuilds, but a
/// fresh translation forces a full diff + repaint of the banner region every
/// frame — defeating the cache and putting `unified::tessellate_primitives`
/// under continuous load for this region as well as the grid.
fn draw_scrolling_banner(ctx: &mut RenderContext, rect: Rect, phase: f32) {
    // Background pill.
    ctx.fill_rect(rect, Color::rgba(30, 30, 46, 220));

    // Sub-pixel offset that wraps around the banner width, so every frame
    // moves every tile by a few pixels — no two frames render the same
    // primitive at the same location.
    let speed_px_per_unit_phase = 80.0;
    let scroll = (phase * speed_px_per_unit_phase).rem_euclid(rect.width());

    let tile_w = rect.width() / BANNER_TILES as f32;
    let pad_y = 12.0;
    for i in 0..=BANNER_TILES {
        let base_x = i as f32 * tile_w - scroll;
        // Each tile draws four small primitives: a chip rect, a stroked
        // separator, and two dashed marker lines.
        let chip_x = rect.left() + base_x + 8.0;
        let chip_y = rect.top() + pad_y;
        let chip_w = tile_w - 16.0;
        let chip_h = rect.height() - 2.0 * pad_y;
        if chip_w < 1.0 {
            continue;
        }
        let chip_color = palette_tile(i);
        ctx.fill_rect(Rect::from_xywh(chip_x, chip_y, chip_w, chip_h), chip_color);

        let sep_stroke = Stroke::new(Color::rgba(255, 255, 255, 64), 1.0);
        ctx.draw_line(
            Point::new(chip_x + chip_w, chip_y),
            Point::new(chip_x + chip_w, chip_y + chip_h),
            sep_stroke,
        );

        let marker_stroke = Stroke::new(Color::rgba(255, 255, 255, 96), 1.0);
        let marker_dash = DashPattern::new(3.0, 3.0);
        ctx.draw_dashed_line(
            Point::new(chip_x + 6.0, chip_y + chip_h * 0.33),
            Point::new(chip_x + chip_w - 6.0, chip_y + chip_h * 0.33),
            marker_stroke,
            marker_dash,
        );
        ctx.draw_dashed_line(
            Point::new(chip_x + 6.0, chip_y + chip_h * 0.66),
            Point::new(chip_x + chip_w - 6.0, chip_y + chip_h * 0.66),
            marker_stroke,
            marker_dash,
        );
    }
}

fn palette_tile(i: usize) -> Color {
    const PALETTE: &[Color] = &[
        Color::rgba(245, 194, 231, 230), // pink
        Color::rgba(203, 166, 247, 230), // mauve
        Color::rgba(137, 180, 250, 230), // blue
        Color::rgba(166, 227, 161, 230), // green
        Color::rgba(249, 226, 175, 230), // yellow
        Color::rgba(250, 179, 135, 230), // peach
    ];
    PALETTE[i % PALETTE.len()]
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Args {
    duration_secs: Option<u64>,
    save_path: Option<std::path::PathBuf>,
    cols: usize,
    rows: usize,
    no_scroll: bool,
    no_blur: bool,
    /// `--boundaries`: wrap each cell in a `RepaintBoundary`, animation
    /// runs every frame so every cell is a fresh tessellation (cache
    /// miss). Exercises Phase 2's snapshot path under heavy load.
    boundaries: bool,
    /// `--boundaries-cached`: same wrapping with a slow-quantized phase
    /// so ~29/30 frames per cell are cache-hit replays. Exercises
    /// Phase 2's replay path under heavy load. Mutually exclusive with
    /// `--boundaries` (last flag wins; resolved via `boundary_mode`).
    boundaries_cached: bool,
}

impl Args {
    /// Resolve the chosen boundary mode. `--boundaries-cached` wins over
    /// `--boundaries` when both are set (cached is the stricter mode).
    fn boundary_mode(&self) -> BoundaryMode {
        if self.boundaries_cached {
            BoundaryMode::Cached
        } else if self.boundaries {
            BoundaryMode::Snapshot
        } else {
            BoundaryMode::Off
        }
    }
}

impl Default for Args {
    fn default() -> Self {
        Self {
            duration_secs: None,
            save_path: None,
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
            no_scroll: false,
            no_blur: false,
            boundaries: false,
            boundaries_cached: false,
        }
    }
}

impl Args {
    fn parse_or_exit() -> Self {
        match Self::try_parse(std::env::args().skip(1)) {
            Ok(args) => args,
            Err(msg) => {
                eprintln!("{msg}");
                eprintln!();
                print_usage();
                std::process::exit(if msg.starts_with("usage:") { 0 } else { 2 });
            }
        }
    }

    fn try_parse<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let mut out = Self::default();
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if let Some(val) = arg.strip_prefix("--duration=") {
                out.duration_secs = Some(parse_u64(val, "--duration")?);
            } else if arg == "--duration" {
                let val = iter
                    .next()
                    .ok_or_else(|| "--duration requires a SECONDS value".to_string())?;
                out.duration_secs = Some(parse_u64(&val, "--duration")?);
            } else if let Some(val) = arg.strip_prefix("--save=") {
                out.save_path = Some(std::path::PathBuf::from(val));
            } else if arg == "--save" {
                let val = iter
                    .next()
                    .ok_or_else(|| "--save requires a PATH value".to_string())?;
                out.save_path = Some(std::path::PathBuf::from(val));
            } else if arg == "--charts" {
                let cols = iter
                    .next()
                    .ok_or_else(|| "--charts requires COLS and ROWS values".to_string())?;
                let rows = iter
                    .next()
                    .ok_or_else(|| "--charts requires COLS and ROWS values".to_string())?;
                out.cols = parse_usize(&cols, "--charts COLS")?;
                out.rows = parse_usize(&rows, "--charts ROWS")?;
                if out.cols == 0 || out.rows == 0 {
                    return Err("--charts COLS and ROWS must both be > 0".to_string());
                }
            } else if arg == "--no-scroll" {
                out.no_scroll = true;
            } else if arg == "--no-blur" {
                out.no_blur = true;
            } else if arg == "--boundaries" {
                out.boundaries = true;
            } else if arg == "--boundaries-cached" {
                out.boundaries_cached = true;
            } else if arg == "--help" || arg == "-h" {
                return Err("usage: chart_grid_stress_heavy [options]".to_string());
            } else {
                return Err(format!("unknown argument: {arg}"));
            }
        }
        Ok(out)
    }
}

fn print_usage() {
    eprintln!(
        "usage: chart_grid_stress_heavy [--duration SECONDS] [--save PATH.puffin] \\
                                [--charts COLS ROWS] [--no-scroll] [--no-blur] \\
                                [--boundaries | --boundaries-cached]"
    );
    eprintln!();
    eprintln!("Options:");
    eprintln!("  --duration SECONDS   Auto-exit after the given wall-clock seconds.");
    eprintln!("  --save PATH          Write a puffin snapshot to PATH before exit.");
    eprintln!("                       Requires `profile-with-puffin`; pair with --duration.");
    eprintln!(
        "  --charts COLS ROWS   Override the chart grid size (default {DEFAULT_COLS} x {DEFAULT_ROWS})."
    );
    eprintln!("  --no-scroll          Disable the animated scrolling banner.");
    eprintln!("  --no-blur            Skip wrapping the banner in a Gaussian blur group.");
    eprintln!("  --boundaries         Wrap every cell in a RepaintBoundary, continuous");
    eprintln!("                       animation (cache miss every frame). Stresses Phase 2's");
    eprintln!("                       snapshot path under the heavy primitive count.");
    eprintln!("  --boundaries-cached  Same wrapping with a slow-quantized phase so ~29/30");
    eprintln!("                       frames per cell are cache-hit replays. Validates the");
    eprintln!("                       Phase 2 cache replay path. Wins over --boundaries when");
    eprintln!("                       both are set.");
    eprintln!("  -h, --help           Print this help text.");
}

fn parse_u64(s: &str, flag: &str) -> Result<u64, String> {
    s.parse::<u64>()
        .map_err(|_| format!("{flag} value must be a non-negative integer, got `{s}`"))
}

fn parse_usize(s: &str, flag: &str) -> Result<usize, String> {
    s.parse::<usize>()
        .map_err(|_| format!("{flag} value must be a non-negative integer, got `{s}`"))
}

#[cfg(feature = "profile-with-puffin")]
fn save_puffin_snapshot(path: &std::path::Path, view: &puffin::GlobalFrameView) {
    use std::io::BufWriter;
    let file = match std::fs::File::create(path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!(
                "chart_grid_stress_heavy: failed to create {}: {err}",
                path.display()
            );
            return;
        }
    };
    let mut writer = BufWriter::new(file);
    let guard = view.lock();
    match guard.write(&mut writer) {
        Ok(()) => eprintln!(
            "chart_grid_stress_heavy: wrote puffin snapshot to {}",
            path.display()
        ),
        Err(err) => eprintln!(
            "chart_grid_stress_heavy: write to {} failed: {err}",
            path.display()
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_defaults_match_constants() {
        let args = Args::try_parse(std::iter::empty()).unwrap();
        assert_eq!(args.cols, DEFAULT_COLS);
        assert_eq!(args.rows, DEFAULT_ROWS);
        assert!(!args.no_scroll);
        assert!(!args.no_blur);
        assert!(!args.boundaries);
        assert!(!args.boundaries_cached);
        assert_eq!(args.duration_secs, None);
        assert_eq!(args.save_path, None);
        assert_eq!(args.boundary_mode(), BoundaryMode::Off);
    }

    #[test]
    fn args_parses_boundaries_flag() {
        let args = Args::try_parse(["--boundaries".to_string()]).unwrap();
        assert!(args.boundaries);
        assert!(!args.boundaries_cached);
        assert_eq!(args.boundary_mode(), BoundaryMode::Snapshot);
    }

    #[test]
    fn args_parses_boundaries_cached_flag() {
        let args = Args::try_parse(["--boundaries-cached".to_string()]).unwrap();
        assert!(!args.boundaries);
        assert!(args.boundaries_cached);
        assert_eq!(args.boundary_mode(), BoundaryMode::Cached);
    }

    #[test]
    fn args_boundaries_cached_wins_when_both_set() {
        // The cached mode is the stricter validation (requires
        // byte-identical primitives across frames). When both flags are
        // present we resolve to cached so the user can stack flags
        // without surprise.
        let args = Args::try_parse([
            "--boundaries".to_string(),
            "--boundaries-cached".to_string(),
        ])
        .unwrap();
        assert!(args.boundaries);
        assert!(args.boundaries_cached);
        assert_eq!(args.boundary_mode(), BoundaryMode::Cached);
    }

    #[test]
    fn args_parses_charts_override() {
        let args =
            Args::try_parse(["--charts".to_string(), "4".to_string(), "3".to_string()]).unwrap();
        assert_eq!(args.cols, 4);
        assert_eq!(args.rows, 3);
    }

    #[test]
    fn args_rejects_zero_dimensions() {
        let err = Args::try_parse(["--charts".to_string(), "0".to_string(), "3".to_string()])
            .unwrap_err();
        assert!(err.contains("> 0"));
    }

    #[test]
    fn args_parses_disable_flags() {
        let args = Args::try_parse(["--no-blur".to_string(), "--no-scroll".to_string()]).unwrap();
        assert!(args.no_blur);
        assert!(args.no_scroll);
    }

    #[test]
    fn args_rejects_missing_charts_value() {
        let err = Args::try_parse(["--charts".to_string(), "4".to_string()]).unwrap_err();
        assert!(err.contains("requires"));
    }

    #[test]
    fn args_rejects_unknown_flag() {
        let err = Args::try_parse(["--bogus".to_string()]).unwrap_err();
        assert!(err.contains("unknown argument"));
    }

    /// Asserts the baseline primitive count: with default chart density the
    /// example should emit at least 30 000 chart primitives so the renderer
    /// sees a real workload (~8× the light example). Tightening or
    /// loosening this number is a deliberate change to the perf baseline.
    #[test]
    fn default_scene_emits_at_least_30k_chart_primitives() {
        let mut ctx = RenderContext::new();
        // Match the grid drawing only — without the banner — so the test
        // doesn't depend on banner internals.
        draw_chart_grid(
            &mut ctx,
            Size::new(1600.0, 904.0),
            0.0,
            DEFAULT_COLS,
            DEFAULT_ROWS,
        );
        let count = ctx.primitives().len();
        assert!(
            count >= 30_000,
            "expected ≥30k primitives from default chart grid, got {count}"
        );
    }

    #[test]
    fn banner_emits_primitives_when_enabled() {
        let mut ctx = RenderContext::new();
        let scene = SceneConfig {
            cols: 2,
            rows: 2,
            scroll: true,
            blur: false,
            boundaries: BoundaryMode::Off,
        };
        let last_phase = Arc::new(Mutex::new(Vec::new()));
        draw_scene(&mut ctx, Size::new(800.0, 600.0), 0.5, scene, &last_phase);
        let with_banner = ctx.primitives().len();

        let mut ctx_no_banner = RenderContext::new();
        let scene_no_banner = SceneConfig {
            scroll: false,
            ..scene
        };
        draw_scene(
            &mut ctx_no_banner,
            Size::new(800.0, 600.0),
            0.5,
            scene_no_banner,
            &last_phase,
        );
        let without_banner = ctx_no_banner.primitives().len();

        assert!(
            with_banner > without_banner,
            "scrolling banner should emit additional primitives \
             (with={with_banner}, without={without_banner})"
        );
    }

    #[test]
    fn boundary_mode_grid_emits_per_cell_primitives() {
        // Boundary modes use the per-cell drawing path. Verify that
        // a 2x2 grid produces non-zero primitives matching the
        // per-cell math (4 cells × ~80 primitives each).
        let mut ctx = RenderContext::new();
        let last_phase = Arc::new(Mutex::new(Vec::new()));
        draw_chart_grid_with_boundaries(
            &mut ctx,
            Size::new(800.0, 600.0),
            0.0,
            2,
            2,
            BoundaryMode::Snapshot,
            &last_phase,
        );
        // Each cell wraps its drawing in `with_repaint_boundary`,
        // which records a slice but emits primitives at the top
        // level (boundaries don't nest into a group primitive when
        // recorded at root depth). Total primitive count per cell:
        // (GRIDLINES_PER_CHART - 1) dashed lines + CANDLES_PER_CHART
        // wicks + CANDLES_PER_CHART rects + 1 polyline.
        let per_cell = (GRIDLINES_PER_CHART - 1) + CANDLES_PER_CHART + CANDLES_PER_CHART + 1;
        let expected = per_cell * 2 * 2;
        assert_eq!(ctx.primitives().len(), expected);
        // The last_phase Vec is sized to the grid.
        assert_eq!(last_phase.lock().unwrap().len(), 4);
    }

    #[test]
    fn boundary_mode_cached_records_phase_per_cell() {
        // First draw seeds last_phase with the per-cell values; a
        // second draw at the same input phase produces the same
        // per-cell phases and so the recorded last_phase values do
        // not change. Confirms the cache_hit comparison key is
        // stable across frames with stable input.
        let mut ctx = RenderContext::new();
        let last_phase = Arc::new(Mutex::new(Vec::new()));
        let phase = 0.5;
        draw_chart_grid_with_boundaries(
            &mut ctx,
            Size::new(800.0, 600.0),
            phase,
            2,
            2,
            BoundaryMode::Cached,
            &last_phase,
        );
        let first = last_phase.lock().unwrap().clone();
        assert_eq!(first.len(), 4);
        // All four cells received finite phases (NaN sentinel
        // overwritten on first draw).
        assert!(first.iter().all(|cell| cell.phase.is_finite()));

        let mut ctx2 = RenderContext::new();
        draw_chart_grid_with_boundaries(
            &mut ctx2,
            Size::new(800.0, 600.0),
            phase,
            2,
            2,
            BoundaryMode::Cached,
            &last_phase,
        );
        let second = last_phase.lock().unwrap().clone();
        assert_eq!(first, second);
    }

    #[test]
    fn blur_wrap_consolidates_banner_into_group_primitive() {
        // With blur enabled, the banner primitives are drained into a single
        // blur-group primitive at the top level. Without blur they remain as
        // siblings. The top-level primitive count for the banner is therefore
        // smaller (a single group) when blur is on.
        let mut blurred = RenderContext::new();
        let mut unblurred = RenderContext::new();
        let banner_rect = Rect::from_xywh(0.0, 0.0, 800.0, BANNER_HEIGHT);
        blurred.with_blur(BLUR_RADIUS, |inner| {
            draw_scrolling_banner(inner, banner_rect, 0.0);
        });
        draw_scrolling_banner(&mut unblurred, banner_rect, 0.0);

        assert_eq!(
            blurred.primitives().len(),
            1,
            "with_blur should consolidate banner into a single group primitive"
        );
        assert!(
            unblurred.primitives().len() > 1,
            "raw banner should emit many sibling primitives"
        );
    }
}
