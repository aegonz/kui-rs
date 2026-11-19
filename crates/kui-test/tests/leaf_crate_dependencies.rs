//! Leaf-crate dependency gate.
//!
//! `kui-text`, `kui-types` and `kui-records` sit below `kui` and are shared
//! by the crates built beside it, so none may pull in the framework, the
//! renderer or a window. This test reads `cargo metadata`'s resolved graph
//! (all features, every target platform) and fails when the
//! normal-dependency closure of any of them reaches `kui`, `kui-frame`,
//! `wgpu` (or any `wgpu-*` crate), `winit` or any `objc2*` crate.
//! `kui-types` may also depend on no other KUI crate, and `kui-records` on
//! none but `kui-types` (so neither `kui-text` nor any renderer crate), and
//! not on `naga`, which its layout test uses as a dev-dependency only.
//! `kui-records` is also held to an allowlist: its direct normal
//! dependencies are exactly `bytemuck` and `kui-types`.
//! The renderer is held apart from the framework: `kui-render` may reach
//! no KUI crate but `kui-records` and `kui-types` (so neither `kui` nor
//! `kui-text`), and `kui-render-bench` neither `kui` nor `kui-text`.
//! One exemption: `kui-render-bench`'s `first-light` feature (the temporary
//! first-light demo window) enables exactly the optional dependencies in
//! [`FIRST_LIGHT_ONLY`], and the gate does not follow those edges. Every
//! other path from `kui-render-bench` is still checked, and a new
//! dependency in that feature fails the gate until it is listed here.
//! `kui-oracle`, the pixel oracle the renderer is judged against, may reach
//! no KUI crate but `kui-records` and `kui-types`, and no GPU or window
//! crate: it shares nothing with what it judges.
//! `kui-counters`, the counters the timing check and the allocation rows
//! read, has no normal dependency at all: it outlives the old core, and
//! whatever measures may depend on it.
//! Dev- and build-dependencies are not followed: they never reach a
//! consumer's binary.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use serde_json::Value;

/// The leaf crates this gate guards.
const LEAVES: &[&str] = &["kui-records", "kui-text", "kui-types"];

/// The direct normal dependencies `kui-records` has, and may have.
const RECORDS_ALLOWLIST: &[&str] = &["bytemuck", "kui-types"];

#[test]
fn leaf_crates_reach_no_framework_renderer_or_window_crate() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let mut offenders = Vec::new();
    for leaf in LEAVES {
        let id = package_id(&names, leaf);
        let closure = closure(&graph, id);
        assert!(
            !closure.is_empty(),
            "`{leaf}` has no normal dependencies in the resolved graph; \
             the gate would check nothing"
        );
        for dependency in closure {
            let name = names[dependency].as_str();
            if forbidden(leaf, name) {
                offenders.push(format!("{leaf} -> {name}"));
            }
        }
    }
    offenders.sort();
    offenders.dedup();
    assert!(
        offenders.is_empty(),
        "leaf crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn kui_records_depends_on_exactly_its_allowlist() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let direct: BTreeSet<&str> = graph[package_id(&names, "kui-records")]
        .iter()
        .map(|dependency| names[dependency].as_str())
        .collect();
    let allowed: BTreeSet<&str> = RECORDS_ALLOWLIST.iter().copied().collect();
    assert_eq!(
        direct, allowed,
        "kui-records' normal dependencies changed; a new one needs a review of the \
         leaf-crate rule first"
    );
}

/// Each renderer crate and the KUI crates its normal-dependency closure
/// may reach.
const RENDERERS: &[(&str, &[&str])] = &[
    ("kui-render", &["kui-records", "kui-types"]),
    (
        "kui-render-bench",
        &[
            "kui-counters",
            "kui-perf-schema",
            "kui-records",
            "kui-render",
            "kui-types",
        ],
    ),
];

/// The packages only `kui-render-bench`'s `first-light` feature brings in
/// (the demo window's frame, host and window crates); the renderer gate
/// does not follow the bench's direct edges to them, but even through them
/// the bench may reach neither `kui` nor `kui-text`.
const FIRST_LIGHT_ONLY: &[&str] = &["kui-frame", "kui-host", "objc2-app-kit", "winit"];

#[test]
fn renderer_crates_reach_no_framework_or_text_crate() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let first_light = first_light_only(&metadata);
    let mut offenders = Vec::new();
    // Through the exempted edges too: never the framework or the text crate.
    let bench = closure(&graph, package_id(&names, "kui-render-bench"));
    for dependency in bench {
        let name = names[dependency].as_str();
        if matches!(name, "kui" | "kui-text") {
            offenders.push(format!("kui-render-bench (first-light) -> {name}"));
        }
    }
    for (renderer, allowed) in RENDERERS {
        let root = package_id(&names, renderer);
        let start = graph[root].iter().filter(|dependency| {
            *renderer != "kui-render-bench"
                || !first_light.contains(names[dependency.as_str()].as_str())
        });
        let closure = closure_from(&graph, start);
        assert!(
            closure.iter().any(|id| names[*id] == "wgpu"),
            "`{renderer}` does not reach wgpu in the resolved graph; the gate would \
             check nothing"
        );
        for dependency in closure {
            let name = names[dependency].as_str();
            let framework = matches!(name, "kui" | "kui-text" | "kui-frame" | "winit");
            if framework || (name.starts_with("kui") && !allowed.contains(&name)) {
                offenders.push(format!("{renderer} -> {name}"));
            }
        }
    }
    offenders.sort();
    offenders.dedup();
    assert!(
        offenders.is_empty(),
        "renderer crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn kui_oracle_reaches_only_records_types_and_no_gpu() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let closure = closure(&graph, package_id(&names, "kui-oracle"));
    assert!(
        closure.iter().any(|id| names[*id] == "tiny-skia"),
        "`kui-oracle` does not reach tiny-skia in the resolved graph; the gate would \
         check nothing"
    );
    let mut offenders: Vec<&str> = closure
        .into_iter()
        .map(|id| names[id].as_str())
        .filter(|name| {
            let kui = name.starts_with("kui") && !matches!(*name, "kui-records" | "kui-types");
            let gpu = matches!(*name, "wgpu" | "winit" | "naga")
                || name.starts_with("wgpu-")
                || name.starts_with("objc2");
            kui || gpu
        })
        .collect();
    offenders.sort_unstable();
    offenders.dedup();
    assert!(
        offenders.is_empty(),
        "kui-oracle reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

#[test]
fn kui_counters_has_no_dependencies() {
    let metadata = cargo_metadata();
    let names = package_names(&metadata);
    let graph = normal_edges(&metadata);
    let direct: Vec<&str> = graph[package_id(&names, "kui-counters")]
        .iter()
        .map(|dependency| names[dependency].as_str())
        .collect();
    assert!(
        direct.is_empty(),
        "kui-counters gained normal dependencies {direct:?}; it must reach nothing, so \
         the counters outlive whatever they measure"
    );
    // The renderer bench reaches it, so the graph above is the real one.
    let bench = closure(&graph, package_id(&names, "kui-render-bench"));
    assert!(bench.iter().any(|id| names[*id] == "kui-counters"));
}

/// The id of the package named `name`.
fn package_id<'a>(names: &'a HashMap<String, String>, name: &str) -> &'a str {
    names
        .iter()
        .find_map(|(id, package)| (package == name).then_some(id.as_str()))
        .unwrap_or_else(|| panic!("cargo metadata lists no package `{name}`"))
}

/// Whether `leaf` may not depend on `name`, directly or transitively.
fn forbidden(leaf: &str, name: &str) -> bool {
    let banned = matches!(name, "kui" | "kui-frame" | "winit" | "wgpu")
        || name.starts_with("wgpu-")
        || name.starts_with("objc2");
    // kui-types is the bottom of the KUI stack.
    let types_rule = leaf == "kui-types" && name.starts_with("kui");
    // kui-records holds plain data for paint code and the renderer alike.
    let records_rule = leaf == "kui-records"
        && ((name.starts_with("kui") && name != "kui-types") || name == "naga");
    banned || types_rule || records_rule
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

/// The packages `kui-render-bench`'s `first-light` feature enables, checked
/// to be exactly [`FIRST_LIGHT_ONLY`], each an optional dependency no other
/// feature of the bench enables.
fn first_light_only(metadata: &Value) -> BTreeSet<&str> {
    let bench = metadata["packages"]
        .as_array()
        .expect("metadata has packages")
        .iter()
        .find(|package| package["name"] == "kui-render-bench")
        .expect("cargo metadata lists kui-render-bench");
    let features = bench["features"].as_object().expect("bench features");
    let keys: BTreeSet<&str> = features["first-light"]
        .as_array()
        .expect("kui-render-bench has a `first-light` feature")
        .iter()
        .map(|entry| {
            let entry = entry.as_str().expect("feature entry");
            entry.strip_prefix("dep:").unwrap_or_else(|| {
                panic!("`first-light` enables `{entry}`, not only optional dependencies")
            })
        })
        .collect();
    for (feature, entries) in features {
        if feature == "first-light" {
            continue;
        }
        for entry in entries.as_array().expect("feature entries") {
            let entry = entry.as_str().expect("feature entry");
            let key = entry.strip_prefix("dep:").unwrap_or(entry);
            assert!(
                !keys.contains(key.split('/').next().unwrap_or(key)),
                "kui-render-bench's `{feature}` feature also enables `{entry}`"
            );
        }
    }
    let mut packages = BTreeSet::new();
    for dependency in bench["dependencies"]
        .as_array()
        .expect("bench dependencies")
    {
        let key = dependency["rename"]
            .as_str()
            .or_else(|| dependency["name"].as_str())
            .expect("dependency name");
        if keys.contains(key) {
            assert_eq!(
                dependency["optional"], true,
                "`{key}` must be optional to be first-light only"
            );
            packages.insert(dependency["name"].as_str().expect("dependency name"));
        }
    }
    let expected: BTreeSet<&str> = FIRST_LIGHT_ONLY.iter().copied().collect();
    assert_eq!(
        packages, expected,
        "kui-render-bench's `first-light` dependencies changed; a new one needs a review \
         of the renderer gate first"
    );
    // The exemption is by package, so every normal dependency of the bench
    // on one of these packages must be one of the feature's own.
    for dependency in bench["dependencies"]
        .as_array()
        .expect("bench dependencies")
    {
        let package = dependency["name"].as_str().expect("dependency name");
        let key = dependency["rename"].as_str().unwrap_or(package);
        assert!(
            !dependency["kind"].is_null() || !packages.contains(package) || keys.contains(key),
            "kui-render-bench depends on `{package}` outside the `first-light` feature"
        );
    }
    packages
}

/// Every package `root` reaches through normal dependencies, `root`
/// itself excluded.
fn closure<'a>(graph: &'a HashMap<String, Vec<String>>, root: &str) -> BTreeSet<&'a String> {
    closure_from(graph, graph[root].iter())
}

/// Every package reached through normal dependencies from `start`.
fn closure_from<'a>(
    graph: &'a HashMap<String, Vec<String>>,
    start: impl Iterator<Item = &'a String>,
) -> BTreeSet<&'a String> {
    let mut seen = BTreeSet::new();
    let mut stack: Vec<&String> = start.collect();
    while let Some(id) = stack.pop() {
        if seen.insert(id) {
            stack.extend(graph[id].iter());
        }
    }
    seen
}
