//! The binary is headless and fails loudly: no window, no adapter, bad
//! arguments, and the advisory comparison.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

/// Run the binary. A `run` skips the preflight unless the test names it:
/// these tests time nothing a busy GPU could spoil, and a locked screen
/// must not fail them.
fn bench(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kui-render-bench"));
    command.args(args);
    if args.first() == Some(&"run") && !args.contains(&"--preflight") {
        command.args(["--preflight", "off"]);
    }
    command.env_remove("KUI_RENDER_NO_GPU_OK");
    command.env_remove("KUI_RENDER_FORCE_NO_ADAPTER");
    command.env_remove("KUI_RENDER_FORCE_NO_TIMESTAMPS");
    command.env_remove("KUI_RENDER_FORCE_PREFLIGHT");
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().expect("run kui-render-bench")
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("kui-render-bench-headless");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let path = dir.join(name);
    let _ = std::fs::remove_file(&path);
    path
}

#[test]
fn no_adapter_exit_code() {
    let json = scratch("no-adapter.json");
    let json_arg = json.to_str().expect("utf-8 path");
    let args = ["run", "--scene", "synthetic/clear", "--json-out", json_arg];
    let out = bench(&args, &[("KUI_RENDER_FORCE_NO_ADAPTER", "1")]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("NO GPU ADAPTER: GPU rows not measured"),
        "{stderr}"
    );
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&json).expect("report"))
        .expect("JSON report");
    assert!(
        report["banner"]
            .as_str()
            .is_some_and(|b| b.starts_with("NO GPU ADAPTER"))
    );
    assert_eq!(
        report["runs"].as_array().map(Vec::len),
        Some(0),
        "no GPU rows"
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).is_empty(),
        "no rows printed"
    );

    let ok = bench(
        &args,
        &[
            ("KUI_RENDER_FORCE_NO_ADAPTER", "1"),
            ("KUI_RENDER_NO_GPU_OK", "1"),
        ],
    );
    assert_eq!(ok.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&ok.stderr).contains("NO GPU ADAPTER"));
}

#[test]
fn no_timestamps_exit_code() {
    for mode in ["wait", "free"] {
        let json = scratch(&format!("no-timestamps-{mode}.json"));
        let json_arg = json.to_str().expect("utf-8 path");
        let args = [
            "run",
            "--scene",
            "synthetic/clear",
            "--frames",
            "20",
            "--warmup",
            "4",
            "--mode",
            mode,
            "--no-probe",
            "--json-out",
            json_arg,
        ];
        let out = bench(&args, &[("KUI_RENDER_FORCE_NO_TIMESTAMPS", "1")]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        if stderr.contains("NO GPU ADAPTER") {
            eprintln!("skipped: no adapter");
            return;
        }
        assert_eq!(out.status.code(), Some(3), "{mode}: {stderr}");
        assert!(stderr.contains("NO TIMESTAMP_QUERY"), "{stderr}");
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
        for run in report["runs"].as_array().expect("runs") {
            assert!(run["gpu"].is_null(), "{mode}: no GPU rows");
            assert!(run["gpu_unmeasured"].is_string(), "{mode}");
            assert!(run["cpu_us"]["frame"]["n"].as_u64().is_some_and(|n| n > 0));
            assert_eq!(run["rendered"].as_u64(), Some(20), "{mode}");
        }
    }
    // Without timestamps the free mode still bounds the frames in flight: a
    // scene whose GPU time is far above its CPU time waits for its slots.
    let json = scratch("no-timestamps-bound.json");
    let args = [
        "run",
        "--scene",
        "synthetic/fill",
        "--pace",
        "back-to-back",
        "--frames",
        "60",
        "--warmup",
        "4",
        "--mode",
        "free",
        "--no-probe",
        "--json-out",
        json.to_str().expect("utf-8 path"),
    ];
    let out = bench(&args, &[("KUI_RENDER_FORCE_NO_TIMESTAMPS", "1")]);
    assert_eq!(out.status.code(), Some(3));
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
    let waits = report["runs"][0]["slot_waits"].as_u64();
    eprintln!("free mode without timestamps: slot_waits {waits:?} of 64 frames");
    assert!(waits.is_some_and(|w| w > 0), "{report}");
}

/// R1a's quad scenes run through the harness: every frame timed by the
/// harness's timestamps on the renderer's own pass, nothing allocated in the
/// renderer's own region, wgpu's allocations counted apart. Needs the Metal
/// adapter; never skipped.
#[test]
fn quad_scenes_are_timed_by_the_harness() {
    for (scene, mode) in [("quads/1k/tick", "wait"), ("quads/145k/tick", "free")] {
        let json = scratch(&format!("{}-{mode}.json", scene.replace('/', "-")));
        let args = [
            "run",
            "--scene",
            scene,
            "--pace",
            "back-to-back",
            "--frames",
            "60",
            "--warmup",
            "10",
            "--mode",
            mode,
            "--no-probe",
            "--json-out",
            json.to_str().expect("utf-8 path"),
        ];
        let out = bench(&args, &[]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(0), "{scene} {mode}: {stderr}");
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
        let run = &report["runs"][0];
        let gpu = &run["gpu"];
        assert_eq!(run["format"], "Bgra8UnormSrgb", "{run}");
        assert_eq!(run["rendered"].as_u64(), Some(60), "{run}");
        assert_eq!(gpu["frames_timed"].as_u64(), Some(60), "{run}");
        for fault in ["ts_degenerate", "ts_stale", "poll_errors"] {
            assert_eq!(gpu[fault].as_u64(), Some(0), "{fault}: {run}");
        }
        assert!(gpu["frame_ms"]["p50"].as_f64().is_some_and(|ms| ms > 0.0));
        assert_eq!(
            run["own"]["allocs_per_frame_max"].as_u64(),
            Some(0),
            "{run}"
        );
        assert!(
            run["wgpu"]["allocs_per_frame_mean"]
                .as_f64()
                .is_some_and(|n| n > 0.0),
            "the renderer's wgpu facade reaches the bench's allocator: {run}"
        );
        assert!(
            run["cpu_us"]["submit"].is_null(),
            "the renderer submits itself: {run}"
        );
        for phase in ["delta", "poll", "apply", "encode+submit"] {
            assert!(
                run["cpu_us"][phase]["n"].as_u64() == Some(60),
                "{phase}: {run}"
            );
        }
    }
    // kui-render draws only into its own sRGB target.
    let out = bench(
        &["run", "--scene", "quads/1k/static", "--format", "unorm"],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("sRGB retained target"));
    // Nor can the harness add a resolve to the renderer's own submit.
    let out = bench(
        &[
            "run",
            "--scene",
            "quads/1k/static",
            "--resolve",
            "same-submit",
        ],
        &[],
    );
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("submits itself"));
}

#[test]
fn refuses_a_window_and_bad_arguments_without_exit_code_two() {
    let out = bench(&["run", "--scene", "synthetic/clear", "--window"], &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("headless only"));
    // Exit code 2 means "no adapter": a usage error must not look like one.
    for args in [
        &["run"][..],
        &["run", "--scene", "synthetic/clear", "--frames", "x"],
        &["run", "--scene", "no/such-scene"],
        &["run", "--scene", "synthetic/clear", "--retained", "0x10"],
    ] {
        assert_eq!(bench(args, &[]).status.code(), Some(1), "{args:?}");
    }
    let list = bench(&["list"], &[]);
    assert_eq!(list.status.code(), Some(0));
    let names = String::from_utf8_lossy(&list.stdout);
    for name in [
        "synthetic/clear",
        "synthetic/fill",
        "synthetic/overrun",
        "quads/1k/static",
        "quads/1k/tick",
        "quads/145k/static",
        "quads/145k/tick",
        "quads_class_flip/145k/roam",
    ] {
        assert!(names.contains(name), "{names}");
    }
    // The chart rows are named now and refused until R6a builds them.
    for name in [
        "chart/zoom",
        "chart/pan_autoscale",
        "chart/pan_ring_60px",
        "chart/pan_positive",
    ] {
        assert!(
            names
                .lines()
                .any(|l| l.starts_with(name) && l.contains("pending (R6a)")),
            "{names}"
        );
        let out = bench(&["run", "--scene", name], &[]);
        assert_eq!(out.status.code(), Some(1), "{name}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("pending row"));
    }
}

#[test]
fn preflight_refuses_a_locked_screen_or_a_busy_gpu() {
    for (fake, why) in [("locked", "locked"), ("busy", "busy")] {
        let json = scratch(&format!("preflight-{fake}.json"));
        let args = [
            "run",
            "--scene",
            "synthetic/clear",
            "--frames",
            "20",
            "--preflight",
            "check",
            "--json-out",
            json.to_str().expect("utf-8 path"),
        ];
        let out = bench(&args, &[("KUI_RENDER_FORCE_PREFLIGHT", fake)]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(4), "{fake}: {stderr}");
        assert!(
            stderr.contains("PREFLIGHT REFUSED") && stderr.contains(why),
            "{stderr}"
        );
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
        assert!(
            report["banner"]
                .as_str()
                .is_some_and(|b| b.starts_with("PREFLIGHT REFUSED"))
        );
        assert!(report["preflight"]["objection"].is_string());
        assert_eq!(report["runs"].as_array().map(Vec::len), Some(0));
    }
    // Recorded, not refused: the runs go ahead and carry the GPU's
    // utilisation per run.
    let json = scratch("preflight-record.json");
    let args = [
        "run",
        "--scene",
        "synthetic/clear",
        "--pace",
        "back-to-back",
        "--frames",
        "20",
        "--warmup",
        "2",
        "--no-probe",
        "--preflight",
        "record",
        "--json-out",
        json.to_str().expect("utf-8 path"),
    ];
    let out = bench(&args, &[("KUI_RENDER_FORCE_PREFLIGHT", "busy")]);
    if String::from_utf8_lossy(&out.stderr).contains("NO GPU ADAPTER") {
        eprintln!("skipped: no adapter");
        return;
    }
    assert_eq!(out.status.code(), Some(0));
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
    assert_eq!(report["preflight"]["mode"], "record");
    assert!(report["preflight"]["objection"].is_string());
    let run = &report["runs"][0];
    if cfg!(target_os = "macos") {
        assert!(run["gpu_util_before_pct"].is_u64(), "{run}");
        assert!(run["gpu_util_after_pct"].is_u64(), "{run}");
    }
    // In-run readings are opt-in: none taken, no frame left out.
    assert!(run["gpu_util_during_pct"].is_null(), "{run}");
    assert_eq!(run["frames_util_overlap"].as_u64(), Some(0), "{run}");
}

/// With `--gpu-util-during`, a 2 s paced run takes a reading after 1 s;
/// the frames it overlaps are counted and left out of the timing rows.
#[test]
fn readings_during_a_run_leave_their_frames_out() {
    let json = scratch("util-during.json");
    let args = [
        "run",
        "--scene",
        "synthetic/clear",
        "--pace",
        "paced",
        "--hz",
        "120",
        "--frames",
        "240",
        "--warmup",
        "2",
        "--no-probe",
        "--gpu-util-during",
        "--json-out",
        json.to_str().expect("utf-8 path"),
    ];
    let out = bench(&args, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.contains("NO GPU ADAPTER") {
        eprintln!("skipped: no adapter");
        return;
    }
    assert_eq!(out.status.code(), Some(0), "{stderr}");
    let report: Value =
        serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
    let run = &report["runs"][0];
    let rendered = run["rendered"].as_u64().expect("rendered");
    let left_out = run["frames_util_overlap"].as_u64().expect("overlap count");
    assert!(left_out > 0 && left_out < rendered, "{run}");
    let kept = rendered - left_out;
    assert_eq!(run["cpu_us"]["frame"]["n"].as_u64(), Some(kept), "{run}");
    assert_eq!(run["gpu"]["frame_ms"]["n"].as_u64(), Some(kept), "{run}");
    assert_eq!(run["gpu"]["frames_timed"].as_u64(), Some(rendered), "{run}");
    if cfg!(target_os = "macos") {
        assert!(
            run["gpu_util_during_pct"]
                .as_array()
                .is_some_and(|seen| !seen.is_empty()),
            "{run}"
        );
    }
}

#[test]
fn compare_reports_the_gpu_p50_change() {
    let run = |scene: &str, p50: f64, valid: bool, clock: &str| {
        serde_json::json!({
            "scene": scene, "pace": "paced", "target_hz": 120.0, "mode": "wait",
            "format": "Bgra8UnormSrgb", "retained": [3024, 1964], "drawable": [3024, 1964],
            "placement": "after-completion", "valid": valid, "loaded": false,
            "clock": { "label": clock }, "load_after": 1.0,
            "gpu": { "frame_ms": { "p50": p50 }, "cb_frame_ms": { "p50": p50 },
                     "ts_degenerate": 0 },
            "cpu_us": { "frame": { "p50": 50.0 } }
        })
    };
    let (base, head) = (scratch("base.json"), scratch("head.json"));
    let mut loaded = run("x/loaded", 1.5, true, "low");
    loaded["loaded"] = true.into();
    let mut slower = run("x/rate", 1.5, true, "low");
    slower["target_hz"] = 75.0.into();
    let base_runs = serde_json::json!({ "runs": [
        run("synthetic/fill", 2.0, true, "low"),
        run("synthetic/clear", 1.0, true, "low"),
        run("synthetic/overrun", 1.0, true, "low"),
        run("x/loaded", 1.0, true, "low"),
        run("x/rate", 1.0, true, "low"),
        run("x/label", 1.0, true, "low"),
        run("x/unknown", 1.0, true, "unknown"),
    ]});
    let head_runs = serde_json::json!({ "runs": [
        run("synthetic/fill", 2.2, true, "low"),
        run("synthetic/clear", 1.5, false, "low"),
        run("synthetic/overrun", 1.5, true, "high"),
        loaded,
        slower,
        run("x/label", 1.5, true, "inconclusive"),
        run("x/unknown", 1.5, true, "unknown"),
    ]});
    std::fs::write(&base, base_runs.to_string()).expect("base");
    std::fs::write(&head, head_runs.to_string()).expect("head");
    let out = bench(
        &[
            "gpu",
            "--compare",
            base.to_str().expect("utf-8"),
            head.to_str().expect("utf-8"),
        ],
        &[],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0));
    let line = |scene: &str| {
        text.lines()
            .find(|l| l.starts_with(scene))
            .unwrap_or_default()
            .to_owned()
    };
    assert!(text.contains("advisory"), "{text}");
    assert!(
        line("synthetic/fill ").contains("2.000 -> 2.200 (+10.0%)"),
        "{text}"
    );
    assert!(
        line("synthetic/clear").contains("not comparable (INVALID)"),
        "{text}"
    );
    assert!(
        line("synthetic/overrun").contains("not comparable (clock low vs high)"),
        "{text}"
    );
    assert!(
        line("x/loaded").contains("not comparable (LOADED)"),
        "{text}"
    );
    // A 75 Hz run does not match a 120 Hz one.
    assert!(line("x/rate").contains("(no base run)"), "{text}");
    assert!(
        line("x/label").contains("not comparable (clock low vs inconclusive)"),
        "{text}"
    );
    // Matching `unknown` labels are no match: probes that disagree.
    assert!(
        line("x/unknown").contains("not comparable (clock unknown)"),
        "{text}"
    );
}

/// The bar check refuses through the binary: the bar scene run without a
/// probe (every clock `unknown`) and too fast to hold (INVALID) exits 5
/// with both reasons and prints no verdict. Needs the Metal adapter.
#[test]
fn the_bar_check_refuses_with_exit_code_five() {
    let args = [
        "run",
        "--scene",
        "rrect/145k/static",
        "--pace",
        "paced",
        "--hz",
        "1000",
        "--frames",
        "20",
        "--warmup",
        "2",
        "--no-probe",
    ];
    let out = bench(&args, &[]);
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert_eq!(out.status.code(), Some(5), "{stdout}{stderr}");
    assert!(
        stderr.contains("BAR REFUSED:")
            && stderr.contains("INVALID")
            && stderr.contains("clock unknown"),
        "{stderr}"
    );
    assert!(
        stdout.contains("bar rrect/145k/static: REFUSED:") && !stdout.contains("PASS"),
        "{stdout}"
    );
}

/// Each wake arm runs on a light paced scene, prints its row and puts the
/// thread back: no arm errors, the class asked for, counters read, the spin
/// reported.
#[test]
fn the_wake_arms_run_and_report_their_rows() {
    let arms: [&[&str]; 6] = [
        &["--thread-class", "inherit"],
        &["--thread-class", "default", "--counters"],
        &["--counters"],
        &["--time-constraint", "--counters"],
        &["--spin-before-us", "200", "--work-interval"],
        &["--side-work", "background", "--counters"],
    ];
    for arm in arms {
        let json = scratch(&format!("wake-{}.json", arm.join("").replace('-', "")));
        let mut args = vec![
            "run",
            "--scene",
            "quads/1k/tick",
            "--pace",
            "paced",
            "--mode",
            "free",
            "--frames",
            "60",
            "--warmup",
            "10",
            "--no-probe",
            "--json-out",
            json.to_str().expect("utf-8 path"),
        ];
        args.extend_from_slice(arm);
        let out = bench(&args, &[]);
        let (stdout, stderr) = (
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        assert_eq!(out.status.code(), Some(0), "{arm:?}: {stdout}{stderr}");
        let row = stdout
            .lines()
            .find(|l| l.starts_with("wake arm="))
            .unwrap_or_else(|| panic!("{arm:?}: no wake row: {stdout}"));
        assert!(
            row.contains("errors=0") && row.contains("frame_cpu_us="),
            "{row}"
        );
        let report: Value =
            serde_json::from_str(&std::fs::read_to_string(&json).expect("report")).expect("JSON");
        let wake = &report["runs"][0]["wake"];
        assert_eq!(wake["errors"].as_array().map(Vec::len), Some(0), "{wake}");
        assert!(wake["start_late_us"]["n"].as_u64() == Some(60), "{wake}");
        if arm.contains(&"--counters") {
            assert!(
                wake["instructions"]["p50"]
                    .as_f64()
                    .is_some_and(|n| n > 0.0),
                "{wake}"
            );
            assert!(
                !wake["clusters"].as_array().expect("clusters").is_empty(),
                "{wake}"
            );
        }
        if arm.contains(&"--time-constraint") || arm.contains(&"--work-interval") {
            assert_eq!(wake["time_constraint"]["policy_restored"], true, "{wake}");
            assert_eq!(wake["class_after"], "unspecified", "{wake}");
            assert!(
                row.contains("class=user-interactive/unspecified/unspecified"),
                "{row}"
            );
        }
        if arm.contains(&"--work-interval") {
            assert_eq!(wake["interval_errors"], 0, "{wake}");
            assert!(row.contains("work-interval-2000us"), "{row}");
            // The spin done is reported for every frame, never more than
            // asked; whether a wait spun depends on how late its sleep woke.
            assert_eq!(wake["spin_us"]["n"], 60, "{wake}");
            assert!(
                wake["spin_us"]["max"]
                    .as_f64()
                    .is_some_and(|us| us <= 200.5),
                "{wake}"
            );
            assert!(row.contains("NOT-FOR-PRODUCT"), "{row}");
        }
        if arm.contains(&"default") {
            assert_eq!(wake["class_seen"], "default", "{wake}");
            assert!(row.contains("class=default/default/default"), "{row}");
        }
        if arm.contains(&"--side-work") {
            assert_eq!(wake["side"]["class_seen"], "background", "{wake}");
            assert!(
                !wake["side_clusters"].as_array().expect("side").is_empty(),
                "{wake}"
            );
        }
        if arm.contains(&"inherit") {
            assert_eq!(wake["arm"], "inherit", "{wake}");
        }
    }
    // A spin before the slot is a paced arm's and fits inside the period.
    // So does a work interval's deadline.
    for bad in [
        &["--spin-before-us", "9000"][..],
        &["--spin-before-us", "50", "--pace", "both"],
        &["--work-interval", "--work-interval-deadline-us", "0"],
        &["--work-interval", "--work-interval-deadline-us", "9000"],
    ] {
        let mut args = vec!["run", "--scene", "quads/1k/tick"];
        args.extend_from_slice(bad);
        if !bad.contains(&"--pace") {
            args.extend_from_slice(&["--pace", "paced"]);
        }
        assert_eq!(bench(&args, &[]).status.code(), Some(1), "{bad:?}");
    }
}

/// The packages `bench`'s `feature` names with `dep:` entries.
fn feature_deps<'a>(bench: &'a Value, feature: &str) -> BTreeSet<&'a str> {
    let keys: Vec<&str> = bench["features"][feature]
        .as_array()
        .unwrap_or_else(|| panic!("a `{feature}` feature"))
        .iter()
        .filter_map(|entry| entry.as_str()?.strip_prefix("dep:"))
        .collect();
    bench["dependencies"]
        .as_array()
        .expect("dependencies")
        .iter()
        .filter(|d| {
            let key = d["rename"].as_str().or_else(|| d["name"].as_str());
            key.is_some_and(|key| keys.contains(&key))
        })
        .filter_map(|d| d["name"].as_str())
        .collect()
}

/// The bench links no window system of its own: no `winit` and no AppKit,
/// except through its `first-light` feature (the demo window's binary,
/// whose dependencies are exactly `kui-frame`, `objc2-app-kit` and `winit`),
/// its `first-light-glyphs` feature (the glyph scenes' raster worker, in
/// kui-app, which links winit for its own windows) and through kui-host,
/// the window host, whose loop the timing check's `host/` workloads step
/// with no window. Which KUI crates the bench may
/// reach is kui-core's dependency gate's rule
/// (`crates/kui-core/tests/dependency_gate.rs`).
#[test]
fn the_bench_reaches_no_window_crate() {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args([
            "metadata",
            "--format-version",
            "1",
            "--all-features",
            "--offline",
        ])
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .expect("run cargo metadata");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("metadata JSON");
    let names: HashMap<&str, &str> = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|p| {
            (
                p["id"].as_str().expect("id"),
                p["name"].as_str().expect("name"),
            )
        })
        .collect();
    let edges: HashMap<&str, Vec<&str>> = metadata["resolve"]["nodes"]
        .as_array()
        .expect("resolve graph")
        .iter()
        .map(|node| {
            let deps = node["deps"]
                .as_array()
                .expect("deps")
                .iter()
                .filter(|d| {
                    d["dep_kinds"]
                        .as_array()
                        .expect("dep kinds")
                        .iter()
                        .any(|k| k["kind"].is_null())
                })
                .map(|d| d["pkg"].as_str().expect("pkg"))
                .collect();
            (node["id"].as_str().expect("node id"), deps)
        })
        .collect();
    let root = names
        .iter()
        .find_map(|(id, name)| (*name == "kui-render-bench").then_some(*id))
        .expect("kui-render-bench in the graph");
    // The direct edges only the `first-light` feature (the demo window)
    // and `first-light-glyphs` (its glyph scenes) enable are not followed.
    let bench = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["name"] == "kui-render-bench")
        .expect("the bench package");
    let feature_deps = |feature| feature_deps(bench, feature);
    // The walk below does not follow these edges, so a new one is listed
    // here only once it is checked to open no window outside the demo.
    assert_eq!(
        feature_deps("first-light"),
        BTreeSet::from(["kui-frame", "objc2-app-kit", "winit"]),
        "first light's dependencies changed"
    );
    // kui-app links winit for the windows it runs; the glyph scenes use
    // only its raster worker (kui-core's dependency gate keeps it out of
    // every other build).
    assert_eq!(
        feature_deps("first-light-glyphs"),
        BTreeSet::from(["kui-app"]),
        "the glyph scenes' dependencies changed"
    );
    let first_light: BTreeSet<&str> = feature_deps("first-light")
        .union(&feature_deps("first-light-glyphs"))
        .copied()
        .collect();
    // The packages reached from the bench's other direct edges, less
    // `skip`. Walk by package id: two versions of one crate are two
    // packages.
    let reach = |skip: &str| -> BTreeSet<&str> {
        let mut visited = BTreeSet::new();
        let mut stack: Vec<&str> = edges[root]
            .iter()
            .copied()
            .filter(|id| !first_light.contains(names[id]) && names[id] != skip)
            .collect();
        while let Some(id) = stack.pop() {
            if visited.insert(id) {
                stack.extend(edges[id].iter().copied());
            }
        }
        visited.iter().map(|id| names[id]).collect()
    };
    let seen = reach("");
    assert!(
        seen.contains("wgpu") && seen.contains("kui-host"),
        "the walk reached nothing: {seen:?}"
    );
    // kui-host links winit and AppKit for the window it hosts; the bench
    // opens none (`only_the_host_workloads_name_the_window_host`).
    let windowing: Vec<&str> = reach("kui-host")
        .into_iter()
        .filter(|n| matches!(*n, "winit" | "objc2-app-kit"))
        .collect();
    assert!(
        windowing.is_empty(),
        "kui-render-bench reaches {windowing:?} other than through kui-host"
    );
}

/// Outside first light (`src/first_light/` and its binary), only the timing
/// check's `host/` workloads name kui-host: the bench links the window host
/// to step its loop headless, and opens no window through it.
#[test]
fn only_the_host_workloads_name_the_window_host() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut naming = Vec::new();
    let mut dirs = vec![src.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).expect("read the sources") {
            let path = entry.expect("a source entry").path();
            let rel = path.strip_prefix(&src).expect("under src").to_owned();
            if rel == Path::new("first_light") || rel == Path::new("bin/kui-first-light.rs") {
                continue;
            }
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && std::fs::read_to_string(&path)
                    .expect("read a source")
                    .contains("kui_host")
            {
                naming.push(rel);
            }
        }
    }
    naming.sort();
    assert_eq!(naming, [PathBuf::from("ab/host.rs")]);
}
