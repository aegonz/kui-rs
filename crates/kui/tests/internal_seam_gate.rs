//! The doc-hidden `internal` modules of `kui-text` and `kui-types` are for
//! `kui` only: they hand out the old core's shared-lock shaping path and
//! its metrics storage, so no other crate may name them.
//!
//! Matching is textual over `.rs` files under `crates/` and `examples/`,
//! comments included, after removing whitespace, so `kui_text::internal`,
//! `kui_text :: internal` and `use kui_text::{TextStyle, internal}` are all
//! caught. Files under `crates/kui/` are allowed, this gate among them.

use std::fs;
use std::path::{Path, PathBuf};

/// The crates whose `internal` module is a seam.
const CRATES: &[&str] = &["kui_text", "kui_types"];

/// The one crate allowed to name them.
const ALLOWED: &str = "crates/kui/";

const ROOTS: &[&str] = &["crates", "examples"];

#[test]
fn only_kui_names_the_internal_seams() {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in ROOTS {
        collect_rust_files(&root.join(dir), &mut files);
    }
    files.sort();
    assert!(!files.is_empty(), "no Rust files found under {ROOTS:?}");
    let mut hits = Vec::new();
    for file in &files {
        let relative = relative_path(&root, file);
        if relative.starts_with(ALLOWED) {
            continue;
        }
        let body = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        for (index, line) in body.lines().enumerate() {
            if names_a_seam(line) {
                hits.push(format!("{relative}:{}: {}", index + 1, line.trim()));
            }
        }
    }
    assert!(
        hits.is_empty(),
        "{} line(s) outside {ALLOWED} name kui_text::internal or kui_types::internal; \
         those items are for kui only:\n{}",
        hits.len(),
        hits.join("\n")
    );
}

#[test]
fn a_seam_is_found_in_every_spelling() {
    for line in [
        "use kui_text::internal::lock_text_system;",
        "    kui_text :: internal :: shape_cached(&measurer, text, &style, None, 1.0)",
        "use kui_text::{internal, TextSystem};",
        "use kui_text::{ internal::physical, TextStyle };",
        "use kui_text::{TextStyle, internal};",
        "let linear = kui_types::internal::anything(0.5);",
        "/// see [`kui_text::internal`]",
    ] {
        assert!(names_a_seam(line), "{line}");
    }
    for line in [
        "use kui_text::{TextStyle, TextSystem};",
        "use kui_types::{Align2, Color};",
        "use crate::internal::physical;",
    ] {
        assert!(!names_a_seam(line), "{line}");
    }
}

/// Whether `line` names a seam, whitespace ignored: `<crate>::internal`,
/// or `internal` as an item of a `<crate>::{..}` group on that line.
fn names_a_seam(line: &str) -> bool {
    let compact: String = line.chars().filter(|c| !c.is_whitespace()).collect();
    CRATES.iter().any(|name| {
        compact.contains(&format!("{name}::internal"))
            || compact
                .match_indices(&format!("{name}::{{"))
                .any(|(at, _)| {
                    let group = &compact[at..];
                    group.contains("{internal") || group.contains(",internal")
                })
    })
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
