//! H01 gate: background-only window commands complete on an idle host.
//!
//! Owner-run, because it opens windows. Keep hands off the mouse and
//! keyboard. Each command is issued from a background task after two quiet
//! seconds, so the winit host is parked when it arrives.
//! `cargo run --locked --release -p kui --example h01_idle_host` prints one
//! line per step and a verdict, then exits 0 (PASS) or 1 (FAIL). It exits 2,
//! before any step, when the environment has no `WindowController` or
//! runtime.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use kui::{
    App, Color, Reactive, ReactiveContext, RectView, WindowController, WindowError,
    WindowInstancePolicy, WindowOpenRequest, WindowOptions,
};

static STARTED: AtomicBool = AtomicBool::new(false);

/// Each command must complete within this bound on an idle host.
const DEADLINE: Duration = Duration::from_millis(250);

/// Quiet time before each command, so the host has parked.
const IDLE_GAP: Duration = Duration::from_secs(2);

type Timed<T> = Result<Result<T, WindowError>, tokio::time::error::Elapsed>;

fn main() {
    App::new()
        .window_scene("h01-anchor", WindowInstancePolicy::Singleton, |_session| {
            Reactive::scope(|ctx: &mut ReactiveContext<'_>| {
                if !STARTED.swap(true, Ordering::SeqCst) {
                    let controller = ctx.env::<WindowController>().cloned();
                    match (controller, ctx.runtime_context()) {
                        (Some(controller), Some(runtime)) => {
                            let _gate = runtime.spawn(run_gate(controller));
                        }
                        _ => {
                            println!("h01 verdict: FAIL (no WindowController or runtime in env)");
                            std::process::exit(2);
                        }
                    }
                }
                RectView::filled(Color::rgb(0x20, 0x20, 0x28))
            })
        })
        .window_scene("h01-probe", WindowInstancePolicy::Multiple, |_session| {
            RectView::filled(Color::rgb(0x28, 0x20, 0x20))
        })
        .open_initial_window(WindowOpenRequest::new(
            "h01-anchor",
            WindowOptions::new("H01 anchor"),
        ))
        .run();
}

async fn run_gate(controller: WindowController) {
    let mut failures = 0_u32;
    tokio::time::sleep(IDLE_GAP).await;
    let started = Instant::now();
    let request = WindowOpenRequest::new("h01-probe", WindowOptions::new("H01 probe"));
    let opened = tokio::time::timeout(DEADLINE, controller.open_window(request)).await;
    let handle = outcome("open", started, opened);
    failures += u32::from(handle.is_none());
    if let Some(handle) = handle {
        tokio::time::sleep(IDLE_GAP).await;
        let started = Instant::now();
        let focused = tokio::time::timeout(DEADLINE, handle.focus()).await;
        failures += u32::from(outcome("focus", started, focused).is_none());

        tokio::time::sleep(IDLE_GAP).await;
        let started = Instant::now();
        // RequestRedraw has no reply. The close queued behind it is drained
        // after it, so a close within the deadline shows both completed.
        let redraw = handle.request_redraw();
        let closed = tokio::time::timeout(DEADLINE, handle.close()).await;
        let closed = match redraw {
            Ok(()) => closed,
            Err(error) => Ok(Err(error)),
        };
        failures += u32::from(outcome("redraw+close", started, closed).is_none());
    }
    println!(
        "h01 verdict: {}",
        if failures == 0 { "PASS" } else { "FAIL" }
    );
    std::process::exit(i32::from(failures != 0));
}

fn outcome<T>(step: &str, started: Instant, result: Timed<T>) -> Option<T> {
    let ms = started.elapsed().as_secs_f64() * 1e3;
    match result {
        Ok(Ok(value)) => {
            println!("h01 {step}: ok in {ms:.1} ms");
            Some(value)
        }
        Ok(Err(error)) => {
            println!("h01 {step}: FAIL ({error:?}) after {ms:.1} ms");
            None
        }
        Err(_) => {
            println!(
                "h01 {step}: FAIL (no reply within {} ms)",
                DEADLINE.as_millis()
            );
            None
        }
    }
}
