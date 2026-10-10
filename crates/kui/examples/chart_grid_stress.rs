//! Profiling stress fixture: a 12×8 grid of fake candlestick charts.
//!
//! Exercises the path AA + line AA + dashed-line tessellation hot paths at a
//! realistic primitive count for a dense dashboard or client app. A background
//! thread bumps an `Observable<u64>` tick at ~60 fps so the view tree
//! re-renders every frame, keeping `unified::tessellate_primitives` continuously
//! busy in the Puffin CPU flame chart.
//!
//! Run plain:
//! ```bash
//! cargo run --release --example chart_grid_stress
//! ```
//!
//! Run with the puffin profiling backend (then connect `puffin_viewer` to
//! `127.0.0.1:8585`):
//! ```bash
//! cargo run --release --example chart_grid_stress --features profile-with-puffin
//! ```
//!
//! Auto-exit after N seconds (handy for scripted capture runs):
//! ```bash
//! cargo run --release --example chart_grid_stress -- --duration 30
//! ```
//!
//! Auto-save a `.puffin` snapshot before exiting (requires the puffin backend):
//! ```bash
//! cargo run --release --features profile-with-puffin --example chart_grid_stress \
//!     -- --duration 15 --save /tmp/capture.puffin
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

const COLS: usize = 12;
const ROWS: usize = 8;
const CANDLES_PER_CHART: usize = 16;
const GRIDLINES_PER_CHART: usize = 8;

fn main() {
    let args = Args::parse_or_exit();
    init_tracing_and_profiler();

    // Optional in-process puffin frame sink. With the feature on, attach a
    // `GlobalFrameView` so every frame is captured into a process-wide ring
    // buffer; on --save we write the buffer out to disk before exit.
    #[cfg(feature = "profile-with-puffin")]
    let frame_view = args
        .save_path
        .as_ref()
        .map(|_| std::sync::Arc::new(puffin::GlobalFrameView::default()));
    #[cfg(feature = "profile-with-puffin")]
    if frame_view.is_some() {
        // The sink only records frames when scopes are enabled.
        puffin::set_scopes_on(true);
    }
    #[cfg(not(feature = "profile-with-puffin"))]
    let frame_view = ();

    launch_stress_app(args, frame_view);
}

fn init_tracing_and_profiler() {
    // Surface tracing output (`kui::frame_timing` slow-frame logs, the
    // puffin server's "listening on" announcement, etc.). Honors `RUST_LOG`
    // when set; otherwise defaults to info-level for kui targets so the
    // server-up message is visible.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // Optional: start the puffin_http server so an external `puffin_viewer`
    // can attach. No-op without the `profile-with-puffin` feature.
    match kui::profile::start_puffin_server() {
        Ok(()) => {
            eprintln!("chart_grid_stress: puffin_http listening on 127.0.0.1:8585");
            eprintln!(
                "  connect with `puffin_viewer --url 127.0.0.1:8585` to view live flame charts"
            );
        }
        Err(err) => eprintln!("Failed to start puffin_http server: {err}"),
    }
}

fn launch_stress_app(
    args: Args,
    #[cfg(feature = "profile-with-puffin")] frame_view: Option<Arc<puffin::GlobalFrameView>>,
    #[cfg(not(feature = "profile-with-puffin"))] _frame_view: (),
) {
    // Optional bench-mode sampler — polls FrameMetrics every ~16ms,
    // writes a minimal summary JSON at end-of-run. Pairs with
    // `--duration`. See the doc comment on `Args::bench_mode` for the
    // full-percentile alternative via kui-perf-harness.
    if args.bench_mode {
        let bench_duration = args.duration_secs.unwrap_or(10);
        let json_out = args.json_out.clone();
        thread::spawn(move || {
            let mut samples: Vec<(u64, u64, u64)> =
                Vec::with_capacity(bench_duration as usize * 70);
            // Warm-up: skip the first 500ms so winit boot + first frame
            // don't dominate the wall-time aggregate.
            thread::sleep(Duration::from_millis(500));
            let start = std::time::Instant::now();
            let mut last_render_total = 0u64;
            while start.elapsed() < Duration::from_secs(bench_duration) {
                let m = kui::metrics::collect_metrics();
                let render_total = m.render_primitive_count + m.render_vertex_count;
                if render_total != last_render_total {
                    last_render_total = render_total;
                    samples.push((
                        u64::try_from(m.render_time.as_nanos()).unwrap_or(u64::MAX),
                        m.render_primitive_count,
                        m.render_vertex_count,
                    ));
                }
                thread::sleep(Duration::from_millis(1));
            }
            write_bench_summary(json_out.as_deref(), &samples, bench_duration);
            eprintln!("chart_grid_stress: --bench-mode complete, exiting");
            std::process::exit(0);
        });
    }

    // Optional auto-exit timer for scripted capture runs.
    if let Some(secs) = args.duration_secs {
        eprintln!("chart_grid_stress: will exit after {secs}s");

        #[cfg(feature = "profile-with-puffin")]
        let save = args.save_path.clone().zip(frame_view.clone());
        #[cfg(not(feature = "profile-with-puffin"))]
        let save: Option<()> = if args.save_path.is_some() {
            eprintln!(
                "chart_grid_stress: --save ignored without the `profile-with-puffin` feature"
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
            eprintln!("chart_grid_stress: --duration {secs}s elapsed, exiting");
            std::process::exit(0);
        });
    } else if args.save_path.is_some() {
        eprintln!(
            "chart_grid_stress: --save requires --duration (no other shutdown trigger wired)"
        );
    }

    let tick = Observable::new(0u64);
    let tick_driver = tick.clone();
    thread::spawn(move || {
        let mut frame = 0u64;
        loop {
            // 16 ms ≈ 60 fps. The render loop is gated by vsync anyway so this
            // just guarantees an upper bound on tick frequency; the wall-clock
            // cadence the renderer actually observes is whatever the display
            // reports.
            thread::sleep(Duration::from_millis(16));
            frame = frame.wrapping_add(1);
            tick_driver.set(frame);
        }
    });

    let boundaries_mode = args.boundaries;
    // Per-cell cache_hit lifecycle: the framework's `RepaintBoundary`
    // composite normally derives `cache_hit` from a child's
    // dirty-bit invariants. This example bypasses View composition by
    // drawing directly through a `CanvasView` closure, so we mint
    // stable boundary ids ourselves and detect cache_hit by comparing
    // each cell's current quantized phase against its last-rendered
    // value. A change in the quantum → cache_miss (re-snapshot);
    // unchanged → cache_hit (replay).
    //
    // Sentinel `f32::NAN` for the first-draw priming pass; NaN never
    // equals itself so the first frame always reports cache_hit = false.
    let cell_last_phase: Arc<Mutex<Vec<CellCapture>>> = Arc::new(Mutex::new(
        (0..ROWS * COLS).map(|_| CellCapture::unseen()).collect(),
    ));

    App::new()
        .window_scene("chart-stress", WindowInstancePolicy::Singleton, {
            let tick = tick.clone();
            let cell_last_phase = cell_last_phase.clone();
            move |_session| {
                let tick = tick.clone();
                let cell_last_phase = cell_last_phase.clone();
                Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                    let current_tick = ctx.read(&tick);
                    // When `--boundaries` is set the scene still animates,
                    // but at a coarser quantum so each cell's primitives
                    // remain byte-identical across most consecutive frames.
                    let phase = if boundaries_mode {
                        const BOUNDARIES_QUANTUM_TICKS: u64 = 30;
                        (current_tick / BOUNDARIES_QUANTUM_TICKS) as f32 * 0.5
                    } else {
                        (current_tick % 600) as f32 / 60.0
                    };
                    let cell_last_phase = cell_last_phase.clone();
                    CanvasView::new(move |canvas, size| {
                        if boundaries_mode {
                            draw_chart_grid_with_boundaries(canvas, size, phase, &cell_last_phase);
                        } else {
                            draw_chart_grid(canvas, size, phase);
                        }
                    })
                })
            }
        })
        .open_initial_window(WindowOpenRequest::new(
            "chart-stress",
            WindowOptions::new("Chart Grid Stress").size(1200, 800),
        ))
        .run();
}

fn draw_chart_grid(ctx: &mut RenderContext, size: Size, phase: f32) {
    let cell_w = size.width / COLS as f32;
    let cell_h = size.height / ROWS as f32;
    for row in 0..ROWS {
        for col in 0..COLS {
            let x = col as f32 * cell_w;
            let y = row as f32 * cell_h;
            let chart_phase = phase + (row * COLS + col) as f32 * 0.05;
            draw_one_chart(ctx, x, y, cell_w, cell_h, chart_phase);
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

/// Boundary-wrapped variant for Phase 2 cache verification.
///
/// Each cell is wrapped in [`RenderContext::with_repaint_boundary`] with
/// a stable element id derived from `row * COLS + col`. A cell's
/// `cache_hit` flag is derived by comparing this frame's `chart_phase`
/// against the last value the cell was drawn with: unchanged → replay
/// from the renderer's cache; changed → fresh tessellation + snapshot
/// refresh. The caller is responsible for keeping the input `phase`
/// quantized so most consecutive frames yield the same per-cell value
/// (otherwise the cache would only ever miss and snapshot churn would
/// dominate).
fn draw_chart_grid_with_boundaries(
    ctx: &mut RenderContext,
    size: Size,
    phase: f32,
    last_phase: &Arc<Mutex<Vec<CellCapture>>>,
) {
    let cell_w = size.width / COLS as f32;
    let cell_h = size.height / ROWS as f32;
    // Boundary ids are minted into a high range that the framework's
    // sequential ElementId allocator is extremely unlikely to reach in
    // the lifetime of this example.
    const BOUNDARY_ID_BASE: u64 = 1_000_000;
    let mut last_phase = last_phase.lock().unwrap_or_else(|err| err.into_inner());
    for row in 0..ROWS {
        for col in 0..COLS {
            let cell_index = row * COLS + col;
            let x = col as f32 * cell_w;
            let y = row as f32 * cell_h;
            let chart_phase = phase + cell_index as f32 * 0.05;
            // NaN sentinel on first draw → cache_hit = false (NaN
            // never compares equal). Exact-equality compare is
            // intentional: the renderer demands byte-identical
            // primitives between snapshot and replay, and any phase
            // drift would change the tessellated output.
            let (cache_hit, capture_id) = last_phase[cell_index].draw(chart_phase);
            let boundary_id = ElementId::from_raw(BOUNDARY_ID_BASE + cell_index as u64);
            ctx.with_repaint_boundary(boundary_id, capture_id, cache_hit, |inner| {
                draw_one_chart(inner, x, y, cell_w, cell_h, chart_phase);
            });
        }
    }
}

#[allow(clippy::many_single_char_names)]
fn draw_one_chart(ctx: &mut RenderContext, x: f32, y: f32, w: f32, h: f32, phase: f32) {
    // Inner padding so adjacent charts have visual breathing room.
    let pad = 6.0;
    let inner_x = x + pad;
    let inner_y = y + pad;
    let inner_w = (w - 2.0 * pad).max(1.0);
    let inner_h = (h - 2.0 * pad).max(1.0);

    let grid_stroke = Stroke::new(Color::rgba(255, 255, 255, 24), 1.0);
    let grid_dash = DashPattern::new(4.0, 4.0);
    // 7 horizontal dashed gridlines per chart × 96 charts = 672 dashed lines/frame.
    for i in 1..GRIDLINES_PER_CHART {
        let gy = inner_y + inner_h * (i as f32 / GRIDLINES_PER_CHART as f32);
        ctx.draw_dashed_line(
            Point::new(inner_x, gy),
            Point::new(inner_x + inner_w, gy),
            grid_stroke,
            grid_dash,
        );
    }

    let wick_stroke = Stroke::new(Color::rgb(0xb4, 0xbe, 0xfe), 1.0);
    let body_w_outer = inner_w / CANDLES_PER_CHART as f32;
    let body_w = body_w_outer * 0.6;
    // 16 candle wicks + 16 filled rect bodies per chart × 96 charts =
    // 1536 LineAA primitives + 1536 unified-pipeline rect primitives per frame.
    for i in 0..CANDLES_PER_CHART {
        let cx = inner_x + (i as f32 + 0.5) * body_w_outer;
        let t = phase + i as f32 * 0.3;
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

    // 1 stroked polyline ("moving average") per chart × 96 = 96 PathAA primitives
    // per frame, each with 16 sample points. Drives the boundary-walk +
    // skirt-emission code path that the audit flagged as a hot allocator.
    let ma_stroke = Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.5);
    let mut ma_points = Vec::with_capacity(CANDLES_PER_CHART);
    for i in 0..CANDLES_PER_CHART {
        let cx = inner_x + (i as f32 + 0.5) * body_w_outer;
        let t = phase + i as f32 * 0.3;
        let cy = inner_y + inner_h * 0.5 + (t * 1.5).sin() * inner_h * 0.15;
        ma_points.push(Point::new(cx, cy));
    }
    ctx.draw_path(&ma_points, false, Some(ma_stroke));
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Args {
    duration_secs: Option<u64>,
    save_path: Option<std::path::PathBuf>,
    /// Wrap every cell in a `RepaintBoundary` and freeze `phase = 0` so
    /// the Phase 2 per-boundary geometry cache replays cached
    /// tessellation on every frame after the first. Used to verify the
    /// renderer's cache replay path under a realistic primitive count.
    boundaries: bool,
    /// When set, spawn a sampler thread that polls FrameMetrics every
    /// ~16ms and writes a minimal end-of-run summary as JSON to the
    /// path given by `--json-out`. Pairs with `--duration` for a
    /// scripted capture run.
    ///
    /// For full p50/p95/p99 percentile aggregation, use
    /// `cargo run -p kui-perf-harness --release -- --scene chart_grid_stress
    /// --mode windowed` instead — that path consumes the same
    /// FrameMetrics surface but emits the versioned
    /// `kui_perf_schema::AppReport` that `cargo perfcheck app` gates
    /// against.
    bench_mode: bool,
    /// Output path for the `--bench-mode` summary JSON.
    json_out: Option<std::path::PathBuf>,
}

impl Args {
    fn parse_or_exit() -> Self {
        match Self::try_parse(std::env::args().skip(1)) {
            Ok(args) => args,
            Err(msg) => {
                eprintln!("{msg}");
                eprintln!();
                eprintln!(
                    "usage: chart_grid_stress [--duration SECONDS] [--save PATH.puffin] [--boundaries] [--bench-mode --json-out PATH]"
                );
                eprintln!();
                eprintln!("Options:");
                eprintln!("  --duration SECONDS   Auto-exit after the given wall-clock seconds.");
                eprintln!("                       Useful for scripted profiling capture runs.");
                eprintln!(
                    "  --bench-mode         Run a sampler that captures FrameMetrics and writes"
                );
                eprintln!("                       a minimal summary JSON to --json-out at exit.");
                eprintln!("  --json-out PATH      Output path for --bench-mode summary JSON.");
                eprintln!("  --save PATH          Write a puffin snapshot to PATH before exit.");
                eprintln!(
                    "                       Requires the `profile-with-puffin` feature; works"
                );
                eprintln!("                       hand-in-hand with --duration.");
                eprintln!("  --boundaries         Wrap every chart cell in a RepaintBoundary and");
                eprintln!(
                    "                       freeze the animation at phase=0. After the first"
                );
                eprintln!(
                    "                       frame every cell reports cache_hit=true, exercising"
                );
                eprintln!(
                    "                       Phase 2's renderer-side per-boundary cache replay."
                );
                eprintln!("  -h, --help           Print this help text.");
                std::process::exit(if msg.starts_with("usage:") { 0 } else { 2 });
            }
        }
    }

    fn try_parse<I: IntoIterator<Item = String>>(args: I) -> Result<Self, String> {
        let mut out = Self::default();
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            if let Some(val) = arg.strip_prefix("--duration=") {
                out.duration_secs = Some(parse_duration(val)?);
            } else if arg == "--duration" {
                let val = iter
                    .next()
                    .ok_or_else(|| "--duration requires a SECONDS value".to_string())?;
                out.duration_secs = Some(parse_duration(&val)?);
            } else if let Some(val) = arg.strip_prefix("--save=") {
                out.save_path = Some(std::path::PathBuf::from(val));
            } else if arg == "--save" {
                let val = iter
                    .next()
                    .ok_or_else(|| "--save requires a PATH value".to_string())?;
                out.save_path = Some(std::path::PathBuf::from(val));
            } else if arg == "--boundaries" {
                out.boundaries = true;
            } else if arg == "--bench-mode" {
                out.bench_mode = true;
            } else if let Some(val) = arg.strip_prefix("--json-out=") {
                out.json_out = Some(std::path::PathBuf::from(val));
            } else if arg == "--json-out" {
                let val = iter
                    .next()
                    .ok_or_else(|| "--json-out requires a PATH value".to_string())?;
                out.json_out = Some(std::path::PathBuf::from(val));
            } else if arg == "--help" || arg == "-h" {
                return Err(
                    "usage: chart_grid_stress [--duration SECONDS] [--save PATH.puffin] [--boundaries] [--bench-mode --json-out PATH]"
                        .to_string(),
                );
            } else {
                return Err(format!("unknown argument: {arg}"));
            }
        }
        Ok(out)
    }
}

fn parse_duration(s: &str) -> Result<u64, String> {
    s.parse::<u64>()
        .map_err(|_| format!("--duration value must be a non-negative integer, got `{s}`"))
}

/// Serialize the captured frame buffer to disk via puffin's wire format.
///
/// The resulting `.puffin` file is the exact format `puffin_viewer` consumes
/// (File → Open) and that the `analyze_puffin` example digests.
#[cfg(feature = "profile-with-puffin")]
fn save_puffin_snapshot(path: &std::path::Path, view: &puffin::GlobalFrameView) {
    use std::io::BufWriter;
    let file = match std::fs::File::create(path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!(
                "chart_grid_stress: failed to create {}: {err}",
                path.display()
            );
            return;
        }
    };
    let mut writer = BufWriter::new(file);
    let guard = view.lock();
    match guard.write(&mut writer) {
        Ok(()) => eprintln!(
            "chart_grid_stress: wrote puffin snapshot to {}",
            path.display()
        ),
        Err(err) => eprintln!(
            "chart_grid_stress: write to {} failed: {err}",
            path.display()
        ),
    }
}

/// Write a minimal end-of-bench summary JSON for spot checks. It is not a
/// `kui_perf_schema::AppReport` and perfcheck does not accept it. It includes
/// `render_ns.{p50,p95,p99}`, `render_primitives.p95`, and
/// `render_vertices.p95`. Sufficient for spot-checking the chart
/// workload's render-side budget without the harness binary.
fn write_bench_summary(
    out: Option<&std::path::Path>,
    samples: &[(u64, u64, u64)],
    duration_secs: u64,
) {
    if samples.is_empty() {
        eprintln!("chart_grid_stress: --bench-mode captured 0 samples");
        return;
    }
    let render_ns: Vec<u64> = samples.iter().map(|(r, _, _)| *r).collect();
    let prims: Vec<u64> = samples.iter().map(|(_, p, _)| *p).collect();
    let verts: Vec<u64> = samples.iter().map(|(_, _, v)| *v).collect();
    let percentile = |sorted: &[u64], q: f64| -> u64 {
        let n = sorted.len();
        let idx = ((q * (n as f64 - 1.0)).round() as usize).min(n - 1);
        sorted[idx]
    };
    let mut sorted = render_ns.clone();
    sorted.sort_unstable();
    let p50 = percentile(&sorted, 0.50);
    let p95 = percentile(&sorted, 0.95);
    let p99 = percentile(&sorted, 0.99);
    let mut sorted_p = prims.clone();
    sorted_p.sort_unstable();
    let prim_p95 = percentile(&sorted_p, 0.95);
    let mut sorted_v = verts.clone();
    sorted_v.sort_unstable();
    let vert_p95 = percentile(&sorted_v, 0.95);

    let json = format!(
        "{{\n  \"scene\": \"chart_grid_stress\",\n  \
         \"mode\": \"windowed\",\n  \
         \"frames\": {n},\n  \
         \"duration_secs\": {duration_secs},\n  \
         \"render_ns\": {{ \"p50\": {p50}, \"p95\": {p95}, \"p99\": {p99} }},\n  \
         \"render_primitives\": {{ \"p95\": {prim_p95} }},\n  \
         \"render_vertices\": {{ \"p95\": {vert_p95} }}\n}}\n",
        n = samples.len()
    );
    match out {
        Some(path) => match std::fs::write(path, &json) {
            Ok(()) => eprintln!(
                "chart_grid_stress: bench summary written to {}",
                path.display()
            ),
            Err(err) => eprintln!(
                "chart_grid_stress: failed to write {}: {err}",
                path.display()
            ),
        },
        None => print!("{json}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_parses_duration_space_form() {
        let args = Args::try_parse(["--duration".to_string(), "30".to_string()]).unwrap();
        assert_eq!(args.duration_secs, Some(30));
    }

    #[test]
    fn args_parses_duration_equals_form() {
        let args = Args::try_parse(["--duration=45".to_string()]).unwrap();
        assert_eq!(args.duration_secs, Some(45));
    }

    #[test]
    fn args_default_has_no_duration() {
        let args = Args::try_parse(std::iter::empty()).unwrap();
        assert_eq!(args.duration_secs, None);
    }

    #[test]
    fn args_rejects_missing_value_after_flag() {
        let err = Args::try_parse(["--duration".to_string()]).unwrap_err();
        assert!(err.contains("requires"));
    }

    #[test]
    fn args_rejects_non_numeric_duration() {
        let err = Args::try_parse(["--duration=foo".to_string()]).unwrap_err();
        assert!(err.contains("non-negative integer"));
    }

    #[test]
    fn args_rejects_unknown_flag() {
        let err = Args::try_parse(["--banana".to_string()]).unwrap_err();
        assert!(err.contains("unknown argument"));
    }

    #[test]
    fn args_help_returns_usage() {
        let err = Args::try_parse(["--help".to_string()]).unwrap_err();
        assert!(err.starts_with("usage:"));
    }

    #[test]
    fn draw_chart_grid_emits_expected_primitive_counts() {
        let mut ctx = RenderContext::new();
        draw_chart_grid(&mut ctx, Size::new(1200.0, 800.0), 0.0);

        let primitives = ctx.primitives();
        // Count each primitive variant we care about. The exact mix is the
        // baseline this stress example exists to exercise; if the counts
        // drift, the example is no longer pulling its weight.
        let mut lines = 0usize;
        let mut dashed_lines = 0usize;
        let mut rects = 0usize;
        let mut paths = 0usize;
        for primitive in primitives {
            match primitive {
                kui::render::Primitive::Line(line) => {
                    if line.dash.is_some() {
                        dashed_lines += 1;
                    } else {
                        lines += 1;
                    }
                }
                kui::render::Primitive::Rect(_) => rects += 1,
                kui::render::Primitive::Path(_) => paths += 1,
                _ => {}
            }
        }

        let charts = COLS * ROWS;
        assert_eq!(dashed_lines, charts * (GRIDLINES_PER_CHART - 1));
        assert_eq!(lines, charts * CANDLES_PER_CHART);
        assert_eq!(rects, charts * CANDLES_PER_CHART);
        assert_eq!(paths, charts);
    }
}
