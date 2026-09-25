//! On-screen (windowed) frame driver.
//!
//! Launches a real winit window via `kui::App`. The window runs at
//! the host's display refresh rate (no PresentMode override — measure
//! under the same vsync/composition path as a production app). A
//! background sampling thread polls the global `FrameMetrics` at ~1ms
//! cadence; each per-frame phase counter stores (not accumulates) the
//! latest value, so the sampler observes the most recently-completed
//! frame's stamp. A sample is retained only after the present-submission
//! counter advances by exactly one. A poll that observes multiple submissions
//! is rejected because cumulative counters and store-last fields cannot be
//! split between frames without inventing an average. This makes submission
//! polling lossless, but does not make store-last fields frame-ID-correlated:
//! they may already describe a newer published/in-flight UI frame. Hard
//! present-submission latency and delivery gates come from the independent conserved
//! submission epoch, not those observational fields. At the
//! target, the sampler closes its KUI window through
//! `WindowController`; `App::run` then performs normal task/render-thread
//! shutdown before this driver captures the final present-submission epoch and
//! writes the report. This keeps the sample population and the
//! present-submission latency interval on one lifecycle boundary without abrupt
//! process exit.
//!
//! The report's `frame_timings` section covers its own interval, not the
//! sample interval. Its reader starts just after the present-submission
//! baseline. Its records run until the render thread stops, so they include
//! frames produced after the target while the window closes. Its link slots
//! close at the capture end, when `App::run` returns. Nothing cross-checks
//! `frame_timings.records` against `frames`.
//!
//! Scene dispatch is done with a `match` on `scene_name` rather than
//! through the `Scene` trait's `Box<dyn AnyView>` root-blueprint shape, because
//! `App::window_scene<V, F>` requires `V: View` (a concrete view
//! type) — boxing/erasing the view would require a custom
//! `impl Element for ElementNode` adapter that's not worth the
//! complexity for the two scenes we ship.
//!
//! ## Limitations vs offscreen
//!
//! - Phase, allocation, and controller fields are store-last values from the
//!   window task. Even during a lossless one-submission polling interval, a
//!   sampler can observe the previous frame's stamp or a newer UI frame that is
//!   already published/in flight. They are useful distribution diagnostics,
//!   not frame-ID-correlated hard-gate evidence.
//! - macOS metal vsync caps at the panel rate (60/120Hz typical), so
//!   `wall_ns` p99 is ~16.6ms or ~8.3ms regardless of work intensity.
//!   The `render_ns` / `rebuild_ns` / `layout_ns` breakdown is the
//!   load-bearing signal here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use parking_lot::Mutex;

use kui::metrics::WindowTimings;
use kui::{
    App, Reactive, ReactiveContext, WindowError, WindowInstancePolicy, WindowOpenRequest,
    WindowOptions, WindowSessionContext,
};

use kui_perf_schema::{AppReport, DriverMode, FrameTimingsSection, Metric, NotCapturedReason};

use crate::aggregate::{
    FrameSample, ReportContext, aggregate_with_present_submission_metrics, write_report,
};
use crate::frame_timings::WindowTimingsReader;
use crate::scene::Scene;
use crate::scenes::chart_grid_stress::ChartGridStressScene;
use crate::scenes::realistic_dashboard::RealisticDashboardScene;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SamplerExit {
    TargetReached,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmissionPoll {
    Unchanged,
    ExactOne,
    Lost {
        observed_submissions: u64,
        missed_submissions: u64,
    },
    Backwards,
}

pub fn run(scene_name: String, frames: u64, json_out: Option<std::path::PathBuf>) -> Result<()> {
    tracing::info!(
        scene = %scene_name,
        frames,
        "starting windowed harness run"
    );

    // Note: `after_warmup` and `drive_input` are NOT called in windowed
    // mode — the windowed driver does not own a `kui_test::Harness`.
    // Scenes that need to script post-mount work must do it via internal
    // state machines triggered from `tick(frame)` or a retained reactive scope.
    // Most consumer scenes (chart_grid_stress, realistic_dashboard) do
    // not use these hooks; the client-app replay scenes are
    // offscreen-only by design.

    // Per-frame sample collector — shared between the sampling thread
    // and the shutdown handler.
    let target_frames = target_frame_count(frames)?;
    let samples: Arc<Mutex<Vec<FrameSample>>> = Arc::new(Mutex::new(sample_buffer(frames)?));
    let stop_flag = Arc::new(AtomicBool::new(false));
    let present_baseline = Arc::new(OnceLock::new());
    let window_session = Arc::new(OnceLock::new());
    let frame_timings: Arc<Mutex<Option<WindowTimingsReader>>> = Arc::new(Mutex::new(None));

    // Spawn sampler + ticker threads. The sampler polls collect_metrics
    // every ~1ms; the ticker drives the per-scene Observable.
    let sampler_thread = spawn_sampler_thread(
        Arc::clone(&samples),
        Arc::clone(&stop_flag),
        Arc::clone(&present_baseline),
        Arc::clone(&window_session),
        Arc::clone(&frame_timings),
        target_frames,
    );

    let ticker = match scene_name.as_str() {
        "realistic_dashboard" => {
            let scene = Arc::new(RealisticDashboardScene::new());
            scene.setup();
            let (w, h) = scene.size();
            let ticker =
                spawn_ticker_thread(Arc::clone(&scene) as Arc<dyn Scene>, Arc::clone(&stop_flag));
            let scene_for_app = Arc::clone(&scene);
            let session_for_app = Arc::clone(&window_session);
            App::new()
                .window_scene(
                    "realistic_dashboard",
                    WindowInstancePolicy::Singleton,
                    move |session| {
                        let _ = session_for_app.set(session);
                        build_realistic_canvas(&scene_for_app)
                    },
                )
                .open_initial_window(WindowOpenRequest::new(
                    "realistic_dashboard",
                    WindowOptions::new("KUI Perf — Realistic Dashboard").size(w as u32, h as u32),
                ))
                .run();
            ticker
        }
        "chart_grid_stress" => {
            let scene = Arc::new(ChartGridStressScene::new());
            scene.setup();
            let (w, h) = scene.size();
            let ticker =
                spawn_ticker_thread(Arc::clone(&scene) as Arc<dyn Scene>, Arc::clone(&stop_flag));
            let scene_for_app = Arc::clone(&scene);
            let session_for_app = Arc::clone(&window_session);
            App::new()
                .window_scene(
                    "chart_grid_stress",
                    WindowInstancePolicy::Singleton,
                    move |session| {
                        let _ = session_for_app.set(session);
                        build_chart_grid_canvas(&scene_for_app)
                    },
                )
                .open_initial_window(WindowOpenRequest::new(
                    "chart_grid_stress",
                    WindowOptions::new("KUI Perf — Chart Grid Stress").size(w as u32, h as u32),
                ))
                .run();
            ticker
        }
        other => {
            anyhow::bail!("unknown scene `{other}` (valid: realistic_dashboard, chart_grid_stress)")
        }
    };
    // The window task has exited, so the FrameTimings link-slot interval ends
    // here, before the joins and host probes below take real time (see
    // `finish_frame_timings`).
    let capture_end = Instant::now();

    // App::run returns when the user closes the last window; if we
    // get here without the sampler having exited, it means the user
    // closed the window before the target sample count was hit.
    // Persist what we have so a partial run is still useful.
    let (snapshot, present_final, sampler_exit) = stop_sampler_and_capture(
        stop_flag.as_ref(),
        sampler_thread,
        samples.as_ref(),
        collect_after_render_threads_stop,
    )?;
    ticker
        .join()
        .map_err(|_| anyhow!("windowed ticker thread panicked during shutdown"))?;
    if !snapshot.is_empty() {
        let baseline = present_baseline
            .get()
            .cloned()
            .context("windowed sampler produced frames without a present-submission baseline")?;
        let context = ReportContext::detect(&scene_name, DriverMode::Windowed, 1.0);
        let frame_timings_section = finish_frame_timings(frame_timings.lock().take(), capture_end);
        let report = aggregate_windowed_epoch(
            &context,
            &snapshot,
            &baseline,
            &present_final,
            frame_timings_section,
        )?;
        write_report(&report, json_out.as_deref())?;
        if sampler_exit == SamplerExit::Stopped {
            eprintln!(
                "kui-perf-harness: user closed window after {} samples (target was {})",
                snapshot.len(),
                frames
            );
        }
    }
    Ok(())
}

fn build_realistic_canvas(
    scene: &Arc<RealisticDashboardScene>,
) -> impl kui::component::View + use<> {
    use kui::CanvasView;
    let tick = scene.tick_observable().clone();
    Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
        let current_tick = ctx.read(&tick);
        CanvasView::new(move |ctx, size| {
            crate::scenes::realistic_dashboard::draw_dashboard_pub(ctx, size, current_tick);
        })
    })
}

fn build_chart_grid_canvas(scene: &Arc<ChartGridStressScene>) -> impl kui::component::View + use<> {
    use kui::CanvasView;
    let tick = scene.tick_observable().clone();
    Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
        let current_tick = ctx.read(&tick);
        CanvasView::new(move |ctx, size| {
            let phase = (current_tick % 600) as f32 / 60.0;
            crate::scenes::chart_grid_stress::draw_chart_grid_pub(ctx, size, phase);
        })
    })
}

fn spawn_sampler_thread(
    samples: Arc<Mutex<Vec<FrameSample>>>,
    stop: Arc<AtomicBool>,
    shared_present_baseline: Arc<OnceLock<kui::metrics::PresentSubmissionMetrics>>,
    window_session: Arc<OnceLock<WindowSessionContext>>,
    frame_timings: Arc<Mutex<Option<WindowTimingsReader>>>,
    target_frames: usize,
) -> JoinHandle<Result<SamplerExit>> {
    thread::Builder::new()
        .name("kui-perf-harness-sampler".to_string())
        .spawn(move || {
            // Wait briefly so winit boots before sampling starts.
            thread::sleep(Duration::from_millis(500));
            // Do not begin a capture until its exact target session exists.
            // This makes every later sampler failure able to close the window
            // synchronously instead of leaving `App::run` parked forever.
            let Some(target_session) = wait_for_target_session(stop.as_ref(), &window_session)
            else {
                return Ok(SamplerExit::Stopped);
            };
            // Present-submission counters are a coherent collector-lifetime epoch,
            // intentionally unaffected by UI-frame resets. Capture the first
            // cursor only after warmup so startup presents never enter the run.
            let Some((present_baseline, mut last_metrics)) = collect_aligned_baseline(&stop) else {
                return Ok(SamplerExit::Stopped);
            };
            if shared_present_baseline.set(present_baseline.clone()).is_err() {
                return fail_sampler_and_close(
                    stop.as_ref(),
                    target_session,
                    anyhow!("windowed present-submission baseline was initialized twice"),
                );
            }
            if !start_frame_timings_reader(&stop, target_session, &frame_timings, target_frames)? {
                return Ok(SamplerExit::Stopped);
            }
            let mut last_submission_count = present_baseline.present_submission_count;
            let mut last_wall_stamp = Instant::now();
            loop {
                if stop.load(Ordering::Acquire) {
                    return Ok(SamplerExit::Stopped);
                }
                let metrics = kui::metrics::collect_metrics();
                if metrics.present_submission_saturated {
                    return fail_sampler_and_close(
                        stop.as_ref(),
                        target_session,
                        anyhow!("windowed present-submission metrics saturated during capture"),
                    );
                }
                let submission_count = metrics.present_submission_count;
                let now = Instant::now();
                match classify_submission_poll(submission_count, last_submission_count) {
                    SubmissionPoll::Unchanged => {}
                    SubmissionPoll::Backwards => {
                        return fail_sampler_and_close(
                            stop.as_ref(),
                            target_session,
                            anyhow!(
                                "windowed present-submission count moved backwards during capture"
                            ),
                        );
                    }
                    SubmissionPoll::Lost {
                        observed_submissions,
                        missed_submissions,
                    } => {
                        return fail_sampler_and_close(
                            stop.as_ref(),
                            target_session,
                            anyhow!(
                                "windowed sampler missed submissions between polls: \
                                 sampler_missed_submission_count={missed_submissions}; \
                                 observed {observed_submissions} submissions in one polling interval"
                            ),
                        );
                    }
                    SubmissionPoll::ExactOne => {
                        let wall = now.duration_since(last_wall_stamp);
                        last_wall_stamp = now;
                        let mut g = samples.lock();
                        let frame_idx = match u64::try_from(g.len())
                            .context("windowed sample index exceeds the report domain")
                        {
                            Ok(frame_idx) => frame_idx,
                            Err(error) => {
                                drop(g);
                                return fail_sampler_and_close(
                                    stop.as_ref(),
                                    target_session,
                                    error,
                                );
                            }
                        };
                        let sample = match FrameSample::from_cumulative_metrics_interval(
                            frame_idx,
                            wall,
                            &metrics,
                            &last_metrics,
                            1,
                        )
                        .context(
                            "windowed cumulative metrics moved backwards during capture",
                        ) {
                            Ok(sample) => sample,
                            Err(error) => {
                                drop(g);
                                return fail_sampler_and_close(
                                    stop.as_ref(),
                                    target_session,
                                    error,
                                );
                            }
                        };
                        g.push(sample);
                        last_submission_count = submission_count;
                        last_metrics = metrics;
                        if g.len() >= target_frames {
                            drop(g);
                            stop.store(true, Ordering::Release);
                            close_target_window(target_session)?;
                            tracing::info!(
                                "windowed sampler target reached, window closed cleanly"
                            );
                            return Ok(SamplerExit::TargetReached);
                        }
                    }
                }
                poll_frame_timings(&frame_timings);
                thread::sleep(Duration::from_millis(1));
            }
        })
        .expect("spawning sampler thread")
}

#[inline]
fn classify_submission_poll(current: u64, previous: u64) -> SubmissionPoll {
    use std::cmp::Ordering;

    match current.cmp(&previous) {
        Ordering::Equal => SubmissionPoll::Unchanged,
        Ordering::Less => SubmissionPoll::Backwards,
        Ordering::Greater => {
            let observed_submissions = current - previous;
            if observed_submissions == 1 {
                SubmissionPoll::ExactOne
            } else {
                SubmissionPoll::Lost {
                    observed_submissions,
                    missed_submissions: observed_submissions - 1,
                }
            }
        }
    }
}

fn wait_for_target_session<'a>(
    stop: &AtomicBool,
    window_session: &'a OnceLock<WindowSessionContext>,
) -> Option<&'a WindowSessionContext> {
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Some(session) = window_session.get() {
            return Some(session);
        }
        thread::sleep(Duration::from_millis(1));
    }
}

/// How long the sampler waits for the window task to register its
/// FrameTimings hub.
const WINDOW_TIMINGS_TIMEOUT: Duration = Duration::from_secs(2);

/// Start reading the target window's FrameTimings ring, after warm-up.
///
/// Returns `Ok(false)` if the capture stopped first. A hub that never
/// registers, or a record buffer that cannot be reserved, fails the capture
/// and closes the window.
fn start_frame_timings_reader(
    stop: &AtomicBool,
    session: &WindowSessionContext,
    reader: &Mutex<Option<WindowTimingsReader>>,
    target_frames: usize,
) -> Result<bool> {
    start_frame_timings_reader_with(
        stop,
        session.session_id(),
        reader,
        target_frames,
        WINDOW_TIMINGS_TIMEOUT,
        || close_target_window(session),
    )
}

/// [`start_frame_timings_reader`] with the registration timeout and the
/// window close passed in, so tests need no window.
fn start_frame_timings_reader_with(
    stop: &AtomicBool,
    session: kui::WindowSessionId,
    reader: &Mutex<Option<WindowTimingsReader>>,
    target_frames: usize,
    timeout: Duration,
    close: impl FnOnce() -> Result<()>,
) -> Result<bool> {
    let Some(timings) = wait_for_window_timings(stop, session, timeout) else {
        if stop.load(Ordering::Acquire) {
            return Ok(false);
        }
        return fail_sampler_with_close(
            stop,
            close,
            anyhow!("window timings for session {session} were never registered"),
        );
    };
    // Room for the target's records plus one ring of overwritten, skipped
    // and post-target records. The accumulator then normally does not grow
    // on this thread mid-capture, where the process-global counting
    // allocator would charge the growth to the frame the window is
    // producing. Two residuals remain, both in the store-last (advisory)
    // windowed allocation fields: a capture with more than one ring of
    // extra records still grows the accumulator, and these start-time
    // reservations (the batch buffer and the accumulator) run after the
    // present-submission baseline, so one early sampled frame may carry
    // them.
    let expected_records = target_frames.saturating_add(timings.ring().capacity());
    let started = match WindowTimingsReader::try_start_with_capacity(
        timings,
        Instant::now(),
        expected_records,
    )
    .context("reserving the windowed FrameTimings record buffer")
    {
        Ok(started) => started,
        Err(error) => return fail_sampler_with_close(stop, close, error),
    };
    *reader.lock() = Some(started);
    Ok(true)
}

/// Read the records committed since the last poll, once the reader started.
fn poll_frame_timings(reader: &Mutex<Option<WindowTimingsReader>>) {
    if let Some(active) = reader.lock().as_mut() {
        active.poll();
    }
}

/// The report's FrameTimings section, with its link slots closed at
/// `capture_end`.
///
/// `capture_end` is taken when `App::run` returns, before the sampler and
/// ticker joins and the host probes. [`WindowTimingsReader::finish`] closes
/// link slots up to the instant it is given, so the report time would add
/// the slots after the window exited, each counted as missed if the window
/// exited with a frame demanded. Call this after the render threads stop,
/// so the final read sees every record.
fn finish_frame_timings(
    reader: Option<WindowTimingsReader>,
    capture_end: Instant,
) -> Metric<FrameTimingsSection> {
    reader.map_or(
        Metric::NotCaptured(NotCapturedReason::NoWindowTask),
        |reader| Metric::Measured(reader.finish(capture_end)),
    )
}

/// Wait up to `timeout` for the window task to register its FrameTimings
/// hub.
fn wait_for_window_timings(
    stop: &AtomicBool,
    session: kui::WindowSessionId,
    timeout: Duration,
) -> Option<Arc<WindowTimings>> {
    let deadline = Instant::now() + timeout;
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Some(timings) = kui::metrics::window_timings(session) {
            return Some(timings);
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn collect_aligned_baseline(
    stop: &AtomicBool,
) -> Option<(
    kui::metrics::PresentSubmissionMetrics,
    kui::metrics::FrameMetrics,
)> {
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        let present = kui::metrics::collect_present_submission_metrics();
        let metrics = kui::metrics::collect_metrics();
        if present.present_submission_count == metrics.present_submission_count {
            return Some((present, metrics));
        }
        thread::yield_now();
    }
}

fn fail_sampler_and_close<T>(
    stop: &AtomicBool,
    session: &WindowSessionContext,
    error: anyhow::Error,
) -> Result<T> {
    fail_sampler_with_close(stop, || close_target_window(session), error)
}

fn fail_sampler_with_close<T>(
    stop: &AtomicBool,
    close: impl FnOnce() -> Result<()>,
    error: anyhow::Error,
) -> Result<T> {
    stop.store(true, Ordering::Release);
    if let Err(close_error) = close() {
        return Err(error.context(format!(
            "sampler also failed to close its target window: {close_error:#}"
        )));
    }
    Err(error)
}

fn close_target_window(session: &WindowSessionContext) -> Result<()> {
    retry_queue_full(
        || match pollster::block_on(session.controller().close(session.session_id())) {
            Ok(())
            | Err(
                WindowError::MissingSession(_)
                | WindowError::ClosedSession(_)
                | WindowError::CommandChannelClosed
                | WindowError::ResponseDropped,
            ) => Ok(true),
            Err(WindowError::CommandQueueFull) => Ok(false),
            Err(error) => Err(anyhow!("closing windowed perf session failed: {error}")),
        },
        || thread::sleep(Duration::from_millis(1)),
    )
}

fn retry_queue_full<F, W>(mut attempt: F, mut wait: W) -> Result<()>
where
    F: FnMut() -> Result<bool>,
    W: FnMut(),
{
    loop {
        if attempt()? {
            return Ok(());
        }
        // There is intentionally no retry-count policy maximum. The command
        // queue is bounded and the main event loop drains it; parking avoids a
        // CPU-burning spin while preserving eventual delivery. The dedicated
        // job's outer timeout remains the failure boundary for a wedged host.
        wait();
    }
}

fn target_frame_count(frames: u64) -> Result<usize> {
    if frames == 0 {
        return Err(anyhow!("windowed frame count must be greater than zero"));
    }
    usize::try_from(frames).context("windowed frame count exceeds this host's addressable domain")
}

fn sample_buffer(frames: u64) -> Result<Vec<FrameSample>> {
    let target = target_frame_count(frames)?;
    let mut samples = Vec::new();
    samples
        .try_reserve_exact(target)
        .context("reserving the requested windowed frame sample buffer")?;
    Ok(samples)
}

fn collect_after_render_threads_stop() -> kui::metrics::PresentSubmissionMetrics {
    collect_after_render_threads_stop_with(kui::metrics::collect_present_submission_metrics, || {
        thread::sleep(Duration::from_millis(1));
    })
}

fn collect_after_render_threads_stop_with<F, W>(
    mut collect: F,
    mut wait: W,
) -> kui::metrics::PresentSubmissionMetrics
where
    F: FnMut() -> kui::metrics::PresentSubmissionMetrics,
    W: FnMut(),
{
    loop {
        let metrics = collect();
        if metrics.active_render_threads == 0 {
            return metrics;
        }
        // Never emit a partial report while a render thread can still publish.
        // No policy timeout is imposed here; the dedicated job owns the host
        // liveness timeout and a wedged compositor must fail rather than pass
        // with silently truncated present-submission data.
        wait();
    }
}

fn aggregate_windowed_epoch(
    context: &ReportContext,
    samples: &[FrameSample],
    present_baseline: &kui::metrics::PresentSubmissionMetrics,
    present_final: &kui::metrics::PresentSubmissionMetrics,
    frame_timings: Metric<FrameTimingsSection>,
) -> Result<AppReport> {
    let interval = present_final
        .checked_delta_since(present_baseline)
        .context(
            "present-submission epoch changed, moved backwards, or saturated during windowed capture",
        )?;
    Ok(aggregate_with_present_submission_metrics(
        context,
        samples,
        Some(&interval),
        frame_timings,
    ))
}

fn stop_sampler_and_capture<F>(
    stop: &AtomicBool,
    sampler_thread: JoinHandle<Result<SamplerExit>>,
    samples: &Mutex<Vec<FrameSample>>,
    collect_final: F,
) -> Result<(
    Vec<FrameSample>,
    kui::metrics::PresentSubmissionMetrics,
    SamplerExit,
)>
where
    F: FnOnce() -> kui::metrics::PresentSubmissionMetrics,
{
    // A sampler can already be between its stop check and its sample push.
    // Stop first, then join before cloning samples or capturing the final
    // present-submission epoch so that in-flight sample/submission pairs land on both
    // sides of the report consistently.
    stop.store(true, Ordering::Release);
    let sampler_exit = sampler_thread
        .join()
        .map_err(|_| anyhow!("windowed sampler thread panicked during shutdown"))??;
    let snapshot = samples.lock().clone();
    let present_final = collect_final();
    Ok((snapshot, present_final, sampler_exit))
}

fn spawn_ticker_thread(scene: Arc<dyn Scene>, stop: Arc<AtomicBool>) -> JoinHandle<()> {
    thread::Builder::new()
        .name("kui-perf-harness-ticker".to_string())
        .spawn(move || {
            let mut frame = 0u64;
            while !stop.load(Ordering::Acquire) {
                thread::sleep(Duration::from_millis(16));
                frame = frame.wrapping_add(1);
                scene.tick(frame);
            }
        })
        .expect("spawning ticker thread")
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Barrier;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use parking_lot::Mutex;

    use super::{
        SamplerExit, SubmissionPoll, aggregate_windowed_epoch, classify_submission_poll,
        collect_after_render_threads_stop_with, fail_sampler_with_close, finish_frame_timings,
        poll_frame_timings, retry_queue_full, sample_buffer, start_frame_timings_reader_with,
        stop_sampler_and_capture, wait_for_window_timings,
    };
    use kui::WindowSessionId;
    use kui::metrics::{WindowTimings, register_window_timings};
    use kui_frame::timings::{FrameOutcome, FrameTimings};
    use kui_perf_schema::{AllocatorMode, DriverMode, Metric, NotCapturedReason};

    use crate::aggregate::{FrameSample, test_context};
    use crate::frame_timings::WindowTimingsReader;

    /// A hub on a 1 ms slot grid.
    fn hub(ring_capacity: usize) -> Arc<WindowTimings> {
        Arc::new(WindowTimings::new(
            WindowSessionId::next(),
            Duration::from_millis(1),
            ring_capacity,
        ))
    }

    fn skipped(frame_id: u64) -> FrameTimings {
        let mut record = FrameTimings::new(frame_id);
        record.outcome = FrameOutcome::SkippedTransient;
        record
    }

    #[test]
    fn partial_windowed_report_preserves_present_interval_and_histograms() {
        let collector = kui::metrics::MetricsCollector::new();
        let baseline = collector.collect_present_submission_metrics();
        collector.record_frame_publication(1, false);
        collector.record_present_submission(
            Some(Duration::from_millis(12)),
            Some(Duration::from_millis(5)),
        );
        let samples = [FrameSample::from_metrics(
            0,
            Duration::from_millis(16),
            &collector.collect(),
        )];
        let final_metrics = collector.collect_present_submission_metrics();

        let report = aggregate_windowed_epoch(
            &test_context(DriverMode::Windowed, AllocatorMode::Counting),
            &samples,
            &baseline,
            &final_metrics,
            Metric::NotCaptured(NotCapturedReason::DriverLacksMeasurement),
        )
        .expect("same-collector partial interval");

        assert_eq!(report.frames, 1);
        let delivery = report.delivery.measured().expect("windowed delivery");
        assert_eq!(delivery.publish_to_present_submission_sample_count, 1);
        assert_eq!(delivery.published_frame_count, 1);
        assert_eq!(delivery.present_submission_count, 1);
        assert_eq!(delivery.delivery_ratio_ppm, 1_000_000);
        assert_eq!(delivery.publish_to_present_submission_total_ns, 12_000_000);
        assert!(
            delivery
                .publish_to_present_submission_ns
                .measured()
                .expect("publish latency")
                .p95
                >= 12_000_000
        );
        assert!(
            delivery
                .render_thread_present_submission_ns
                .measured()
                .expect("render latency")
                .p95
                >= 5_000_000
        );
    }

    #[test]
    fn stop_and_snapshot_waits_for_in_flight_sampler_before_final_epoch() {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::new(kui::metrics::MetricsCollector::new());
        let baseline = collector.collect_present_submission_metrics();
        let ready = Arc::new(Barrier::new(2));

        let sampler_thread = {
            let stop = Arc::clone(&stop);
            let samples = Arc::clone(&samples);
            let collector = Arc::clone(&collector);
            let ready = Arc::clone(&ready);
            thread::spawn(move || {
                ready.wait();
                while !stop.load(Ordering::Acquire) {
                    thread::yield_now();
                }
                collector.record_frame_publication(1, false);
                collector.record_present_submission(
                    Some(Duration::from_millis(9)),
                    Some(Duration::from_millis(3)),
                );
                samples.lock().push(FrameSample::from_metrics(
                    0,
                    Duration::from_millis(16),
                    &collector.collect(),
                ));
                Ok(SamplerExit::Stopped)
            })
        };
        ready.wait();

        let (snapshot, final_metrics, exit) =
            stop_sampler_and_capture(stop.as_ref(), sampler_thread, samples.as_ref(), || {
                collector.collect_present_submission_metrics()
            })
            .expect("sampler joins cleanly");

        assert_eq!(exit, SamplerExit::Stopped);
        assert_eq!(snapshot.len(), 1, "the in-flight sample must not be lost");
        let interval = final_metrics
            .checked_delta_since(&baseline)
            .expect("final epoch follows baseline");
        assert_eq!(interval.publish_to_present_submission_sample_count, 1);
        assert_eq!(
            interval
                .publish_to_present_submission_histogram
                .sample_count(),
            1
        );
    }

    #[test]
    fn target_completion_joins_before_capturing_the_final_present_epoch() {
        let stop = Arc::new(AtomicBool::new(false));
        let samples = Arc::new(Mutex::new(Vec::new()));
        let collector = Arc::new(kui::metrics::MetricsCollector::new());
        let baseline = collector.collect_present_submission_metrics();

        let sampler_thread = {
            let samples = Arc::clone(&samples);
            let collector = Arc::clone(&collector);
            thread::spawn(move || {
                samples.lock().push(FrameSample::from_metrics(
                    0,
                    Duration::from_millis(16),
                    &collector.collect(),
                ));
                // Models the render-thread present submission returned during clean window
                // shutdown. The final cursor must be captured only after this
                // sampler/close path has returned.
                collector.record_frame_publication(1, false);
                collector.record_present_submission(
                    Some(Duration::from_millis(8)),
                    Some(Duration::from_millis(3)),
                );
                Ok(SamplerExit::TargetReached)
            })
        };

        let (snapshot, final_metrics, exit) =
            stop_sampler_and_capture(stop.as_ref(), sampler_thread, samples.as_ref(), || {
                collector.collect_present_submission_metrics()
            })
            .expect("target sampler joins before final cursor");

        assert_eq!(exit, SamplerExit::TargetReached);
        assert_eq!(snapshot.len(), 1);
        let interval = final_metrics
            .checked_delta_since(&baseline)
            .expect("clean-close present belongs to the run interval");
        assert_eq!(interval.publish_to_present_submission_sample_count, 1);
        assert_eq!(
            interval
                .publish_to_present_submission_histogram
                .sample_count(),
            1
        );
    }

    #[test]
    fn sampler_poll_exposes_submission_loss_instead_of_collapsing_a_burst() {
        assert_eq!(classify_submission_poll(41, 41), SubmissionPoll::Unchanged);
        assert_eq!(classify_submission_poll(42, 41), SubmissionPoll::ExactOne);
        assert_eq!(
            classify_submission_poll(44, 41),
            SubmissionPoll::Lost {
                observed_submissions: 3,
                missed_submissions: 2,
            }
        );
        assert_eq!(classify_submission_poll(40, 41), SubmissionPoll::Backwards);
    }

    #[test]
    fn sampler_failure_latches_stop_and_requests_window_close() {
        let stop = AtomicBool::new(false);
        let mut close_calls = 0;

        let result: anyhow::Result<SamplerExit> = fail_sampler_with_close(
            &stop,
            || {
                close_calls += 1;
                Ok(())
            },
            anyhow::anyhow!("sampler_missed_submission_count=2; observed 3 submissions"),
        );

        let error = result.expect_err("sampler loss remains a hard capture failure");
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(close_calls, 1, "the target close is requested exactly once");
        assert!(
            error
                .to_string()
                .contains("sampler_missed_submission_count=2"),
            "the lossless-polling diagnostic must survive orderly shutdown: {error:#}",
        );
    }

    #[test]
    fn final_epoch_waits_until_every_render_thread_has_exited() {
        let mut snapshots = 0;
        let mut waits = 0;

        let final_metrics = collect_after_render_threads_stop_with(
            || {
                snapshots += 1;
                let mut metrics = kui::metrics::PresentSubmissionMetrics::default();
                if snapshots == 1 {
                    metrics.active_render_threads = 1;
                } else {
                    metrics.present_submission_count = 7;
                    metrics.publish_to_present_submission_sample_count = 7;
                }
                metrics
            },
            || waits += 1,
        );

        assert_eq!(waits, 1);
        assert_eq!(final_metrics.active_render_threads, 0);
        assert_eq!(final_metrics.publish_to_present_submission_sample_count, 7);
    }

    #[test]
    fn queue_full_close_retry_always_runs_the_wait_hook() {
        let mut attempts = 0;
        let mut waits = 0;

        retry_queue_full(
            || {
                attempts += 1;
                Ok(attempts >= 3)
            },
            || waits += 1,
        )
        .expect("third close attempt succeeds");

        assert_eq!(attempts, 3);
        assert_eq!(waits, 2, "each full-queue retry must yield/park");
    }

    #[test]
    fn sample_buffer_rejects_zero_or_unaddressable_counts_without_a_policy_maximum() {
        assert!(sample_buffer(0).is_err());
        assert!(sample_buffer(u64::MAX).is_err());
        let samples = sample_buffer(600).expect("ordinary addressable capture");
        assert!(samples.capacity() >= 600);
    }

    #[test]
    fn frame_timings_close_their_link_slots_at_the_capture_end() {
        assert_eq!(
            finish_frame_timings(None, Instant::now()),
            Metric::NotCaptured(NotCapturedReason::NoWindowTask)
        );
        let timings = hub(16);
        let capture_start = Instant::now();
        let reader = WindowTimingsReader::start(Arc::clone(&timings), capture_start);
        // The window task exits with a frame still demanded.
        timings.note_demand(capture_start, true);
        let capture_end = capture_start;
        // The joins and host probes run before the report is assembled: 20
        // slots of the 1 ms grid pass after the window exited.
        thread::sleep(Duration::from_millis(20));
        let Metric::Measured(section) = finish_frame_timings(Some(reader), capture_end) else {
            panic!("a started reader is measured");
        };
        assert_eq!(section.link_slots.slots_closed, 0);
        assert_eq!(
            section.link_slots.slots_missed, 0,
            "slots after the window exited are not counted as missed"
        );
    }

    #[test]
    fn polling_reads_the_ring_only_once_the_reader_started() {
        let timings = hub(64);
        let reader = Mutex::new(None);
        timings.commit_frame(skipped(1));
        poll_frame_timings(&reader);
        *reader.lock() = Some(WindowTimingsReader::start(
            Arc::clone(&timings),
            Instant::now(),
        ));
        for id in 2..=41 {
            timings.commit_frame(skipped(id));
        }
        // Reads 8 records and holds back the newest 32.
        poll_frame_timings(&reader);
        for id in 42..=101 {
            timings.commit_frame(skipped(id));
        }
        let Metric::Measured(section) = finish_frame_timings(reader.lock().take(), Instant::now())
        else {
            panic!("a started reader is measured");
        };
        // Without the poll, all 36 records that left the ring would be dropped.
        assert_eq!(section.records_dropped, 28);
        assert_eq!(section.records, 72);
    }

    #[test]
    fn the_reader_starts_once_the_window_registers_its_timings() {
        let timings = hub(64);
        let _registration = register_window_timings(&timings);
        let stop = AtomicBool::new(false);
        let reader = Mutex::new(None);
        let mut close_calls = 0;

        let started = start_frame_timings_reader_with(
            &stop,
            timings.session_id(),
            &reader,
            600,
            Duration::ZERO,
            || {
                close_calls += 1;
                Ok(())
            },
        )
        .expect("a registered hub starts the reader");

        assert!(started);
        assert!(reader.lock().is_some());
        assert!(!stop.load(Ordering::Acquire));
        assert_eq!(close_calls, 0);
    }

    #[test]
    fn waiting_for_timings_sees_a_late_registration() {
        let timings = hub(16);
        let registrar = {
            let timings = Arc::clone(&timings);
            thread::spawn(move || {
                thread::sleep(Duration::from_millis(10));
                register_window_timings(&timings)
            })
        };

        let found = wait_for_window_timings(
            &AtomicBool::new(false),
            timings.session_id(),
            Duration::from_secs(5),
        );
        let _registration = registrar.join().expect("registrar thread");

        assert!(found.is_some_and(|found| Arc::ptr_eq(&found, &timings)));
    }

    #[test]
    fn a_stopped_capture_neither_starts_the_reader_nor_closes_the_window() {
        let stop = AtomicBool::new(true);
        let reader = Mutex::new(None);
        let mut close_calls = 0;

        let started = start_frame_timings_reader_with(
            &stop,
            WindowSessionId::next(),
            &reader,
            600,
            Duration::from_secs(5),
            || {
                close_calls += 1;
                Ok(())
            },
        )
        .expect("a stopped capture is not an error");

        assert!(!started);
        assert!(reader.lock().is_none());
        assert_eq!(close_calls, 0);
    }

    #[test]
    fn timings_that_never_register_fail_the_capture_and_close_the_window() {
        let stop = AtomicBool::new(false);
        let reader = Mutex::new(None);
        let mut close_calls = 0;

        let error = start_frame_timings_reader_with(
            &stop,
            WindowSessionId::next(),
            &reader,
            600,
            Duration::from_millis(5),
            || {
                close_calls += 1;
                Ok(())
            },
        )
        .expect_err("an unregistered hub fails the capture");

        assert!(
            error.to_string().contains("were never registered"),
            "{error:#}"
        );
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(close_calls, 1);
        assert!(reader.lock().is_none());
    }

    #[test]
    fn an_unreservable_record_buffer_fails_the_capture_and_closes_the_window() {
        let timings = hub(16);
        let _registration = register_window_timings(&timings);
        let stop = AtomicBool::new(false);
        let reader = Mutex::new(None);
        let mut close_calls = 0;

        let error = start_frame_timings_reader_with(
            &stop,
            timings.session_id(),
            &reader,
            usize::MAX,
            Duration::ZERO,
            || {
                close_calls += 1;
                Ok(())
            },
        )
        .expect_err("an unaddressable record buffer fails the capture");

        assert!(
            error
                .to_string()
                .contains("reserving the windowed FrameTimings record buffer"),
            "{error:#}"
        );
        assert!(stop.load(Ordering::Acquire));
        assert_eq!(close_calls, 1);
        assert!(reader.lock().is_none());
    }
}
