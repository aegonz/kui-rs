//! The core's dependency lines (Fable counsel 2026-11-20, item 1; HC-3's gate
//! half): `kui-core` reaches no window, GPU or AppKit crate, and `kui-host`
//! reaches no core crate. Read from `cargo metadata` over normal (not dev or
//! build) edges, by package id, so two versions of one crate are two nodes.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Crates the core must never reach: the window, the GPU, AppKit and the host.
const CORE_FORBIDDEN: &[&str] = &[
    "kui-host",
    "kui-render",
    "wgpu",
    "wgpu-core",
    "wgpu-hal",
    "winit",
    "objc2",
    "objc2-app-kit",
    "objc2-quartz-core",
    "objc2-metal",
];

/// Crates the host must never reach: the core.
const HOST_FORBIDDEN: &[&str] = &["kui-core"];

struct Graph {
    names: HashMap<String, String>,
    edges: HashMap<String, Vec<String>>,
}

fn graph() -> Graph {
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
    let names = metadata["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .map(|p| {
            (
                p["id"].as_str().expect("id").to_owned(),
                p["name"].as_str().expect("name").to_owned(),
            )
        })
        .collect();
    let edges = metadata["resolve"]["nodes"]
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
                .map(|d| d["pkg"].as_str().expect("pkg").to_owned())
                .collect();
            (node["id"].as_str().expect("node id").to_owned(), deps)
        })
        .collect();
    Graph { names, edges }
}

/// The names of every package `root` reaches over normal edges, itself excluded.
fn reached(graph: &Graph, root: &str) -> BTreeSet<String> {
    let start = graph
        .names
        .iter()
        .find_map(|(id, name)| (name == root).then_some(id.clone()))
        .unwrap_or_else(|| panic!("{root} in the graph"));
    let mut seen = BTreeSet::new();
    let mut stack = vec![start.clone()];
    while let Some(id) = stack.pop() {
        for dep in graph.edges.get(&id).map(Vec::as_slice).unwrap_or_default() {
            if seen.insert(dep.clone()) {
                stack.push(dep.clone());
            }
        }
    }
    seen.into_iter()
        .map(|id| graph.names[&id].clone())
        .collect()
}

fn assert_reaches_none(graph: &Graph, root: &str, forbidden: &[&str]) {
    let names = reached(graph, root);
    let hits: Vec<&str> = forbidden
        .iter()
        .copied()
        .filter(|f| names.contains(*f))
        .collect();
    assert!(hits.is_empty(), "{root} reaches {hits:?}");
}

#[test]
fn the_core_reaches_no_window_gpu_or_host_crate() {
    assert_reaches_none(&graph(), "kui-core", CORE_FORBIDDEN);
}

#[test]
fn the_host_reaches_no_core_crate() {
    assert_reaches_none(&graph(), "kui-host", HOST_FORBIDDEN);
}

/// The gate's own control: the host does reach winit, so a walk that found
/// nothing would fail here rather than pass the two lines above by accident.
#[test]
fn the_walk_finds_a_crate_that_is_there() {
    let names = reached(&graph(), "kui-host");
    assert!(names.contains("winit"), "{names:?}");
}
