//! Render-cadence gate (KUI v2 V1; P8 grep gates for the loop-input plan).
//!
//! V1 replaced V0's end-of-frame pacer with link-driven production: a
//! `kui_frame::FrameScheduler` on the process `LinkThread`, woken through the
//! window's `WakeSlot`. These greps make the replacement mechanical:
//!
//! 1. `WindowTask::run` samples its clock exactly once per iteration and
//!    never calls `Instant::now()` itself.
//! 2. No deleted pacer symbol survives in `crates/kui/src` or `crates/kui-host/src`.
//! 3. The scheduler binding sends no re-arm: no channel, and one wake site.
//! 4. Nothing on the frame path waits on a tokio timer (whole-ms rounding).
//! 5. The frame step never writes the refresh period (the Phase 1 30 FPS
//!    lock-in feedback loop stays gone).
//! 6. The layout pass never reads scheduler state (PERF-06, demand-api's
//!    gate, kept through the rewrite).
//! 7. Nothing on the frame path awaits or selects: the loop runs on the
//!    window's UI thread (MOD-01). The `tokio::` needle is a coarse net for
//!    waits and spawns; the window channel's `TryRecvError` is tokio's,
//!    re-exported through `crate::event`, and never waits.
//!
//! Every gate reads production code only: `//` comments, each file's
//! `#[cfg(test)] mod tests` onward, and unit-test files (`tests.rs`, and
//! `tests/` directories under `src`) are ignored.

use std::fs;
use std::path::{Path, PathBuf};

const DELETED_PACER_SYMBOLS: &[&str] = &[
    "may_render",
    "produce_wake",
    "initial_frame_interval",
    "last_frame_at",
    "fresh_pointer_input",
    "has_scheduled_frame",
    "schedule_tick_frame",
    "redraw_rx",
    "redraw_tx",
    "drain_pending_redraws",
    "can_skip_idle_frame",
    "run_step",
    "synthesized_produce",
];

#[test]
fn run_samples_the_clock_once_per_iteration() {
    let src = production(&src_root().join("app/window_task.rs"));
    let run = extract_function_body(&src, "pub fn run(mut self)")
        .expect("could not locate WindowTask::run in window_task.rs");
    assert_eq!(
        run.matches("self.clock.now()").count(),
        1,
        "WindowTask::run must take exactly one clock sample per iteration (V1-D08)"
    );
    assert!(
        !run.contains("Instant::now()"),
        "WindowTask::run must read time only through its injected Clock"
    );
    let binding = production(&src_root().join("scheduler/binding.rs"));
    let reclaim = extract_function_body(&binding, "pub(crate) fn reclaim")
        .expect("could not locate SchedulerBinding::reclaim");
    assert!(
        !reclaim.contains("clock.now()") && !reclaim.contains("shrink_idle_capacity"),
        "maintenance must neither sample the clock nor lock the graveyard for shrink per slot"
    );
    let wait = extract_function_body(run, "Decision::WaitUntil(at) =>")
        .expect("could not locate the WaitUntil arm");
    let idle = extract_function_body(wait, "if !self.scheduler.wants_link()")
        .expect("the WaitUntil arm must gate idle shrink on the stopped link");
    assert!(idle.contains("scheduler().shrink_idle_capacity(now)"));
    assert_eq!(
        wait.matches("scheduler().shrink_idle_capacity(now)")
            .count(),
        1
    );
}

#[test]
fn the_frame_reclaim_guard_borrows_the_existing_shutdown_owner() {
    let src = production(&src_root().join("app/window_task.rs"));
    let produce = extract_function_body(&src, "fn produce(").expect("WindowTask::produce");
    assert!(
        !produce.contains("Arc::clone"),
        "frame reclamation must borrow its existing owner"
    );
    assert!(produce.contains("self._registry_shutdown.0.defer_reclaim()"));
}

#[test]
fn no_deleted_pacer_symbol_survives() {
    let mut offenders = Vec::new();
    // The window host's files live in `kui-host` beside this crate.
    let host = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../kui-host/src");
    for path in rust_files(&src_root()).into_iter().chain(rust_files(&host)) {
        let src = production(&path);
        for (line_no, line) in src.lines().enumerate() {
            for symbol in DELETED_PACER_SYMBOLS {
                if contains_word(line, symbol) {
                    offenders.push(format!("{}:{}: {symbol}", path.display(), line_no + 1));
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "V0 pacer symbols are deleted in V1 (loop-input plan):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn the_scheduler_binding_sends_no_rearm() {
    for file in ["scheduler/binding.rs", "scheduler/redraw_signal.rs"] {
        let src = production(&src_root().join(file));
        for forbidden in ["mpsc", "try_send", "schedule_tick_frame", "fn end_frame"] {
            assert!(
                !src.contains(forbidden),
                "{file} must not contain `{forbidden}`"
            );
        }
    }
    let binding = production(&src_root().join("scheduler/binding.rs"));
    assert_eq!(
        binding.matches("wake.signal(").count(),
        1,
        "the frame-request entry is the binding's only wake site; a second one is a re-arm"
    );
}

#[test]
fn the_frame_path_waits_on_no_tokio_timer() {
    for file in ["app/window_task.rs", "app/frame_step.rs", "app/wake.rs"] {
        let src = production(&src_root().join(file));
        assert!(
            !src.contains("tokio::time"),
            "{file}: frame-path waits go through the link thread, never a tokio timer"
        );
    }
}

/// MOD-01: the window's loop runs on its own UI thread and parks on
/// its wake slot. Nothing on the frame path awaits or selects. The gate
/// forbids waits, not tokio types: the `tokio::` needle is a coarse net for
/// `yield_now`, `time::sleep`, `select!` and `spawn` written in these files.
/// The window channel's `TryRecvError` is still tokio's, re-exported through
/// `crate::event`, and `try_recv` never waits (it takes the queue's std
/// mutex); the channel's internal tokio `Notify` stays for the control
/// channel's async `recv`, which the loop never calls.
#[test]
fn the_frame_path_never_awaits() {
    for file in ["app/window_task.rs", "app/frame_step.rs", "app/wake.rs"] {
        let src = production(&src_root().join(file));
        for forbidden in ["tokio::", ".await", "async fn", "select!"] {
            assert!(
                !src.contains(forbidden),
                "{file}: the frame path runs on the UI thread and never awaits (`{forbidden}`)"
            );
        }
    }
}

#[test]
fn the_frame_step_never_writes_the_period() {
    let src = production(&src_root().join("app/frame_step.rs"));
    for forbidden in [
        "set_period(",
        "SchedulerEvent::Period",
        "set_frame_interval(",
    ] {
        assert!(
            !src.contains(forbidden),
            "frame_step.rs must not write the refresh period (`{forbidden}`)"
        );
    }
}

#[test]
fn the_layout_pass_never_reads_scheduler_state() {
    // PERF-06 (KUI v2 V1, demand-api): relayout comes only from fired,
    // targeted Layout lanes, which arrive as attributed marks on the dirty
    // registry. V0 forced a full relayout on every pass while any
    // layout-lane registration was live. The deleted-surface gate pins the
    // deletion of the flag that carried it.
    let src = production(&src_root().join("view_host/container.rs"));
    let body = extract_function_body(&src, "pub fn layout(&mut self) -> Size")
        .expect("could not locate ViewContainer::layout in container.rs");
    for (line_no, line) in body.lines().enumerate() {
        assert!(
            !line.contains("self.scheduler"),
            "ViewContainer::layout:{line_no}: the layout pass reads scheduler state: {}",
            line.trim()
        );
    }
}

fn src_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Production `.rs` files under `dir`. Unit-test files are skipped: a
/// `tests.rs` file or a `tests/` directory holds only a `#[cfg(test)]`
/// module's body, and the Task 7 codemod keeps test variable names such as
/// `redraw_tx`.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).unwrap_or_else(|e| panic!("read {}: {e}", dir.display())) {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "tests") {
                files.extend(rust_files(&path));
            }
        } else if path.extension().is_some_and(|ext| ext == "rs")
            && path.file_name().is_some_and(|name| name != "tests.rs")
        {
            files.push(path);
        }
    }
    files
}

/// The file's code up to its `#[cfg(test)] mod tests`, with `//` comments
/// removed.
fn production(path: &Path) -> String {
    let src = fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    let lines: Vec<&str> = src.lines().collect();
    let end = lines
        .windows(2)
        .position(|pair| {
            pair[0].trim() == "#[cfg(test)]" && pair[1].trim_start().starts_with("mod tests")
        })
        .unwrap_or(lines.len());
    lines[..end]
        .iter()
        .map(|line| line.split("//").next().unwrap_or(line))
        .collect::<Vec<_>>()
        .join("\n")
}

fn contains_word(line: &str, word: &str) -> bool {
    let is_ident = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
    })
}

/// The body of the function whose declaration starts with `marker`.
fn extract_function_body<'a>(src: &'a str, marker: &str) -> Option<&'a str> {
    let start = src.find(marker)?;
    let body_start = start + src[start..].find('{')? + 1;
    let bytes = src.as_bytes();
    let mut depth = 1_i32;
    for (offset, byte) in bytes[body_start..].iter().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&src[body_start..body_start + offset]);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_function_body_balances_nested_braces() {
        let src = "fn foo() { if x { y } else { z } } fn bar() {}";
        assert_eq!(
            extract_function_body(src, "fn foo").map(str::trim),
            Some("if x { y } else { z }")
        );
    }

    #[test]
    fn contains_word_respects_identifier_boundaries() {
        assert!(contains_word("let x = may_render(a);", "may_render"));
        assert!(!contains_word("let x = may_render_later;", "may_render"));
        assert!(!contains_word("fn dismay_render() {}", "may_render"));
    }
}
