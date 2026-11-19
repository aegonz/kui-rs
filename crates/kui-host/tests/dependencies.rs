//! `kui-host` never depends on a UI core.
//!
//! The host serves whatever core drives a window, so its normal-dependency
//! closure (read from `cargo metadata`'s resolved graph, all features, every
//! target platform) may reach none of `kui`, `kui-text`, `kui-macros`, the
//! text shaper and the old core's geometry, vector and cache crates.
//! Dev- and build-dependencies are not followed: they never reach a
//! consumer's binary.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// Crates the host may never reach.
const BANNED: &[&str] = &[
    "kui",
    "kui-text",
    "kui-macros",
    "cosmic-text",
    "lyon_tessellation",
    "resvg",
    "usvg",
    "rstar",
    "lru",
];

#[test]
fn kui_host_reaches_no_ui_core_crate() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let reached = closure(&graph, package_id(&names, "kui-host"));
    let reached: BTreeSet<&str> = reached.iter().map(|id| names[*id].as_str()).collect();
    assert!(
        reached.contains("kui-frame") && reached.contains("winit"),
        "the closure misses the host's own dependencies; the gate would check nothing: \
         {reached:?}"
    );
    let offenders: Vec<&&str> = BANNED
        .iter()
        .filter(|name| reached.contains(**name))
        .collect();
    assert!(
        offenders.is_empty(),
        "kui-host reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

/// The id of the package named `name`.
fn package_id<'a>(names: &'a HashMap<String, String>, name: &str) -> &'a str {
    names
        .iter()
        .find_map(|(id, package)| (package == name).then_some(id.as_str()))
        .unwrap_or_else(|| panic!("cargo metadata lists no package `{name}`"))
}

fn cargo_metadata() -> Value {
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
        "cargo metadata failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON")
}

/// Package id to package name.
fn package_names(metadata: &Value) -> HashMap<String, String> {
    metadata["packages"]
        .as_array()
        .expect("metadata has packages")
        .iter()
        .map(|package| {
            (
                package["id"].as_str().expect("package id").to_owned(),
                package["name"].as_str().expect("package name").to_owned(),
            )
        })
        .collect()
}

/// Package id to the ids it depends on as a normal dependency, on any
/// target platform.
fn normal_edges(metadata: &Value) -> HashMap<String, Vec<String>> {
    metadata["resolve"]["nodes"]
        .as_array()
        .expect("metadata has a resolve graph")
        .iter()
        .map(|node| {
            let deps = node["deps"]
                .as_array()
                .expect("node deps")
                .iter()
                .filter(|dep| {
                    dep["dep_kinds"]
                        .as_array()
                        .expect("dep kinds")
                        .iter()
                        .any(|kind| kind["kind"].is_null())
                })
                .map(|dep| dep["pkg"].as_str().expect("dep pkg").to_owned())
                .collect();
            (node["id"].as_str().expect("node id").to_owned(), deps)
        })
        .collect()
}

/// Every package `root` reaches through normal dependencies, `root`
/// itself excluded.
fn closure<'a>(graph: &'a HashMap<String, Vec<String>>, root: &str) -> BTreeSet<&'a String> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<&String> = graph[root].iter().collect();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            stack.extend(graph[id].iter());
        }
    }
    seen
}
