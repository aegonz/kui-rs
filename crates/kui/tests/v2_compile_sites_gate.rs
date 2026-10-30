//! KUI v2 compile-sites gate: every shader compile in the workspace goes
//! through `compile_module` or `compile_pipeline`
//! (`crates/kui/src/render/gpu/unified/init/compile.rs`), so
//! `kui::metrics::counters::PipelineCompiles` counts each one with the
//! thread class it ran on (ADR-047 rule 5).
//!
//! Matching is textual over `.rs` files under `crates/` and `examples/`.
//! Comment lines are skipped: rustdoc names the wgpu calls (the
//! `WindowSurface` example in `graphics/surface.rs`, for one).
//! This file names the calls it forbids, so it skips itself, as
//! `v2_deleted_surface_gate.rs` does (its `EXCLUDED` list).

use std::fs;
use std::path::{Path, PathBuf};

/// The wgpu calls that compile a shader.
const CALLS: &[&str] = &[
    ".create_shader_module",
    ".create_render_pipeline",
    ".create_compute_pipeline",
];

/// The one file allowed to make them.
const DOOR: &str = "crates/kui/src/render/gpu/unified/init/compile.rs";

/// This gate: its `CALLS` and the needles of
/// `the_door_makes_each_call_once` would match themselves.
const SELF: &str = "crates/kui/tests/v2_compile_sites_gate.rs";

const ROOTS: &[&str] = &["crates", "examples"];

#[test]
fn every_compile_goes_through_the_counted_door() {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in ROOTS {
        collect_rust_files(&root.join(dir), &mut files);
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
            if line.trim_start().starts_with("//") {
                continue;
            }
            for call in CALLS {
                if line.contains(call) {
                    hits.push(format!("{relative}:{}: {}", index + 1, line.trim()));
                }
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
fn the_door_makes_each_call_once() {
    let body = fs::read_to_string(workspace_root().join(DOOR)).expect("compile.rs exists");
    for call in [".create_shader_module(", ".create_render_pipeline("] {
        assert_eq!(body.matches(call).count(), 1, "{call} in {DOOR}");
    }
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
