//! The core's dependency lines (Fable counsel 2026-11-20, item 1; HC-3's gate
//! half): `kui-core` reaches no window, GPU or AppKit crate, `kui-host`
//! reaches no core crate, and neither reaches `kui-app`, the crate that
//! joins them. Read from `cargo metadata` over normal (not dev or build)
//! edges, by package id, so two versions of one crate are two nodes.
//!
//! Also: only a dev-dependency turns on `kui-core`'s `mutants` feature
//! (S-H), so no build that ships can carry a planted bug.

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
    "kui-app",
];

/// Crates the host must never reach: the core.
const HOST_FORBIDDEN: &[&str] = &["kui-core", "kui-app"];

struct Graph {
    names: HashMap<String, String>,
    edges: HashMap<String, Vec<String>>,
}

/// The workspace's `cargo metadata`, every feature on.
fn metadata() -> Value {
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
    serde_json::from_slice(&output.stdout).expect("metadata JSON")
}

fn graph() -> Graph {
    let metadata = metadata();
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

/// The gate's control for the new line: `kui-app` does reach both, so a
/// walk that found nothing would fail here.
#[test]
fn the_app_reaches_the_core_and_the_host() {
    let names = reached(&graph(), "kui-app");
    assert!(
        names.contains("kui-core") && names.contains("kui-host"),
        "{names:?}"
    );
}

/// Every manifest's ask for `kui-core`'s `mutants`: `(package, how)`, where
/// `how` names the dependency kind (`normal`, `dev`, `build`) or the
/// feature that forwards it.
fn mutant_asks(metadata: &Value) -> Vec<(String, String)> {
    let mut asks = Vec::new();
    for package in metadata["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        for dep in package["dependencies"].as_array().expect("dependencies") {
            let features = dep["features"].as_array().expect("dependency features");
            let mutants = features.iter().any(|f| f.as_str() == Some("mutants"));
            if dep["name"].as_str() == Some("kui-core") && mutants {
                let kind = dep["kind"].as_str().unwrap_or("normal");
                asks.push((name.to_owned(), kind.to_owned()));
            }
        }
        for (feature, enables) in package["features"].as_object().expect("features") {
            let forwards = enables.as_array().expect("feature list").iter().any(|f| {
                f.as_str()
                    .is_some_and(|f| f.ends_with("/mutants") && f.starts_with("kui-core"))
            });
            if forwards {
                asks.push((name.to_owned(), format!("feature {feature}")));
            }
        }
    }
    asks
}

/// Only a dev-dependency asks for `mutants`: no normal or build edge and
/// no feature of any package. The control: kui-app's dev-dependency does
/// ask, so a reading that found no ask at all would fail here.
#[test]
fn only_a_dev_dependency_plants_mutants() {
    let asks = mutant_asks(&metadata());
    assert!(
        asks.contains(&("kui-app".to_owned(), "dev".to_owned())),
        "{asks:?}"
    );
    let shipped: Vec<_> = asks.iter().filter(|(_, how)| how != "dev").collect();
    assert!(
        shipped.is_empty(),
        "mutants reach a shipped build: {shipped:?}"
    );
}
