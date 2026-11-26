//! The workspace's dependency lines, read from `cargo metadata` (every
//! feature on, every target platform) over normal edges, by package id, so
//! two versions of one crate are two nodes. Dev- and build-dependencies are
//! not followed: they never reach a consumer's binary. A KUI crate is a
//! workspace member.
//!
//! - **The core and the host** (Fable counsel 2026-11-20, item 1; HC-3's
//!   gate half): `kui-core` reaches no window, GPU or AppKit crate,
//!   `kui-host` reaches no core crate, and neither reaches `kui-app`, the
//!   crate that joins them. Among KUI crates the core reaches only the
//!   plain data and the text engine ([`CORE_ALLOWED`]). Only a
//!   dev-dependency turns on `kui-core`'s `mutants` feature, so no build
//!   that ships can carry a planted bug.
//! - **The facade** (F-212): `kui` depends on exactly the KUI crates it
//!   joins and on nothing else ([`FACADE_DIRECT`]); `kui-reference`'s one
//!   KUI dependency, normal and dev alike, is `kui`, and no other crate
//!   depends on `kui` (M1 exit 1). Neither the core nor the host reaches
//!   either.
//! - **The widgets** (w-design §2): `kui-widgets`' closure reaches no
//!   crate the core must not, and among KUI crates only the core and what
//!   the core may reach ([`WIDGETS_ALLOWED`]). Neither the core nor the
//!   host reaches it; `kui-app` names it only as a dev-dependency (for
//!   end-to-end M1 widget tests and the headless `theme_switch` proof),
//!   never as a normal or build dependency.
//! - **The window proofs** (`kui-proofs`, F-397): an unpublishable
//!   workspace crate with normal dependencies only (zero dev-dependencies)
//!   that builds on-screen window proofs (`theme_switch`) against
//!   `kui-app/metrics` and `kui-widgets` without enabling `kui-core/mutants`
//!   or any `testing` feature, and reaches neither `kui` nor any benchmark
//!   or oracle crate. No other crate depends on it.
//! - **The leaf crates** (ADR-049 decision 1): `kui-types`, `kui-records`
//!   and `kui-text` are shared by the core, the renderer and the host, so
//!   none reaches a GPU, window or objc2 crate ([`gpu_or_window`]), and each
//!   reaches only the KUI crates below it ([`LEAVES`]): `kui-types` none,
//!   `kui-records` and `kui-text` only `kui-types`. The ban names crates, so
//!   each leaf's direct dependencies are also held to an exact list
//!   ([`LEAF_DIRECT`]): a new one fails until it is reviewed against this
//!   rule and listed.
//! - **The renderer** reaches no KUI crate but the plain data
//!   ([`RENDERERS`]): `kui-render` only `kui-records` and `kui-types`; the
//!   renderer bench also the crates the timing check steps (the core with
//!   its text engine, the host and its frame crate, the widgets whose theme
//!   switches it measures), the counters and the perf schema, and no other
//!   KUI crate, through any feature, but `kui-app` behind
//!   `first-light-glyphs` alone (the glyph read's raster source): the bench's
//!   default build and its plain `first-light` build do not link it. (The
//!   bench's own test, `tests/headless.rs`, holds its window crates to
//!   kui-host and first light.)
//! - **`kui-oracle`**, the pixel oracle the renderer is judged against,
//!   reaches no KUI crate but `kui-records` and `kui-types` and no GPU or
//!   window crate: it shares nothing with what it judges.
//! - **`kui-counters`**, the counters the timing check and the allocation
//!   tests read, has no normal dependency: whatever measures may depend on
//!   it.
//!
//! Each line has a control: a walk that found nothing would fail it rather
//! than pass.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;

use serde_json::Value;

/// Crates the core must never reach: the window, the GPU, AppKit, the host
/// and the crates above the core.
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
    "kui",
    "kui-proofs",
    "kui-reference",
    "kui-theme-rubber",
    "kui-theme-trough",
    "kui-widgets",
];

/// The KUI crates `kui-core`'s closure may reach: the plain data and the
/// text engine, each window's (`Config::text`), itself a leaf. A new one
/// is a review of the core line.
const CORE_ALLOWED: &[&str] = &["kui-records", "kui-text", "kui-types"];

/// Crates the host must never reach: the core and the crates above it.
const HOST_FORBIDDEN: &[&str] = &[
    "kui-core",
    "kui-app",
    "kui",
    "kui-proofs",
    "kui-reference",
    "kui-theme-rubber",
    "kui-theme-trough",
    "kui-widgets",
];

/// The facade's direct normal dependencies under all features (including the
/// default-on `default-theme` feature): exactly these, all KUI crates, since
/// it only re-exports them.
const FACADE_DIRECT: &[&str] = &[
    "kui-app",
    "kui-core",
    "kui-records",
    "kui-text",
    "kui-theme-rubber",
    "kui-types",
    "kui-widgets",
];

/// The facade's direct normal dependencies when `default-theme` is turned off
/// (`--no-default-features`).
const FACADE_DIRECT_NO_DEFAULT: &[&str] = &[
    "kui-app",
    "kui-core",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// The KUI crates `kui-widgets`' closure may reach: the core and the
/// crates the core may reach.
const WIDGETS_ALLOWED: &[&str] = &["kui-core", "kui-records", "kui-text", "kui-types"];

/// The KUI crates `kui-theme-rubber`'s closure may reach: widgets and the core
/// closure (never GPU, host, app, or facade).
const THEME_RUBBER_ALLOWED: &[&str] = &[
    "kui-core",
    "kui-records",
    "kui-text",
    "kui-types",
    "kui-widgets",
];

/// Each leaf crate and the KUI crates its closure may reach.
const LEAVES: &[(&str, &[&str])] = &[
    ("kui-types", &[]),
    ("kui-records", &["kui-types"]),
    ("kui-text", &["kui-types"]),
];

/// Each leaf crate's direct normal dependencies: exactly these. A change
/// here is a review of the leaf rule above.
const LEAF_DIRECT: &[(&str, &[&str])] = &[
    ("kui-types", &["smallvec"]),
    ("kui-records", &["bytemuck", "kui-types"]),
    (
        "kui-text",
        &[
            "cosmic-text",
            "fontdb",
            "kui-types",
            "libc",
            "parking_lot",
            "read-fonts",
            "rustc-hash",
            "swash",
            "tracing",
            "unicode-segmentation",
        ],
    ),
];

/// Each renderer crate and the KUI crates its closure may reach.
const RENDERERS: &[(&str, &[&str])] = &[
    ("kui-render", &["kui-records", "kui-types"]),
    (
        "kui-render-bench",
        &[
            "kui-core",
            "kui-counters",
            "kui-frame",
            "kui-host",
            "kui-perf-schema",
            "kui-records",
            "kui-render",
            "kui-text",
            "kui-types",
            // The glyph read's raster source (F-351): it needs kui-text and
            // kui-render, which may not reach each other, so it lives above
            // both, in kui-app. Optional, behind the bench's
            // `first-light-glyphs` feature alone, through kui-app's
            // `testing` accessor
            // (`the_renderer_bench_links_kui_app_only_for_the_glyph_read`).
            "kui-app",
            // The `widgets/` workloads' frames and the feel switch's render
            // scene (ADR-055, theme-design.md §5): the bench measures the
            // widgets and Soft Rubber look, which kui-render does not reach.
            "kui-theme-rubber",
            "kui-widgets",
        ],
    ),
];

/// The KUI crates `kui-oracle`'s closure may reach.
const ORACLE_ALLOWED: &[&str] = &["kui-records", "kui-types"];

struct Graph {
    names: HashMap<String, String>,
    edges: HashMap<String, Vec<String>>,
    /// The workspace members, the KUI crates: name to package id.
    members: BTreeMap<String, String>,
}

/// The workspace's `cargo metadata`, every feature on, read once per run.
fn metadata() -> &'static Value {
    static METADATA: OnceLock<Value> = OnceLock::new();
    METADATA.get_or_init(|| read_metadata(&["--all-features"]))
}

/// `cargo metadata` with `features` (its feature arguments).
fn read_metadata(features: &[&str]) -> Value {
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args(["metadata", "--format-version", "1", "--offline"])
        .args(features)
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

/// The resolved graph over normal edges, built once per run.
fn graph() -> &'static Graph {
    static GRAPH: OnceLock<Graph> = OnceLock::new();
    GRAPH.get_or_init(|| build_graph(metadata()))
}

fn build_graph(metadata: &Value) -> Graph {
    let names: HashMap<String, String> = metadata["packages"]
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
    let mut members = BTreeMap::new();
    for id in metadata["workspace_members"]
        .as_array()
        .expect("workspace members")
    {
        let id = id.as_str().expect("member id");
        let name = names[id].clone();
        assert!(
            members.insert(name.clone(), id.to_owned()).is_none(),
            "two workspace members are named {name}"
        );
    }
    Graph {
        names,
        edges,
        members,
    }
}

/// The package id of the workspace member named `root`.
fn id_of<'a>(graph: &'a Graph, root: &str) -> &'a str {
    graph
        .members
        .get(root)
        .unwrap_or_else(|| panic!("{root} is not a workspace member"))
}

/// The names of `root`'s direct normal dependencies.
fn direct(graph: &Graph, root: &str) -> BTreeSet<String> {
    graph.edges[id_of(graph, root)]
        .iter()
        .map(|id| graph.names[id].clone())
        .collect()
}

/// The names of every package `root` reaches over normal edges, itself excluded.
fn reached(graph: &Graph, root: &str) -> BTreeSet<String> {
    let start = id_of(graph, root).to_owned();
    let mut seen = BTreeSet::new();
    let mut stack = vec![start];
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
    assert_reaches_none(graph(), "kui-core", CORE_FORBIDDEN);
}

/// The control: the core does reach kui-types, so a walk that found
/// nothing would fail here rather than pass.
#[test]
fn the_core_reaches_only_its_listed_kui_crates() {
    let graph = graph();
    let names = reached(graph, "kui-core");
    assert!(names.contains("kui-types"), "{names:?}");
    let offenders = kui_outside(graph, &names, CORE_ALLOWED);
    assert!(offenders.is_empty(), "kui-core reaches {offenders:?}");
}

/// The widgets reach no window, GPU or host crate (the core's forbidden
/// list, which names `kui-widgets` itself: the walk leaves the root out),
/// and no KUI crate the core may not. The control: they do reach the core.
#[test]
fn the_widgets_reach_the_core_and_nothing_the_core_may_not() {
    let graph = graph();
    assert_reaches_none(graph, "kui-widgets", CORE_FORBIDDEN);
    let names = reached(graph, "kui-widgets");
    assert!(names.contains("kui-core"), "{names:?}");
    let offenders = kui_outside(graph, &names, WIDGETS_ALLOWED);
    assert!(offenders.is_empty(), "kui-widgets reaches {offenders:?}");
}

#[test]
fn the_host_reaches_no_core_crate() {
    assert_reaches_none(graph(), "kui-host", HOST_FORBIDDEN);
}

/// The control: the facade reaches the host and the renderer through
/// kui-app, as kui-app does, so a walk that stopped short fails here.
/// Turning off default features (`--no-default-features`) drops
/// `kui-theme-rubber` cleanly so an app that brings its own theme does not
/// pull in the default look.
#[test]
fn the_facade_depends_on_exactly_the_crates_it_joins() {
    let graph = graph();
    let listed: BTreeSet<String> = FACADE_DIRECT.iter().map(|&n| n.to_owned()).collect();
    assert_eq!(
        direct(graph, "kui"),
        listed,
        "kui's normal dependencies changed; the facade only re-exports the crates it joins"
    );
    let names = reached(graph, "kui");
    assert!(
        names.contains("kui-host") && names.contains("kui-render"),
        "{names:?}"
    );

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let tree_for = |extra: &[&str]| -> BTreeSet<String> {
        let output = Command::new(&cargo)
            .args([
                "tree",
                "--offline",
                "--manifest-path",
                manifest.to_str().expect("utf-8 manifest path"),
                "-p",
                "kui",
                "-e",
                "normal",
                "--depth",
                "1",
                "--prefix",
                "none",
            ])
            .args(extra)
            .output()
            .expect("run cargo tree on kui");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .filter(|&pkg| pkg != "kui")
            .map(str::to_owned)
            .collect()
    };
    let with_default = tree_for(&[]);
    assert_eq!(
        with_default, listed,
        "control: kui default features must include kui-theme-rubber"
    );
    let no_default = tree_for(&["--no-default-features"]);
    let no_default_listed: BTreeSet<String> = FACADE_DIRECT_NO_DEFAULT
        .iter()
        .map(|&n| n.to_owned())
        .collect();
    assert_eq!(
        no_default, no_default_listed,
        "kui --no-default-features must omit kui-theme-rubber while keeping core crates"
    );
    assert!(
        !no_default.contains("kui-theme-rubber"),
        "kui --no-default-features must not reach kui-theme-rubber"
    );
}

/// `kui-theme-rubber` (owner ruling 2026-11-25) reaches only `kui-widgets` and
/// the core closure (`THEME_RUBBER_ALLOWED`), reaches no GPU, window, host, or
/// app crate, stays `publish = false`, and `kui-widgets` never depends on it
/// (even as a dev-dependency, which would duplicate widget types in unit tests).
#[test]
fn kui_theme_rubber_reaches_only_widgets_and_core_closure() {
    let graph = graph();
    let names = reached(graph, "kui-theme-rubber");
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core"),
        "control: kui-theme-rubber must reach kui-widgets and kui-core: {names:?}"
    );
    let gpu: Vec<String> = names.iter().filter(|n| gpu_or_window(n)).cloned().collect();
    let forbidden: Vec<String> = CORE_FORBIDDEN
        .iter()
        .copied()
        .filter(|&c| c != "kui-widgets" && c != "kui-theme-rubber" && names.contains(c))
        .map(str::to_owned)
        .collect();
    let outside = kui_outside(graph, &names, THEME_RUBBER_ALLOWED);
    assert!(
        gpu.is_empty() && forbidden.is_empty() && outside.is_empty(),
        "kui-theme-rubber reached forbidden crates: gpu={gpu:?} forbidden={forbidden:?} outside={outside:?}"
    );

    let rubber_id = id_of(graph, "kui-theme-rubber");
    let widgets_id = id_of(graph, "kui-widgets");
    let mut rubber_pkg = None;
    let mut widgets_pkg = None;
    for package in metadata()["packages"].as_array().expect("packages") {
        let id = package["id"].as_str().expect("id");
        if id == rubber_id {
            rubber_pkg = Some(package);
        } else if id == widgets_id {
            widgets_pkg = Some(package);
        }
    }
    let rubber_pkg = rubber_pkg.expect("kui-theme-rubber package in metadata");
    assert_eq!(
        rubber_pkg["publish"].as_array().map(Vec::as_slice),
        Some(&[][..]),
        "kui-theme-rubber must stay publish = false"
    );
    let widgets_pkg = widgets_pkg.expect("kui-widgets package in metadata");
    for dep in widgets_pkg["dependencies"]
        .as_array()
        .expect("dependencies")
    {
        assert_ne!(
            dep["name"].as_str(),
            Some("kui-theme-rubber"),
            "kui-widgets must not depend on kui-theme-rubber (not even dev): {dep}"
        );
    }
}

/// `kui-theme-trough` (WT2, owner ruling 2026-11-25) reaches only `kui-widgets`
/// and the core closure (`THEME_RUBBER_ALLOWED`), reaches no GPU, window, host,
/// app, facade, or `kui-theme-rubber` over normal edges, stays
/// `publish = false`, and `kui-widgets` never depends on it (even as a
/// dev-dependency).
#[test]
fn kui_theme_trough_reaches_only_widgets_and_core_closure() {
    let graph = graph();
    let names = reached(graph, "kui-theme-trough");
    assert!(
        names.contains("kui-widgets") && names.contains("kui-core"),
        "control: kui-theme-trough must reach kui-widgets and kui-core: {names:?}"
    );
    assert!(
        !names.contains("kui-theme-rubber"),
        "kui-theme-trough must stay independent of kui-theme-rubber in normal deps: {names:?}"
    );
    let gpu: Vec<String> = names.iter().filter(|n| gpu_or_window(n)).cloned().collect();
    let forbidden: Vec<String> = CORE_FORBIDDEN
        .iter()
        .copied()
        .filter(|&c| c != "kui-widgets" && c != "kui-theme-trough" && names.contains(c))
        .map(str::to_owned)
        .collect();
    let outside = kui_outside(graph, &names, THEME_RUBBER_ALLOWED);
    assert!(
        gpu.is_empty() && forbidden.is_empty() && outside.is_empty(),
        "kui-theme-trough reached forbidden crates: gpu={gpu:?} forbidden={forbidden:?} outside={outside:?}"
    );

    let trough_id = id_of(graph, "kui-theme-trough");
    let widgets_id = id_of(graph, "kui-widgets");
    let mut trough_pkg = None;
    let mut widgets_pkg = None;
    for package in metadata()["packages"].as_array().expect("packages") {
        let id = package["id"].as_str().expect("id");
        if id == trough_id {
            trough_pkg = Some(package);
        } else if id == widgets_id {
            widgets_pkg = Some(package);
        }
    }
    let trough_pkg = trough_pkg.expect("kui-theme-trough package in metadata");
    assert_eq!(
        trough_pkg["publish"].as_array().map(Vec::as_slice),
        Some(&[][..]),
        "kui-theme-trough must stay publish = false"
    );
    let widgets_pkg = widgets_pkg.expect("kui-widgets package in metadata");
    for dep in widgets_pkg["dependencies"]
        .as_array()
        .expect("dependencies")
    {
        assert_ne!(
            dep["name"].as_str(),
            Some("kui-theme-trough"),
            "kui-widgets must not depend on kui-theme-trough (not even dev): {dep}"
        );
    }
}

/// kui-reference's KUI dependencies by kind, read from the manifests (the
/// graph follows normal edges only), and every other workspace crate that
/// names `kui`. Only members are read: a registry package's manifest may
/// name a registry crate called `kui`. The control: the normal and the dev
/// row must each find `kui`.
#[test]
fn the_reference_app_depends_on_kui_alone_and_nothing_else_on_kui() {
    let graph = graph();
    let mut reference: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut others = Vec::new();
    for package in metadata()["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id) {
            continue;
        }
        for dep in package["dependencies"].as_array().expect("dependencies") {
            let dep_name = dep["name"].as_str().expect("dependency name");
            let kind = dep["kind"].as_str().unwrap_or("normal");
            if name == "kui-reference" {
                if graph.members.contains_key(dep_name) {
                    reference
                        .entry(kind.to_owned())
                        .or_default()
                        .insert(dep_name.to_owned());
                }
            } else if dep_name == "kui" {
                others.push(format!("{name} ({kind})"));
            }
        }
    }
    let kui = BTreeSet::from(["kui".to_owned()]);
    let alone = BTreeMap::from([("dev".to_owned(), kui.clone()), ("normal".to_owned(), kui)]);
    assert_eq!(
        reference, alone,
        "kui-reference's KUI dependencies by kind: `kui` alone, normal and dev (M1 exit 1)"
    );
    assert!(
        others.is_empty(),
        "only kui-reference depends on the facade: {others:?}"
    );
}

/// The gate's own control: the host does reach winit, so a walk that found
/// nothing would fail here rather than pass the two lines above by accident.
#[test]
fn the_walk_finds_a_crate_that_is_there() {
    let names = reached(graph(), "kui-host");
    assert!(names.contains("winit"), "{names:?}");
}

/// The gate's control for the new line: `kui-app` does reach both, so a
/// walk that found nothing would fail here.
#[test]
fn the_app_reaches_the_core_and_the_host() {
    let names = reached(graph(), "kui-app");
    assert!(
        names.contains("kui-core") && names.contains("kui-host"),
        "{names:?}"
    );
}

/// `kui-app` may name `kui-widgets` only as a dev-dependency (for the
/// `theme_switch` window proof example, ADR-055 / F-397), never in its
/// normal or build closure. The control: `kui-app`'s manifest does carry
/// that dev-dependency, so a reading that found nothing fails here.
#[test]
fn the_app_reaches_widgets_as_a_dev_dependency_only() {
    let graph = graph();
    let normal = reached(graph, "kui-app");
    assert!(
        !normal.contains("kui-widgets")
            && !normal.contains("kui-theme-rubber")
            && !normal.contains("kui-theme-trough"),
        "kui-app reaches widgets/theme over normal edges: {normal:?}"
    );
    let app_id = id_of(graph, "kui-app");
    let app = metadata()["packages"]
        .as_array()
        .expect("packages")
        .iter()
        .find(|p| p["id"].as_str() == Some(app_id))
        .expect("kui-app package");
    for crate_name in ["kui-widgets", "kui-theme-rubber"] {
        let kinds: BTreeSet<&str> = app["dependencies"]
            .as_array()
            .expect("dependencies")
            .iter()
            .filter(|d| d["name"].as_str() == Some(crate_name))
            .map(|d| d["kind"].as_str().unwrap_or("normal"))
            .collect();
        assert_eq!(
            kinds,
            BTreeSet::from(["dev"]),
            "kui-app's {crate_name} dependency must be dev-only (F-397): {kinds:?}"
        );
    }
}

/// `kui-proofs` (F-397) is an unpublishable leaf proof package with normal
/// dependencies only: it reaches `kui-app` and `kui-widgets` (not `kui`,
/// `kui-oracle`, `kui-reference`, or `kui-render-bench`), nothing in the
/// workspace depends on it, and its resolved feature graph activates
/// `kui-app/metrics` without `kui-core/mutants` or any `testing` feature.
#[test]
fn kui_proofs_builds_without_testing_or_mutants_and_reaches_no_facade() {
    let graph = graph();
    let proofs_id = id_of(graph, "kui-proofs");
    let reached_names = reached(graph, "kui-proofs");
    assert!(
        reached_names.contains("kui-app")
            && reached_names.contains("kui-widgets")
            && reached_names.contains("kui-theme-rubber"),
        "control: kui-proofs must reach kui-app, kui-widgets, and kui-theme-rubber: {reached_names:?}"
    );
    for forbidden in ["kui", "kui-oracle", "kui-reference", "kui-render-bench"] {
        assert!(
            !reached_names.contains(forbidden),
            "kui-proofs must not reach {forbidden}: {reached_names:?}"
        );
    }

    let mut dependants = Vec::new();
    let mut proofs_pkg = None;
    for package in metadata()["packages"].as_array().expect("packages") {
        let name = package["name"].as_str().expect("name");
        let id = package["id"].as_str().expect("id");
        if graph.members.get(name).map(String::as_str) != Some(id) {
            continue;
        }
        if id == proofs_id {
            proofs_pkg = Some(package);
        } else {
            for dep in package["dependencies"].as_array().expect("dependencies") {
                if dep["name"].as_str() == Some("kui-proofs") {
                    let kind = dep["kind"].as_str().unwrap_or("normal");
                    dependants.push(format!("{name} ({kind})"));
                }
            }
        }
    }
    assert!(
        dependants.is_empty(),
        "no workspace crate may depend on kui-proofs: {dependants:?}"
    );
    let proofs_pkg = proofs_pkg.expect("kui-proofs package in metadata");
    assert_eq!(
        proofs_pkg["publish"].as_array().map(Vec::as_slice),
        Some(&[][..]),
        "kui-proofs must stay publish = false"
    );
    for dep in proofs_pkg["dependencies"].as_array().expect("dependencies") {
        assert!(
            dep["kind"].is_null(),
            "kui-proofs must have normal dependencies only (no dev/build deps): {dep}"
        );
    }

    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned());
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let output = Command::new(cargo)
        .args([
            "tree",
            "--offline",
            "--manifest-path",
            manifest.to_str().expect("utf-8 manifest path"),
            "-p",
            "kui-proofs",
            "-e",
            "features",
            "--prefix",
            "none",
        ])
        .output()
        .expect("run cargo tree on kui-proofs");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let tree = String::from_utf8_lossy(&output.stdout);
    assert!(
        tree.contains("kui-app feature \"metrics\""),
        "control: kui-proofs must enable kui-app/metrics:\n{tree}"
    );
    for forbidden in [
        "kui-core feature \"mutants\"",
        "kui-app feature \"testing\"",
        "kui-render feature \"testing\"",
        "kui-host feature \"testing\"",
    ] {
        assert!(
            !tree.contains(forbidden),
            "kui-proofs must not activate {forbidden}:\n{tree}"
        );
    }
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
    let asks = mutant_asks(metadata());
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

/// Whether `name` is a GPU or window crate, or any objc2 crate: AppKit
/// comes only through objc2, and a leaf that wants another Apple framework
/// (CoreText, say) changes this gate first. The list names crates; the exact
/// lists in [`LEAF_DIRECT`] catch one it misses.
fn gpu_or_window(name: &str) -> bool {
    matches!(name, "wgpu" | "naga" | "winit" | "raw-window-handle")
        || name.starts_with("wgpu-")
        || name.starts_with("objc2")
}

/// The KUI crates among `names` that `allowed` does not list.
fn kui_outside(graph: &Graph, names: &BTreeSet<String>, allowed: &[&str]) -> Vec<String> {
    names
        .iter()
        .filter(|name| graph.members.contains_key(*name) && !allowed.contains(&name.as_str()))
        .cloned()
        .collect()
}

/// The control: kui-text reaches `roxmltree` three edges down (through
/// `fontdb` and `fontconfig-parser`), so a walk that stopped short would
/// fail here.
#[test]
fn leaf_crates_reach_only_the_kui_crates_below_them_and_no_gpu_or_window_crate() {
    let graph = graph();
    let text = reached(graph, "kui-text");
    assert!(
        text.contains("roxmltree"),
        "kui-text does not reach roxmltree through fontdb; the walk stops short: {text:?}"
    );
    let mut offenders = Vec::new();
    for (leaf, allowed) in LEAVES {
        let names = reached(graph, leaf);
        let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
        for name in kui_outside(graph, &names, allowed).into_iter().chain(gpu) {
            offenders.push(format!("{leaf} -> {name}"));
        }
    }
    assert!(
        offenders.is_empty(),
        "leaf crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

#[test]
fn leaf_crates_depend_on_exactly_their_lists() {
    let graph = graph();
    let mut changed = Vec::new();
    for (leaf, listed) in LEAF_DIRECT {
        let direct = direct(graph, leaf);
        let listed: BTreeSet<String> = listed.iter().map(|&n| n.to_owned()).collect();
        let added: Vec<_> = direct.difference(&listed).collect();
        let dropped: Vec<_> = listed.difference(&direct).collect();
        if !added.is_empty() || !dropped.is_empty() {
            changed.push(format!("{leaf}: added {added:?}, dropped {dropped:?}"));
        }
    }
    assert!(
        changed.is_empty(),
        "leaf crates' normal dependencies changed. Check each added crate against the \
         leaf rule (no GPU, window or Apple framework crate, directly or through its own \
         dependencies), then update LEAF_DIRECT in this file:\n{}",
        changed.join("\n")
    );
}

#[test]
fn renderer_crates_reach_only_their_kui_crates() {
    let graph = graph();
    let mut offenders = Vec::new();
    for (renderer, allowed) in RENDERERS {
        let names = reached(graph, renderer);
        assert!(
            names.contains("wgpu"),
            "{renderer} does not reach wgpu in the resolved graph; the gate would check \
             nothing"
        );
        for name in kui_outside(graph, &names, allowed) {
            offenders.push(format!("{renderer} -> {name}"));
        }
    }
    // The renderer itself opens no window (it reaches `raw-window-handle`
    // only through wgpu's surface API); the bench's window crates come
    // through kui-host and first light (`tests/headless.rs` there).
    if reached(graph, "kui-render").contains("winit") {
        offenders.push("kui-render -> winit".to_owned());
    }
    assert!(
        offenders.is_empty(),
        "renderer crates reach crates they must never depend on (normal dependencies, \
         transitively):\n{}",
        offenders.join("\n")
    );
}

/// The bench links kui-app, and turns on the renderer's `metrics`, for
/// first-light's glyph read only: its default build and its plain
/// `first-light` build (every first-light arm that is not a glyph read)
/// resolve without either, so their binaries stay what they were. The
/// controls: both walks reach wgpu (a walk that stopped short fails), and
/// `first-light-glyphs` does reach kui-app and `metrics`.
#[test]
fn the_renderer_bench_links_kui_app_only_for_the_glyph_read() {
    for (build, features) in [
        ("default", &[][..]),
        (
            "first-light",
            &["--features", "kui-render-bench/first-light"][..],
        ),
    ] {
        let metadata = read_metadata(features);
        let names = reached(&build_graph(&metadata), "kui-render-bench");
        assert!(names.contains("wgpu"), "{build}: {names:?}");
        assert!(
            !names.contains("kui-app"),
            "the bench's {build} build links kui-app"
        );
        assert!(
            !features_of(&metadata, "kui-render").contains("metrics"),
            "the bench's {build} build turns on the renderer's metrics"
        );
    }
    let metadata = read_metadata(&["--features", "kui-render-bench/first-light-glyphs"]);
    assert!(reached(&build_graph(&metadata), "kui-render-bench").contains("kui-app"));
    assert!(features_of(&metadata, "kui-render").contains("metrics"));
}

/// The resolved features of the workspace's `name` in `metadata`.
fn features_of<'a>(metadata: &'a Value, name: &str) -> BTreeSet<&'a str> {
    let id = (metadata["packages"].as_array().expect("packages").iter())
        .find(|p| p["name"] == name && p["source"].is_null())
        .and_then(|p| p["id"].as_str())
        .expect("a workspace package");
    let node = (metadata["resolve"]["nodes"].as_array())
        .expect("resolve graph")
        .iter()
        .find(|n| n["id"] == id)
        .expect("a resolved node");
    (node["features"].as_array().expect("features").iter())
        .filter_map(Value::as_str)
        .collect()
}

#[test]
fn kui_oracle_reaches_only_records_types_and_no_gpu() {
    let graph = graph();
    let names = reached(graph, "kui-oracle");
    assert!(
        names.contains("tiny-skia"),
        "kui-oracle does not reach tiny-skia in the resolved graph; the gate would check \
         nothing"
    );
    let gpu = names.iter().filter(|name| gpu_or_window(name)).cloned();
    let offenders: Vec<String> = kui_outside(graph, &names, ORACLE_ALLOWED)
        .into_iter()
        .chain(gpu)
        .collect();
    assert!(
        offenders.is_empty(),
        "kui-oracle reaches crates it must never depend on (normal dependencies, \
         transitively): {offenders:?}"
    );
}

#[test]
fn kui_counters_has_no_dependencies() {
    let graph = graph();
    let direct = direct(graph, "kui-counters");
    assert!(
        direct.is_empty(),
        "kui-counters gained normal dependencies {direct:?}; it must reach nothing, so the \
         counters outlive whatever they measure"
    );
    // The renderer bench reaches it, so the graph read is the real one.
    assert!(reached(graph, "kui-render-bench").contains("kui-counters"));
}

/// Patterns forbidden in the public reference app and examples once `Unrooted`
/// and `SetupCx` construct the root body directly with its state handles and
/// theme look (R4 source gate).
const FORBIDDEN_SETUP_PATTERNS: &[&str] = &["body_mut", "set_look(", "Option<StateId"];

fn find_forbidden_setup_patterns(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        for &pat in FORBIDDEN_SETUP_PATTERNS {
            if line.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

fn collect_rs_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read directory") {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn reference_and_examples_avoid_post_mount_root_patching() {
    // Positive controls: the scanner catches each forbidden pattern.
    assert_eq!(
        find_forbidden_setup_patterns("lease.body_mut::<Root<App>>(root)"),
        vec![(1, "body_mut")]
    );
    assert_eq!(
        find_forbidden_setup_patterns("Root::<App>::set_look(&mut lease, themes.look())"),
        vec![(1, "set_look(")]
    );
    assert_eq!(
        find_forbidden_setup_patterns("handles: Option<StateId<Model>>"),
        vec![(1, "Option<StateId")]
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dirs = [
        root.join("crates/kui-reference/src"),
        root.join("crates/kui-app/examples"),
        root.join("crates/kui-proofs/src"),
    ];
    let mut files = Vec::new();
    for dir in &dirs {
        collect_rs_files(dir, &mut files);
    }
    files.sort();
    assert!(
        files.len() >= 6,
        "expected >= 6 source files in reference + examples + proofs, found {}",
        files.len()
    );

    let mut offenders = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read source file");
        for (line, pat) in find_forbidden_setup_patterns(&src) {
            let rel = file.strip_prefix(&root).unwrap_or(file);
            offenders.push(format!("{}:{line}: forbidden `{pat}`", rel.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "reference app or examples still patch the root post-mount:\n{}",
        offenders.join("\n")
    );
}

/// Named look identifiers forbidden inside `crates/kui-widgets/src/` once
/// named looks live in their own `kui-theme-*` crates (owner ruling
/// 2026-11-25).
const FORBIDDEN_WIDGETS_LOOKS: &[&str] = &[
    "DARK_TITANIUM",
    "PERSIMMON",
    "RUBBER",
    "CERAMIC_FIELD",
    "TROUGH",
    "GLACIER",
    "PLUM",
    "CLOUD",
    "CYAN",
];

fn find_forbidden_widgets_looks(source: &str) -> Vec<(usize, &'static str)> {
    let mut hits = Vec::new();
    for (idx, line) in source.lines().enumerate() {
        for &pat in FORBIDDEN_WIDGETS_LOOKS {
            if line.contains(pat) {
                hits.push((idx + 1, pat));
            }
        }
    }
    hits
}

#[test]
fn kui_widgets_holds_no_named_rubber_look() {
    // Positive controls: the scanner catches every forbidden named look.
    assert_eq!(
        find_forbidden_widgets_looks("pub const DARK_TITANIUM: Scheme = ...;"),
        vec![(1, "DARK_TITANIUM")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("pub const PERSIMMON: Palette = ...;"),
        vec![(1, "PERSIMMON")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("pub static RUBBER: Feel = ...;"),
        vec![(1, "RUBBER")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("pub const CERAMIC_FIELD: Scheme = ...;"),
        vec![(1, "CERAMIC_FIELD")]
    );
    assert_eq!(
        find_forbidden_widgets_looks("pub static TROUGH: Feel = ...;"),
        vec![(1, "TROUGH")]
    );

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let widgets_src = root.join("crates/kui-widgets/src");
    let mut files = Vec::new();
    collect_rs_files(&widgets_src, &mut files);
    files.sort();
    assert!(
        files.len() >= 12,
        "expected >= 12 source files in crates/kui-widgets/src, found {}",
        files.len()
    );

    let mut offenders = Vec::new();
    for file in &files {
        let src = std::fs::read_to_string(file).expect("read widgets source file");
        for (line, pat) in find_forbidden_widgets_looks(&src) {
            let rel = file.strip_prefix(&root).unwrap_or(file);
            offenders.push(format!("{}:{line}: forbidden `{pat}`", rel.display()));
        }
    }
    assert!(
        offenders.is_empty(),
        "crates/kui-widgets/src/ must hold no named Soft Rubber look:\n{}",
        offenders.join("\n")
    );
}
