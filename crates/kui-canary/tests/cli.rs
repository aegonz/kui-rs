//! The kui-canary binary: listing, T1 and cold-tier reports, refusals and report checks.
//!
//! RS-05 runs as fresh processes (`t1-cold` spawns hidden `t1-cold-child`
//! processes), so its tests run the binary twice over.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use kui_canary::report::{
    ColdSample, ColdTierReport, parse_canary_report, parse_cold_report, write_cold_report,
};
use kui_canary::scene::{ColdTransition, SceneId, Tier};
use kui_canary::t1_cold::{BUILT_TRANSITIONS, COLD_SAMPLE_PREFIX, parse_child_sample};
use kui_canary::t3::NO_WINDOWS_ENV;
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
        "canary_table_100k",
        "table_wheel",
        "tui_dense_live",
        // "B1 (" picks the dense_live script line: the scene line reads "B1 b1".
        "B1 (",
        "tui_chart_manipulation",
        // "B2 (" picks a chart script line: the scene line reads "B2 b2".
        "B2 (",
        "tui_replay_group",
        // "B3 (" picks the replay_group script line: the scene line reads "B3 b3".
        "B3 (",
        "tui_scrub_seek",
        // "B4 (" picks a scrub_seek script line: the scene line reads "B4 b4".
        "B4 (",
    ] {
        assert!(!line(built).contains(NOT_BUILT), "{built} marked unbuilt");
    }
    // "RS-06 (" picks the live_resize script line: the RS-06 scene line also
    // contains "live_resize".
    for unbuilt in ["replica_live_resize", "RS-06 ("] {
        assert!(line(unbuilt).contains(NOT_BUILT), "{unbuilt} not marked");
    }
    assert!(
        line("replica_cold_first_use").contains("t1-cold"),
        "RS-05 points at its process tier"
    );
    assert!(
        !line("cold_pipelines").contains(NOT_BUILT),
        "cold_pipelines is built"
    );
    for transition in ["first_bold_italic", "atlas_growth"] {
        assert!(
            !line(transition).contains(NOT_BUILT),
            "{transition} is built"
        );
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
    for scene in ["rs06", "rs01,rs04"] {
        let output = canary()
            .args(["t1", "--scene", scene, "--frames", "1", "--out-dir"])
            .arg(&dir)
            .output()
            .expect("run t1");
        assert_refused(&output, scene);
    }
    let rs05 = canary()
        .args(["t1", "--scene", "rs05", "--frames", "1", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t1");
    assert!(!rs05.status.success(), "RS-05 ran as a frame loop");
    let stderr = stderr_of(&rs05);
    assert!(
        stderr.contains("t1-cold"),
        "RS-05's refusal names its tier:\n{stderr}"
    );
    assert!(is_empty(&dir), "a refused selection still ran a scene");
}

#[test]
fn t2_is_refused() {
    let dir = scratch("cli-t2");
    let t2 = canary()
        .args(["t2", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t2");
    assert_refused(&t2, "t2");
    assert!(is_empty(&dir), "a refused tier wrote a report");
}

#[test]
fn an_unknown_transition_refuses_the_selection() {
    let dir = scratch("cli-cold-unknown");
    let output = canary()
        .args([
            "t1-cold",
            "--transition",
            "cold_pipelines,warp_drive",
            "--out-dir",
        ])
        .arg(&dir)
        .output()
        .expect("run t1-cold");
    assert!(!output.status.success());
    assert!(stderr_of(&output).contains("unknown transition `warp_drive`"));
    assert!(is_empty(&dir), "no child ran");
}

#[test]
fn t1_cold_writes_a_report_that_check_accepts() {
    let dir = scratch("cli-t1-cold");
    let output = canary()
        .args([
            "t1-cold",
            "--transition",
            "cold_pipelines",
            "--runs",
            "2",
            "--out-dir",
        ])
        .arg(&dir)
        .output()
        .expect("run t1-cold");
    assert!(output.status.success(), "{}", stderr_of(&output));
    let text = std::fs::read_to_string(dir.join("t1cold-cold_pipelines.json")).expect("report");
    let report = parse_cold_report(&text).expect("a valid cold report");
    assert_eq!(report.transition, ColdTransition::ColdPipelines);
    assert_eq!(report.runs, 2);
    assert!(report.total_ns.max > 0);
    let check = canary()
        .args(["check", "--dir"])
        .arg(&dir)
        .status()
        .expect("run check");
    assert!(check.success());
}

#[test]
fn t1_cold_all_runs_only_the_built_transitions() {
    let dir = scratch("cli-t1-cold-all");
    let output = canary()
        .args(["t1-cold", "--transition", "all", "--runs", "1", "--out-dir"])
        .arg(&dir)
        .output()
        .expect("run t1-cold");
    assert!(output.status.success(), "{}", stderr_of(&output));
    let mut written: Vec<String> = std::fs::read_dir(&dir)
        .expect("scratch dir")
        .map(|entry| {
            entry
                .expect("a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    written.sort_unstable();
    let mut built: Vec<String> = BUILT_TRANSITIONS
        .iter()
        .map(|transition| format!("t1cold-{}.json", transition.name()))
        .collect();
    built.sort_unstable();
    assert!(
        built.contains(&"t1cold-cold_pipelines.json".to_owned()),
        "{built:?}"
    );
    assert_eq!(written, built, "one report per built transition, no other");
}

#[test]
fn the_cold_child_prints_one_tagged_sample() {
    let output = canary()
        .args(["t1-cold-child", "--transition", "cold_pipelines"])
        .output()
        .expect("run the child");
    assert!(output.status.success(), "{}", stderr_of(&output));
    let stdout = String::from_utf8(output.stdout).expect("utf-8");
    let tagged = stdout
        .lines()
        .filter(|line| line.starts_with(COLD_SAMPLE_PREFIX))
        .count();
    assert_eq!(tagged, 1, "{stdout}");
    let sample = parse_child_sample(&stdout).expect("a sample");
    assert_eq!(sample.transition, ColdTransition::ColdPipelines);
}

#[test]
fn t3_refuses_a_script_on_an_unbuilt_scene_before_opening_a_window() {
    let dir = scratch("cli-t3-unbuilt");
    let output = canary()
        .args(["t3", "--script", "live_resize", "--out-dir"])
        .arg(&dir)
        .env(NO_WINDOWS_ENV, "1")
        .output()
        .expect("run t3");
    assert_refused(&output, "t3 live_resize");
    assert!(is_empty(&dir), "a refused script wrote a report");
}

/// `NO_WINDOWS_ENV` keeps this run from opening a window if the rate check
/// is lost, whether or not `table_wheel`'s scene is built.
#[test]
fn t3_refuses_a_display_move_between_equal_rates_before_opening_a_window() {
    let dir = scratch("cli-t3-move");
    let output = canary()
        .args(["t3", "--script", "table_wheel"])
        .args(["--refresh-hz", "75", "--expect-move-to", "75", "--out-dir"])
        .arg(&dir)
        .env(NO_WINDOWS_ENV, "1")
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

/// `crosshair_1000` runs on a built scene, so only the variable stands
/// between this test and a window: with the guard lost, the run opens a
/// window for one second and this test fails on its success.
#[test]
fn t3_stops_before_the_first_window_when_asked() {
    let dir = scratch("cli-t3-no-windows");
    let output = canary()
        .args(["t3", "--script", "crosshair_1000"])
        .args(["--seconds", "1", "--out-dir"])
        .arg(&dir)
        .env(NO_WINDOWS_ENV, "1")
        .output()
        .expect("run t3");
    assert!(!output.status.success(), "t3 ran with {NO_WINDOWS_ENV} set");
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains(NO_WINDOWS_ENV),
        "the guard's refusal is missing from:\n{stderr}"
    );
    assert!(is_empty(&dir), "a stopped run wrote a report");
}

/// `--display` and `--frames-out` parse, and a run stopped before its
/// first window writes neither a report nor a frame log.
#[test]
fn t3_takes_a_display_and_a_frame_log_and_writes_nothing_when_stopped() {
    let dir = scratch("cli-t3-display");
    let frames = dir.join("frames.json");
    let output = canary()
        .args(["t3", "--script", "crosshair_120", "--display", "2"])
        .arg("--frames-out")
        .arg(&frames)
        .args(["--seconds", "1", "--out-dir"])
        .arg(&dir)
        .env(NO_WINDOWS_ENV, "1")
        .output()
        .expect("run t3");
    assert!(!output.status.success(), "t3 ran with {NO_WINDOWS_ENV} set");
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains(NO_WINDOWS_ENV),
        "the options parsed and the guard refused:\n{stderr}"
    );
    assert!(
        is_empty(&dir),
        "a stopped run wrote a report or a frame log"
    );
}

/// `--display` takes a UUID and `--plant` a stage and a delay; a name or a
/// stage that takes no plant is refused before the run starts.
#[test]
fn t3_takes_a_display_uuid_and_a_plant_and_refuses_bad_ones() {
    let dir = scratch("cli-t3-plant");
    let run = |args: &[&str]| {
        canary()
            .args(["t3", "--script", "crosshair_120", "--seconds", "1"])
            .args(args)
            .arg("--out-dir")
            .arg(&dir)
            .env(NO_WINDOWS_ENV, "1")
            .output()
            .expect("run t3")
    };
    let parsed = run(&[
        "--display",
        "37D8832A-2D66-02CA-B9F7-8F30A301B230",
        "--plant",
        "drawing_work=2000",
    ]);
    assert!(
        stderr_of(&parsed).contains(NO_WINDOWS_ENV),
        "the options parsed and the guard refused:\n{}",
        stderr_of(&parsed)
    );
    let named = run(&["--display", "DELL"]);
    assert!(
        stderr_of(&named).contains("neither a display id nor a display UUID"),
        "{}",
        stderr_of(&named)
    );
    let handoff = run(&["--plant", "handoff=2000"]);
    assert!(
        stderr_of(&handoff).contains("takes no plant"),
        "{}",
        stderr_of(&handoff)
    );
    assert!(is_empty(&dir), "a refused run wrote a report");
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
            frame_path_compiles: 0,
            worker_compiles: 0,
            ui_thread_scans: 0,
            render_thread_scans: 0,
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
