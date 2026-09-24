//! The kui-canary binary: listing, T1 reports, slim-canary refusals and report checks.
//!
//! The slim canary builds RS-01 to RS-03 only, so the plan's fresh-process
//! cold-tier test (RS-05) becomes a refusal test, a short RS-01 T1 run gives
//! `check` a real run report, and a library-written cold-tier report covers
//! `check`'s cold-tier path.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kui_canary::report::{ColdSample, ColdTierReport, parse_canary_report, write_cold_report};
use kui_canary::scene::{ColdTransition, SceneId, Tier};
use kui_canary::weights::ReplicaWeights;
use kui_perf_harness::ReportContext;
use kui_perf_schema::DriverMode;

/// The refusal every unbuilt scene, script and tier prints.
const NOT_BUILT: &str = "not built in the slim canary";

fn canary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kui-canary"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("{name}-{}", std::process::id()));
    // A reused pid must not inherit an older run's reports.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_refused(output: &Output, what: &str) {
    assert!(!output.status.success(), "{what} succeeded");
    let stderr = stderr_of(output);
    assert!(
        stderr.contains(NOT_BUILT),
        "{what}: refusal missing from:\n{stderr}"
    );
}

fn is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir)
        .expect("scratch dir")
        .next()
        .is_none()
}

#[test]
fn list_prints_every_scene_script_and_transition() {
    let output = canary().arg("list").output().expect("run kui-canary");
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    for needle in [
        "RS-01",
        "RS-08",
        "crosshair_1000",
        "sparse_feed_30hz",
        "atlas_growth",
    ] {
        assert!(stdout.contains(needle), "{needle} missing from:\n{stdout}");
    }
    let line = |needle: &str| {
        stdout
            .lines()
            .find(|line| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing from:\n{stdout}"))
    };
    for built in [
        "replica_charts_live",
        "replica_idle_spinner",
        "crosshair_1000",
    ] {
        assert!(!line(built).contains(NOT_BUILT), "{built} marked unbuilt");
    }
    for unbuilt in ["canary_table_100k", "replica_cold_first_use", "table_wheel"] {
        assert!(line(unbuilt).contains(NOT_BUILT), "{unbuilt} not marked");
    }
}

#[test]
fn t1_writes_a_report_that_check_accepts() {
    let dir = scratch("cli-t1");
    let status = canary()
        .args(["t1", "--scene", "rs01", "--frames", "30", "--out-dir"])
        .arg(&dir)
        .status()
        .expect("run t1");
    assert!(status.success());
    let text = std::fs::read_to_string(dir.join("t1-rs01.json")).expect("report");
    let report = parse_canary_report(&text).expect("valid report");
    assert_eq!(report.scene, SceneId::Rs01);
    assert_eq!(report.tier, Tier::T1);
    let frames: u64 = report.classes.iter().map(|class| class.frames).sum();
    assert_eq!(frames, 30, "--frames overrides the scene's frame count");
    let check = canary()
        .args(["check", "--dir"])
        .arg(&dir)
        .status()
        .expect("run check");
    assert!(check.success());
}

#[test]
fn t1_refuses_scenes_the_slim_canary_does_not_build() {
    let dir = scratch("cli-t1-unbuilt");
    for scene in ["rs05", "rs07", "rs01,rs04"] {
        let output = canary()
            .args(["t1", "--scene", scene, "--frames", "1", "--out-dir"])
            .arg(&dir)
            .output()
            .expect("run t1");
        assert_refused(&output, scene);
    }
    assert!(is_empty(&dir), "a refused selection still ran a scene");
}

#[test]
fn the_cold_tier_and_t2_are_not_built_in_the_slim_canary() {
    let dir = scratch("cli-cold");
    let cold = canary()
        .args([
            "t1-cold",
            "--transition",
            "cjk_symbol_switch",
            "--runs",
            "2",
            "--out-dir",
        ])
        .arg(&dir)
        .output()
        .expect("run t1-cold");
    assert_refused(&cold, "t1-cold");
    let t2 = canary()
        .args(["t2", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t2");
    assert_refused(&t2, "t2");
    assert!(is_empty(&dir), "a refused tier wrote a report");
}

#[test]
fn t3_refuses_a_script_on_an_unbuilt_scene_before_opening_a_window() {
    let dir = scratch("cli-t3-unbuilt");
    let output = canary()
        .args(["t3", "--script", "table_wheel", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t3");
    assert_refused(&output, "t3 table_wheel");
    assert!(is_empty(&dir), "a refused script wrote a report");
}

#[test]
fn check_accepts_a_cold_tier_report() {
    let dir = scratch("cli-cold-check");
    let transition = ColdTransition::CjkSymbolSwitch;
    let samples: Vec<ColdSample> = [6_000_000, 6_200_000]
        .into_iter()
        .map(|total_ns| ColdSample {
            transition,
            ui_ns: total_ns / 2,
            render_ns: total_ns / 2,
            total_ns,
        })
        .collect();
    let identity = ReportContext::detect("cli_cold_check", DriverMode::Offscreen, 2.0).identity;
    let report =
        ColdTierReport::from_samples(transition, identity, ReplicaWeights::calibrated(), &samples)
            .expect("two samples");
    write_cold_report(&dir.join("t1cold-cjk_symbol_switch.json"), &report).expect("write");
    let check = canary()
        .args(["check", "--dir"])
        .arg(&dir)
        .status()
        .expect("run check");
    assert!(check.success());
}

#[test]
fn check_rejects_an_invalid_report() {
    let dir = scratch("cli-invalid");
    std::fs::write(dir.join("t1-rs01.json"), "{}").expect("write");
    let status = canary()
        .args(["check", "--dir"])
        .arg(&dir)
        .status()
        .expect("run check");
    assert!(!status.success());
}

#[test]
fn check_rejects_a_directory_without_reports() {
    let dir = scratch("cli-empty");
    let status = canary()
        .args(["check", "--dir"])
        .arg(&dir)
        .status()
        .expect("run check");
    assert!(!status.success());
}
