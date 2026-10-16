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

/// A run whose stderr is redirected logs plain text, so a log line's fields
/// read in the file as they print (the T3 schedule looks for
/// `kind=CvDisplayLink` in a `.out` file).
#[test]
fn a_redirected_run_logs_no_terminal_escapes() {
    let dir = scratch("cli-plain-log");
    let output = canary()
        .env("RUST_LOG", "info")
        .env_remove("NO_COLOR")
        .args(["t1", "--scene", "rs01", "--frames", "1", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t1");
    let stderr = stderr_of(&output);
    assert!(output.status.success(), "{stderr}");
    assert!(
        !stderr.contains('\u{1b}'),
        "terminal escapes in a redirected log: {stderr:?}"
    );
    // The offscreen harness logs its start at info level, which a release
    // build compiles out.
    if cfg!(debug_assertions) {
        assert!(
            stderr.contains("frames=1"),
            "the run logged a field:\n{stderr}"
        );
    }
}

/// A run on a terminal logs in colour unless `NO_COLOR` is set to a
/// non-empty value (<https://no-color.org>). `script` gives the run a
/// terminal, and the coloured runs show that it is one.
#[cfg(target_os = "macos")]
#[test]
fn a_terminal_run_honours_no_color() {
    // The offscreen harness logs its start at info level, which a release
    // build compiles out, so a release run has no log to colour.
    if !cfg!(debug_assertions) {
        return;
    }
    let on_terminal = |name: &str, no_color: Option<&str>| {
        let dir = scratch(name);
        let mut script = Command::new("/usr/bin/script");
        script
            .args(["-q", "/dev/null", env!("CARGO_BIN_EXE_kui-canary")])
            .args(["t1", "--scene", "rs01", "--frames", "1", "--out-dir"])
            .arg(&dir)
            .env("RUST_LOG", "info");
        match no_color {
            Some(value) => script.env("NO_COLOR", value),
            None => script.env_remove("NO_COLOR"),
        };
        let output = script.output().expect("run t1 on a terminal");
        // `script` relays the terminal, the run's stderr included, on its
        // own stdout.
        let log = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{log}");
        assert!(log.contains("frames"), "the run logged a field:\n{log}");
        log
    };
    for (name, no_color) in [("cli-tty-log", None), ("cli-tty-empty-no-color", Some(""))] {
        let log = on_terminal(name, no_color);
        assert!(
            log.contains('\u{1b}'),
            "NO_COLOR={no_color:?}: a terminal run logs in colour: {log:?}"
        );
    }
    let log = on_terminal("cli-tty-no-color", Some("1"));
    assert!(
        !log.contains('\u{1b}'),
        "terminal escapes with NO_COLOR set: {log:?}"
    );
    assert!(log.contains("frames=1"), "the run logged a field:\n{log}");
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

/// The script is one the slim canary does not build, so this run opens no
/// window even if the rate check is lost: the script's refusal follows it.
#[test]
fn t3_refuses_a_display_move_between_equal_rates_before_opening_a_window() {
    let dir = scratch("cli-t3-move");
    let output = canary()
        .args(["t3", "--script", "table_wheel"])
        .args(["--refresh-hz", "75", "--expect-move-to", "75", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t3");
    assert!(!output.status.success(), "a move between equal rates ran");
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("--expect-move-to 75 equals --refresh-hz"),
        "the rate refusal is missing from:\n{stderr}"
    );
    assert!(is_empty(&dir), "a refused move wrote a report");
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
