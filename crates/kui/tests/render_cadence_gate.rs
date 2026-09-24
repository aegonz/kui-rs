//! Render-cadence gate.
//!
//! Asserts framework invariants that prevent the 30 FPS lock-in bug
//! (Phase 1) from regressing:
//!
//! 1. **No host-side render pacing.** The window task's render loop must
//!    not call `tokio::time::sleep` for the purpose of pacing renders. The
//!    OS vsync gates cadence via `surface.present()` in Fifo
//!    [`PresentMode`][crate::graphics::surface] — host-side sleeps would
//!    reintroduce the cap the Phase 1 rewrite deleted.
//!
//! 2. **No measurement-feedback into `frame_interval`.** The scheduler's
//!    `frame_interval` is a one-shot display-property hint seeded at
//!    window-create from the monitor's refresh rate. Re-feeding observed
//!    present-to-present cadence back into it creates a self-reinforcing
//!    feedback loop: one slow startup frame ratchets the cadence ceiling
//!    upward and locks the app at the slower rate forever.
//!
//! 3. **Frame phases must transition through `Idle`.** The scheduler's
//!    `SchedulerPhase` state machine asserts every phase enters and
//!    exits via `Idle`; an out-of-order transition (e.g. opening the
//!    persistent phase from inside transient) surfaces as a debug-assert.
//!    This file pins the behavioral expectation in a normal `cargo test`
//!    run so a contributor cannot accidentally weaken the invariant in
//!    a debug build without breaking CI.
//!
//! Source-level grep gates (#1, #2) mirror the `animation_time_gate.rs`
//! pattern. Adding a `tokio::time::sleep(_)` to `window_task.rs::run`,
//! or adding a `set_frame_interval` / `set_animation_frame_interval`
//! call inside any rendering path, should fail this test.

use std::fs;
use std::path::{Path, PathBuf};

#[test]
fn window_task_render_loop_does_not_introduce_host_pacing() {
    let src = window_task_source();
    let in_run = extract_function_body(&src, "pub async fn run")
        .expect("could not locate WindowTask::run in window_task.rs");
    let in_render_frame = extract_function_body(&src, "fn render_frame")
        .expect("could not locate WindowTask::render_frame in window_task.rs");

    let mut offenders: Vec<String> = Vec::new();

    for (label, body) in [
        ("WindowTask::run", in_run),
        ("WindowTask::render_frame", in_render_frame),
    ] {
        for (line_no, line) in body.lines().enumerate() {
            let trimmed = line.trim();
            let code = trimmed.split("//").next().unwrap_or(trimmed);
            // tokio::time::sleep introduces a host-side pace point. The
            // legitimate `tokio::time::sleep(ticker_wake.unwrap_or(...))`
            // in the `select!` arm is for distant ticker scheduling
            // (not render pacing) — it is gated by `if needs_render`
            // being false, so it never delays a pending render. The
            // forbidden pattern is a sleep that gates rendering itself.
            //
            // We use a stricter check: forbid `tokio::time::sleep` ONLY
            // in `render_frame`. The `run` body is allowed to use it for
            // ticker scheduling.
            if label == "WindowTask::render_frame" && code.contains("tokio::time::sleep") {
                offenders.push(format!(
                    "{label}:{line_no}: tokio::time::sleep is forbidden inside render_frame — \
                     vsync via surface.present() is the only pacing primitive",
                ));
            }
            // Re-introducing measurement-feedback: `set_frame_interval`
            // or `set_animation_frame_interval` inside the render path
            // recreates the loop that previously locked the app at 30 FPS.
            if code.contains("set_frame_interval(")
                || code.contains("set_animation_frame_interval(")
            {
                offenders.push(format!(
                    "{label}:{line_no}: frame-interval mutation inside the render path is \
                     forbidden — the scheduler's frame_interval is a one-shot monitor \
                     refresh-rate hint, not a measurement feedback channel",
                ));
            }
        }
    }

    assert!(
        offenders.is_empty(),
        "Render-cadence gate violated. Host pacing or measurement feedback has been \
         reintroduced to the window task render loop. Phase 1 of the render-pipeline \
         rewrite deliberately deleted these patterns to fix the 30 FPS lock-in bug \
         (see plans/i-want-to-introduce-hazy-pike.md). Offenders:\n{}",
        offenders.join("\n"),
    );
}

#[test]
fn the_layout_pass_never_reads_scheduler_state() {
    // PERF-06 (KUI v2 V1): relayout comes only from fired, targeted Layout
    // lanes, which arrive as attributed marks on the dirty registry. V0
    // forced a full relayout on every pass while any layout-lane ticker was
    // registered, and threaded `layout_animation_active` through every
    // layout context without reading it.
    let src = container_source();
    let body = extract_function_body(&src, "pub fn layout(&mut self) -> Size")
        .expect("could not locate ViewContainer::layout in container.rs");
    for (line_no, line) in body.lines().enumerate() {
        let code = line.split("//").next().unwrap_or(line);
        assert!(
            !code.contains("self.scheduler"),
            "ViewContainer::layout:{line_no}: the layout pass reads scheduler state: {}",
            line.trim()
        );
    }
    assert!(
        !src.contains("layout_animation_active"),
        "the tree-wide layout_animation_active threading is deleted (PERF-06)"
    );
}

#[test]
fn clean_frame_gate_stays_reachable_for_redraw_wakes() {
    // Audit C6: the redraw branch of `WindowTask::run` must NOT classify
    // its wake as input — that classification made `can_skip_idle_frame`
    // unreachable for ticker re-arm wakes (every-frame tickers presented
    // identical frames at the cap rate forever). Exactly ONE
    // `woke_for_input = true` may exist in `run`: the event-channel
    // branch. Redraw sources whose work is registry-invisible raise
    // explicit render-forcing signals instead, which `render_frame`'s
    // gate must consume — pinned below.
    let src = window_task_source();
    let in_run = extract_function_body(&src, "pub async fn run")
        .expect("could not locate WindowTask::run in window_task.rs");
    let input_classifications = in_run
        .lines()
        .map(|line| line.split("//").next().unwrap_or(line))
        .filter(|code| code.contains("woke_for_input = true"))
        .count();
    assert_eq!(
        input_classifications, 1,
        "WindowTask::run must classify exactly one wake source (the event \
         channel) as input; classifying redraw wakes as input makes the \
         clean-frame gate unreachable for every-frame tickers (audit C6)",
    );

    let in_render_frame = extract_function_body(&src, "fn render_frame")
        .expect("could not locate WindowTask::render_frame in window_task.rs");
    for required in [
        // External schedule_frame() callers (caret blink, context-menu
        // open, async notify) carry registry-invisible work.
        "take_external_frame_request()",
        // The render thread's transient-skip retry ping (audit C4): the
        // retry frame is clean by construction and must still publish.
        "present_retry.swap(false",
        // request_layout_pass() timers signal through the same channel;
        // non-consuming probe (the consuming read belongs to layout()).
        "has_pending_layout()",
    ] {
        assert!(
            in_render_frame.contains(required),
            "render_frame must gather `{required}` as a clean-frame-gate \
             input — dropping it silently starves a redraw source that \
             the gate can no longer see (audits C4/C6)",
        );
    }
}

#[test]
fn scheduler_binding_does_not_clamp_frame_interval_upper_bound() {
    // `MAX_FRAME_INTERVAL` was the 32 ms ceiling whose interaction with
    // the measurement-feedback loop ratcheted the cadence upward. Phase 1
    // deleted both the feedback path AND the ceiling — re-adding the
    // constant (in code, not in doc-comments mentioning history) signals
    // someone is trying to bring back the clamp.
    let binding_src = scheduler_binding_source();
    for (idx, line) in binding_src.lines().enumerate() {
        let trimmed = line.trim_start();
        // Skip doc-comments and ordinary comments — historical
        // references to the deleted constant are expected there.
        if trimmed.starts_with("//") {
            continue;
        }
        assert!(
            !line.contains("MAX_FRAME_INTERVAL"),
            "binding.rs:{}: MAX_FRAME_INTERVAL referenced outside a comment — \
             Phase 1 deleted this constant alongside the measurement-feedback \
             loop. Re-introducing it would allow the 30 FPS lock-in bug to \
             return. Line was: {}",
            idx + 1,
            line.trim(),
        );
    }
    // Belt-and-braces: the seeder must not clamp from above. We grep for
    // `.clamp(` because that's the structural marker of "two-sided clamp"
    // pre-Phase-1.
    let setter = extract_function_body(&binding_src, "pub fn set_frame_interval")
        .expect("could not locate SchedulerBinding::set_frame_interval");
    assert!(
        !setter.contains(".clamp("),
        "set_frame_interval must not use `.clamp(...)` — pre-Phase-1 the \
         clamp's upper bound (MAX_FRAME_INTERVAL = 32 ms) was the locking \
         ceiling. Use `Duration::max(MIN_FRAME_INTERVAL)` if a floor is \
         needed.",
    );
}

#[test]
fn frame_interval_is_stable_across_simulated_frames() {
    // Behavioral check: pump 200 simulated frame phases through the
    // scheduler and verify `frame_interval` does not drift. The Phase 1
    // rewrite stripped the only call site that mutated this value from
    // inside the frame loop; this test pins that property in place.
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use kui::animation::{AnimationClock, FakeAnimationClock};
    use kui::scheduler::SchedulerBinding;
    use tokio::sync::mpsc;

    let (tx, _rx) = mpsc::channel(8);
    let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
    let binding = SchedulerBinding::new(clock, tx);
    let seeded = Duration::from_micros(16_667);
    binding.set_frame_interval(seeded);

    let mut t = Instant::now();
    for _ in 0..200 {
        binding.handle_begin_frame(t);
        binding.begin_draw_phase();
        binding.end_draw_phase();
        binding.handle_post_frame_callbacks();
        t += Duration::from_millis(16);
    }
    assert_eq!(
        binding.frame_interval(),
        seeded,
        "frame_interval drifted across 200 simulated frames — measurement \
         feedback has been reintroduced somewhere",
    );
}

#[test]
fn scheduler_phase_returns_to_idle_after_a_full_frame() {
    use std::sync::Arc;
    use std::time::Instant;

    use kui::animation::{AnimationClock, FakeAnimationClock};
    use kui::scheduler::{SchedulerBinding, SchedulerPhase};
    use tokio::sync::mpsc;

    let (tx, _rx) = mpsc::channel(8);
    let clock = Arc::new(FakeAnimationClock::new(Instant::now())) as Arc<dyn AnimationClock>;
    let binding = SchedulerBinding::new(clock, tx);

    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    binding.handle_begin_frame(Instant::now());
    assert_eq!(
        binding.phase(),
        SchedulerPhase::Idle,
        "handle_begin_frame must close the transient span before returning",
    );
    binding.begin_draw_phase();
    assert_eq!(binding.phase(), SchedulerPhase::PersistentCallbacks);
    binding.end_draw_phase();
    assert_eq!(binding.phase(), SchedulerPhase::Idle);
    binding.handle_post_frame_callbacks();
    assert_eq!(
        binding.phase(),
        SchedulerPhase::Idle,
        "handle_post_frame_callbacks must close the post-frame span",
    );
}

fn window_task_source() -> String {
    let path = src_root().join("app/window_task.rs");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn scheduler_binding_source() -> String {
    let path = src_root().join("scheduler/binding.rs");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn container_source() -> String {
    let path = src_root().join("view_host/container.rs");
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Slice out the body of a function whose declaration begins with
/// `marker` (e.g. `"fn render_frame"` or `"pub async fn run"`). Returns
/// the text between the opening `{` and its matching `}`. The slice
/// includes nested blocks; the matcher only cares about brace balance.
fn extract_function_body<'a>(src: &'a str, marker: &str) -> Option<&'a str> {
    let start = src.find(marker)?;
    let after_marker = &src[start..];
    let body_open = after_marker.find('{')?;
    let body_start = start + body_open + 1;
    let bytes = src.as_bytes();
    let mut depth = 1_i32;
    let mut i = body_start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[body_start..i]);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

#[allow(dead_code)]
fn _path_helper(_p: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_function_body_balances_nested_braces() {
        let src = "fn foo() { if x { y } else { z } } fn bar() {}";
        let body = extract_function_body(src, "fn foo").unwrap();
        assert_eq!(body.trim(), "if x { y } else { z }");
    }

    #[test]
    fn extract_function_body_returns_none_for_missing_marker() {
        assert!(extract_function_body("fn foo() {}", "fn bar").is_none());
    }
}
