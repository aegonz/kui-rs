//! The renderer's timing-check workloads (`kui-render-bench ab`) on this
//! machine's GPU: in process, and through the binary the gate script runs.
//! Never skipped: the gate needs the adapter.

use std::process::Command;
use std::sync::Mutex;

use kui_render_bench::ab::compare::WorkloadRun;
use kui_render_bench::ab::{self, render};
use kui_render_bench::counters::{self, Counting};

#[global_allocator]
static ALLOCATOR: Counting = counters::counting();

/// The tests share the GPU.
static GPU: Mutex<()> = Mutex::new(());

fn check(runs: &[WorkloadRun], names: &[&str]) {
    let measured: Vec<&str> = runs.iter().map(|run| run.workload.as_str()).collect();
    assert_eq!(measured, names);
    for run in runs {
        assert_eq!((run.frames, run.published), (240, 240), "{run:?}");
        assert!(!run.advisory, "{run:?}");
        // wgpu allocates on every frame (38 times today): a count of zero
        // would mean the process counter is not counting.
        assert!(run.thread_instructions > 0 && run.allocs > 0, "{run:?}");
    }
}

#[test]
fn a_render_run_reports_what_the_names_list() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let runs = ab::measure_workloads(&render::TOOL, &["render/".to_owned()]).unwrap();
    check(&runs, &["render/rrect_tick", "render/lines_tick"]);
}

#[test]
fn the_binary_lists_and_measures_the_render_workloads() {
    let exe = env!("CARGO_BIN_EXE_kui-render-bench");
    let list = Command::new(exe).args(["ab", "list"]).output().unwrap();
    assert!(list.status.success(), "{list:?}");
    assert_eq!(
        String::from_utf8_lossy(&list.stdout),
        "render/rrect_tick\nrender/lines_tick\n"
    );
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let output = Command::new(exe)
        .args(["ab", "run", "--workload", "render/lines_tick"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let runs: Vec<WorkloadRun> = serde_json::from_slice(&output.stdout).unwrap();
    check(&runs, &["render/lines_tick"]);
    // A selector that matches nothing is refused, not an empty pass.
    let none = Command::new(exe)
        .args(["ab", "run", "--workload", "grid/"])
        .output()
        .unwrap();
    assert_eq!(none.status.code(), Some(2), "{none:?}");
}
