//! KUI v2 compile-sites gate: every shader compile in the old core goes
//! through `compile_module` or `compile_pipeline`
//! (`crates/kui/src/render/gpu/unified/init/compile.rs`), so
//! `kui::metrics::counters::PipelineCompiles` counts each one with the
//! thread class it ran on (ADR-047 rule 5).
//!
//! The old core is `crates/kui` and every package under `crates/` or
//! `examples/` whose `Cargo.toml` depends on `kui`. The new crates
//! (`kui-render` and its peers) do not, so they are outside this gate:
//! the new renderer has its own compile rule, and HC-2 deletes this gate
//! with `crates/kui`.
//!
//! Matching is textual over those packages' `.rs` files.
//! Comment lines are skipped: rustdoc names the wgpu calls (the
//! `WindowSurface` example in `graphics/surface.rs`, for one).
//! This file names the calls it forbids, so it skips itself, as
//! `v2_deleted_surface_gate.rs` does (its `EXCLUDED` list).

use std::fs;
use std::path::{Path, PathBuf};

/// The wgpu calls that compile a shader. Matched without the receiver's
/// dot, so a path-qualified call (`wgpu::Device::create_shader_module(..)`)
/// is caught too, and `create_shader_module` covers its `_unchecked`,
/// `_trusted` and `_passthrough` forms.
const CALLS: &[&str] = &[
    "create_shader_module",
    "create_render_pipeline",
    "create_compute_pipeline",
    "create_mesh_pipeline",
];

/// The one file allowed to make them.
const DOOR: &str = "crates/kui/src/render/gpu/unified/init/compile.rs";

/// This gate: its `CALLS` and the needles of
/// `the_door_makes_each_call_once` would match themselves.
const SELF: &str = "crates/kui/tests/v2_compile_sites_gate.rs";

/// The old core.
const CORE: &str = "crates/kui";

/// Where packages live; those that depend on [`CORE`] are scanned too.
const ROOTS: &[&str] = &["crates", "examples"];

#[test]
fn every_compile_goes_through_the_counted_door() {
    let root = workspace_root();
    let mut files = Vec::new();
    for package in old_core_packages(&root) {
        collect_rust_files(&root.join(package), &mut files);
    }
    files.sort();
    let mut hits = Vec::new();
    for file in &files {
        let relative = relative_path(&root, file);
        if relative == DOOR || relative == SELF {
            continue;
        }
        let body = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        for (index, line) in body.lines().enumerate() {
            for _call in compile_calls(line) {
                hits.push(format!("{relative}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "{} shader compile(s) outside {DOOR}; call compile_module or compile_pipeline:\n{}",
        hits.len(),
        hits.join("\n")
    );
}

#[test]
fn a_compile_call_is_found_in_every_spelling() {
    for line in [
        "device.create_shader_module(descriptor)",
        "wgpu::Device::create_shader_module(&device, descriptor)",
        "Device::create_render_pipeline(&device, &descriptor)",
        "unsafe { device.create_shader_module_trusted(descriptor, checks) }",
        "device.create_compute_pipeline(&descriptor)",
        "device.create_mesh_pipeline(&descriptor)",
        ".map(|descriptor| Device::create_render_pipeline(device, descriptor))",
    ] {
        assert_eq!(compile_calls(line).count(), 1, "{line}");
    }
    assert_eq!(
        compile_calls("    /// let pipeline = device.create_render_pipeline(&descriptor);").count(),
        0,
        "rustdoc names the calls"
    );
}

#[test]
fn the_door_makes_each_call_once() {
    let body = fs::read_to_string(workspace_root().join(DOOR)).expect("compile.rs exists");
    for call in ["create_shader_module", "create_render_pipeline"] {
        let calls = body
            .lines()
            .flat_map(compile_calls)
            .filter(|found| *found == call)
            .count();
        assert_eq!(calls, 1, "{call} in {DOOR}");
    }
}

#[test]
fn the_gate_scans_the_old_core_and_its_dependents_only() {
    let packages = old_core_packages(&workspace_root());
    for package in [CORE, "crates/kui-test", "examples/widget-clock"] {
        assert!(
            packages.iter().any(|p| p == package),
            "{package}: {packages:?}"
        );
    }
    for package in [
        "crates/kui-render",
        "crates/kui-records",
        "crates/kui-frame",
    ] {
        assert!(
            !packages.iter().any(|p| p == package),
            "{package}: {packages:?}"
        );
    }
}

#[test]
fn a_kui_dependency_is_found_in_every_spelling() {
    for manifest in [
        "kui.workspace = true",
        "kui = { workspace = true, features = [\"metrics\"] }",
        "  kui = { path = \"../kui\", features = [\"devtools\"] }",
        "kui={path=\"../kui\"}",
        "[dev-dependencies.kui]",
        "[target.'cfg(unix)'.dependencies.kui]",
    ] {
        assert!(depends_on_kui(manifest), "{manifest}");
    }
    for manifest in [
        "kui-render.workspace = true",
        "kui-records = { path = \"../kui-records\" }",
        "name = \"kui\"",
        "keywords = [\"gpu\", \"kui\"]",
        "# kui = { path = \"../kui\" }",
        "[dependencies.kui-render]",
    ] {
        assert!(!depends_on_kui(manifest), "{manifest}");
    }
}

/// [`CORE`] and every package directory under [`ROOTS`] whose manifest
/// depends on it, relative to `root`.
fn old_core_packages(root: &Path) -> Vec<String> {
    let mut packages = vec![CORE.to_owned()];
    for dir in ROOTS {
        let Ok(entries) = fs::read_dir(root.join(dir)) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(manifest) = fs::read_to_string(entry.path().join("Cargo.toml")) else {
                continue;
            };
            let package = relative_path(root, &entry.path());
            if package != CORE && depends_on_kui(&manifest) {
                packages.push(package);
            }
        }
    }
    packages.sort();
    packages
}

/// Whether a `Cargo.toml` names `kui` as a dependency: a `kui.…` or
/// `kui = …` key, or a `[….kui]` table.
fn depends_on_kui(manifest: &str) -> bool {
    manifest.lines().map(str::trim).any(|line| {
        if line.starts_with('[') {
            return line.ends_with(".kui]");
        }
        line.strip_prefix("kui")
            .is_some_and(|rest| rest.trim_start().starts_with(['.', '=']))
    })
}

/// The compile calls `line` makes; none on a comment line.
fn compile_calls(line: &str) -> impl Iterator<Item = &'static str> + '_ {
    let code = !line.trim_start().starts_with("//");
    CALLS
        .iter()
        .copied()
        .filter(move |call| code && line.contains(call))
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_rust_files(&path, out);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn relative_path(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .to_string_lossy()
        .replace('\\', "/")
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the workspace root exists")
}
