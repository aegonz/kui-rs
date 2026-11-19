//! The binary is headless and fails loudly: no window, no adapter, bad
//! arguments, and the advisory comparison.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

fn bench(args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_kui-render-bench"));
    command.args(args);
    command.env_remove("KUI_RENDER_NO_GPU_OK");
    command.env_remove("KUI_RENDER_FORCE_NO_ADAPTER");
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
    for name in ["synthetic/clear", "synthetic/fill", "synthetic/overrun"] {
        assert!(names.contains(name), "{names}");
    }
}

#[test]
fn compare_reports_the_gpu_p50_change() {
    let run = |p50: f64| {
        serde_json::json!({ "runs": [{
            "scene": "synthetic/fill", "pace": "paced", "mode": "wait", "format": "Bgra8UnormSrgb",
            "gpu": { "frame_ms": { "p50": p50 }, "cb_frame_ms": { "p50": p50 } },
            "cpu_us": { "frame": { "p50": 50.0 } }
        }]})
    };
    let (base, head) = (scratch("base.json"), scratch("head.json"));
    std::fs::write(&base, run(2.0).to_string()).expect("base");
    std::fs::write(&head, run(2.2).to_string()).expect("head");
    let out = bench(
        &[
            "compare",
            base.to_str().expect("utf-8"),
            head.to_str().expect("utf-8"),
        ],
        &[],
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(0));
    assert!(
        text.contains("advisory") && text.contains("2.000 -> 2.200 (+10.0%)"),
        "{text}"
    );
}

/// The bench never links a window system: no `winit`, and not the framework.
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
    let mut seen = BTreeSet::new();
    let mut stack = edges[root].clone();
    while let Some(id) = stack.pop() {
        if seen.insert(names[id]) {
            stack.extend(edges[id].iter().copied());
        }
    }
    assert!(seen.contains("wgpu"), "the walk reached nothing: {seen:?}");
    let windowing: Vec<&&str> = seen
        .iter()
        .filter(|n| matches!(**n, "winit" | "kui" | "objc2-app-kit"))
        .collect();
    assert!(
        windowing.is_empty(),
        "kui-render-bench reaches {windowing:?}"
    );
}
