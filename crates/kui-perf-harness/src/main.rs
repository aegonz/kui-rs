//! `kui-perf-harness` — end-to-end performance harness.
//!
//! Two modes:
//! - **offscreen**: drives a `kui_test::Harness` with the `pixels`
//!   feature; renders to an offscreen `Rgba8UnormSrgb` texture via
//!   wgpu's software-fallback adapter (lavapipe / WARP / metal).
//!   Deterministic, CI-friendly, the default mode.
//! - **windowed**: launches a real winit window via `kui::App`,
//!   measures under the host's actual vsync/composition path. Useful
//!   for validating the offscreen baseline matches real-path numbers.
//!
//! Both modes emit a `kui_perf_schema::AppReport` JSON document
//! (presence-aware per-phase distributions, allocation totals, identity
//! and run conditions) to `--json-out PATH` or stdout. The downstream
//! `cargo perfcheck app` subcommand consumes this report.

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};

use kui_perf_harness::{
    FrameSample, ReportContext, aggregate, find_scene, run_offscreen, run_windowed, write_report,
    write_timeline_csv,
};
use kui_perf_schema::DriverMode;

/// Wrap the system allocator with kui's counting wrapper so the
/// per-frame allocation snapshot path (`alloc_counter::snapshot()`)
/// returns non-zero deltas. The offscreen driver calls
/// `record_frame_allocs` around each pump/render cycle so the JSON
/// report surfaces real allocation counts.
///
/// Under `--features dhat-heap` this is replaced with `dhat::Alloc`
/// so the harness can dump an alloc-by-callsite profile (writes
/// `dhat-heap.json` on shutdown). Counting allocator and dhat
/// allocator can't coexist — only one global allocator per binary —
/// so the feature gates this out.
#[cfg(not(feature = "dhat-heap"))]
#[global_allocator]
static ALLOCATOR: kui::alloc_counter::SystemCountingAllocator =
    kui::alloc_counter::SystemCountingAllocator::system();

#[cfg(feature = "dhat-heap")]
#[global_allocator]
static ALLOCATOR: dhat::Alloc = dhat::Alloc;

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq, Eq)]
enum Mode {
    Offscreen,
    Windowed,
}

#[derive(Parser, Debug)]
#[command(
    name = "kui-perf-harness",
    about = "End-to-end performance harness for the KUI framework.",
    version
)]
struct Args {
    /// Scene fixture to drive.
    #[arg(long, default_value = "chart_grid_stress")]
    scene: String,

    /// Driver mode.
    #[arg(long, default_value = "offscreen", value_enum)]
    mode: Mode,

    /// Frame count to capture. The driver runs a short warm-up before
    /// this window opens so the first frames don't dominate samples.
    #[arg(long, default_value = "600")]
    frames: u64,

    /// Path to write the JSON `kui_perf_schema::AppReport` to. Pass `-` (or omit)
    /// to write to stdout.
    #[arg(long)]
    json_out: Option<PathBuf>,

    /// Optional path to write a per-frame CSV with the same per-frame
    /// columns the aggregator percentiles are computed over. Useful
    /// for diagnosing WHICH frame caused a regression, not just that
    /// one happened.
    #[arg(long)]
    timeline_out: Option<PathBuf>,

    /// Wall-time threshold in milliseconds for the "top slow frames"
    /// summary printed at the end of a run. Defaults to 8 ms (half of
    /// the 60-fps budget, leaving headroom for OS scheduling jitter).
    /// Mirrors the production `log_slow_frame_if_needed` threshold of
    /// 12 ms — the harness threshold is tighter so the diagnostic
    /// catches subtle drift before it hits the production log.
    #[arg(long, default_value = "8.0")]
    slow_frame_threshold_ms: f64,

    /// When enabled (requires the `profile-with-puffin` feature),
    /// start the puffin_http server on `127.0.0.1:8585` so an external
    /// `puffin_viewer` can attach to the harness's process.
    #[arg(long)]
    puffin_server: bool,
}

fn main() -> Result<()> {
    // Held for the full main(); dropping writes `dhat-heap.json` to cwd.
    // The `let _x = …` form (not `let _ = …`) is load-bearing — the
    // latter drops immediately.
    #[cfg(feature = "dhat-heap")]
    let _dhat_profiler = dhat::Profiler::new_heap();

    let args = Args::parse();

    // Surface tracing output so a CI run shows progress markers
    // without overwhelming the log with debug spam.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_target(false)
        .init();

    if args.puffin_server {
        match kui::profile::start_puffin_server() {
            Ok(()) => eprintln!("kui-perf-harness: puffin_http listening on 127.0.0.1:8585"),
            Err(err) => eprintln!("kui-perf-harness: failed to start puffin_http: {err}"),
        }
    }

    let json_out = args
        .json_out
        .as_ref()
        .filter(|p| p.as_os_str() != "-")
        .cloned();

    match args.mode {
        Mode::Offscreen => {
            let scene = find_scene(&args.scene)
                .with_context(|| format!("unknown scene `{}`", args.scene))?;
            let context =
                ReportContext::detect(&args.scene, DriverMode::Offscreen, scene.scale_factor());
            let samples = run_offscreen(scene, args.frames);
            if let Some(timeline_path) = &args.timeline_out {
                write_timeline_csv(&samples, timeline_path).with_context(|| {
                    format!("writing timeline CSV to {}", timeline_path.display())
                })?;
                eprintln!(
                    "kui-perf-harness: timeline CSV written to {}",
                    timeline_path.display()
                );
            }
            let report = aggregate(&context, &samples);
            print_top_slow_frames(&samples, args.slow_frame_threshold_ms);
            write_report(&report, json_out.as_deref())
        }
        Mode::Windowed => {
            if args.timeline_out.is_some() {
                eprintln!(
                    "kui-perf-harness: --timeline-out is offscreen-only; \
                     ignoring for --mode windowed"
                );
            }
            run_windowed(args.scene, args.frames, json_out)
        }
    }
}

/// Print the top-10 slowest frames to stderr if any cross
/// `threshold_ms`. Diagnostic only — does not affect exit status.
fn print_top_slow_frames(samples: &[FrameSample], threshold_ms: f64) {
    let threshold_nanos = (threshold_ms * 1_000_000.0) as u64;
    let mut slow: Vec<&FrameSample> = samples
        .iter()
        .filter(|s| s.wall_ns > threshold_nanos)
        .collect();
    if slow.is_empty() {
        eprintln!(
            "kui-perf-harness: no frames above {threshold_ms} ms threshold across {} frames",
            samples.len(),
        );
        return;
    }
    slow.sort_by_key(|s| std::cmp::Reverse(s.wall_ns));
    let shown = slow.len().min(10);
    eprintln!(
        "kui-perf-harness: {} frames above {threshold_ms} ms (showing top {shown}):",
        slow.len(),
    );
    for s in &slow[..shown] {
        eprintln!(
            "  frame={:>4}  wall={:>5.2}ms  rebuild={:>5.2}ms  layout={:>5.2}ms  render={:>5.2}ms  allocs={}",
            s.frame,
            s.wall_ns as f64 / 1_000_000.0,
            s.rebuild_ns as f64 / 1_000_000.0,
            s.layout_ns as f64 / 1_000_000.0,
            s.render_ns as f64 / 1_000_000.0,
            s.allocs,
        );
    }
}
