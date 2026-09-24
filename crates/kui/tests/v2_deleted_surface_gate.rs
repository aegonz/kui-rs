//! KUI v2 deleted-surface gate.
//!
//! Every needle in [`DELETED`] names a surface that KUI v2 removed. The
//! gate scans the workspace's Rust sources, Cargo manifests and Markdown
//! under [`ROOTS`], plus [`ROOT_FILES`], and fails on any hit. A deleted
//! surface therefore cannot come back unnoticed, and no doc comment can
//! keep advertising it (charter P8: a "closed by construction" claim needs
//! a mechanical gate). Later V1 plans append their own entries.
//!
//! Matching is textual. A needle that starts with an identifier character
//! must not be preceded by one, and a needle that ends with one must not
//! be followed by one, so `FormGroup` does not match `FormGroupState` and
//! `kui::forms` does not match `kui::forms_extra`. A trailing `*` drops the
//! trailing check and matches every identifier with that prefix
//! (`LazyVStack*` also matches `LazyVStackElement`). Needles carry path
//! context or punctuation (`render::Scene`, `kui::BlendMode`,
//! `.drawing_group(`) where the bare word survives elsewhere:
//! `kui::scene::SceneId`, `kui_perf_harness::Scene` and `usvg::BlendMode`
//! stay, and so do the renderer's `Primitive::drawing_group` and
//! `GroupEffect::DrawingGroup`. A path-context needle cannot see a bare name
//! inside a brace list (`use kui::render::{Scene, ..}`), so for `Scene` and
//! `BlendMode` the gate covers the qualified paths only.
//!
//! [`EXCLUDED`] lists the paths that name the removals on purpose.

use std::fs;
use std::path::{Path, PathBuf};

/// `(needle, why)`: the needle, then the chunk and surface that removed it.
/// Later plans append a commented group of their own.
const DELETED: &[(&str, &str)] = &[
    // deletions plan, X01 (V1-D01)
    ("kui::forms", "X01 forms"),
    ("crate::forms", "X01 forms"),
    ("FormGroupState", "X01 forms"),
    ("FormGroup", "X01 forms"),
    ("FormControl", "X01 forms"),
    ("FormArray", "X01 forms"),
    ("FormBuilder", "X01 forms"),
    ("AnyFormControl", "X01 forms"),
    ("form_text_field", "X01 forms"),
    ("ValidationError*", "X01 forms"),
    ("mod forms", "X01 forms"),
    ("FormStatus", "X01 forms"),
    ("UpdateOn", "X01 forms"),
    ("Validators", "X01 forms"),
    ("AsyncValidator", "X01 forms"),
    ("BoxValidationFuture", "X01 forms"),
    ("form_field", "X01 forms"),
    ("kui-notifications", "X01 kui-notifications"),
    ("kui_notifications", "X01 kui-notifications"),
    ("ToastCenter", "X01 kui-notifications"),
    ("GridTrack", "X01 dashboard Grid"),
    ("GridTrackSize", "X01 dashboard Grid"),
    ("DynGridCells", "X01 dashboard Grid"),
    ("GridCellElement", "X01 dashboard Grid"),
    ("GridHitResult", "X01 dashboard Grid"),
    ("GridPlacement", "X01 dashboard Grid"),
    ("MessageBus", "X01 dashboard MessageBus"),
    ("BoxedMessage", "X01 dashboard MessageBus"),
    ("with_message_bus", "X01 dashboard MessageBus"),
    ("PhaseAnimator*", "X01 PhaseAnimator"),
    ("use_phase_animator*", "X01 PhaseAnimator"),
    ("CustomLayout*", "X01 CustomLayout"),
    ("layout::protocol", "X01 CustomLayout"),
    ("SubviewPlacement", "X01 CustomLayout"),
    ("resolve_sizing_mode", "X01 CustomLayout"),
    ("SizingMode", "X01 CustomLayout"),
    ("MatchedGeometry*", "X01 MatchedGeometry"),
    ("matched_geometry*", "X01 MatchedGeometry"),
    ("record_matched_geometry*", "X01 MatchedGeometry"),
    ("previous_matched_geometry*", "X01 MatchedGeometry"),
    ("with_matched_geometry", "X01 MatchedGeometry"),
    ("set_matched_geometry", "X01 MatchedGeometry"),
    ("preview_kit", "X01 #[kui::preview]"),
    ("kui::preview", "X01 #[kui::preview]"),
    ("kui_macros::preview", "X01 #[kui::preview]"),
    ("PreviewEntry", "X01 #[kui::preview]"),
    ("PreviewFactory", "X01 #[kui::preview]"),
    ("make_preview_view", "X01 #[kui::preview]"),
    ("DrawingGroupElement", "X01 drawing_group"),
    ("DrawingGroup::new(", "X01 drawing_group"),
    (".drawing_group(", "X01 drawing_group"),
    ("render::Scene", "X01 scene IR"),
    ("SceneNode", "X01 scene IR"),
    ("ScenePaint", "X01 scene IR"),
    ("SceneLayer", "X01 scene IR"),
    ("kui::Scene", "X01 scene IR"),
    ("component_author::Scene", "X01 scene IR"),
    ("render::BlendMode", "X01 scene IR"),
    ("kui::BlendMode", "X01 scene IR"),
    ("component_author::BlendMode", "X01 scene IR"),
    ("bench_display_list", "X01 export cut"),
    // deletions plan, X02 (V1-D02)
    ("LazyVStack*", "X02 LazyVStack"),
    ("lazy_vstack", "X02 LazyVStack"),
    ("GeometryReader*", "X02 GeometryReader"),
    ("GeometryProxy", "X02 GeometryReader"),
    ("geometry_reader", "X02 GeometryReader"),
    ("ContainerQuery*", "X02 ContainerQuery"),
    ("AspectRatio*", "X02 AspectRatio"),
    ("ContentMode", "X02 AspectRatio"),
    (".aspect_ratio(", "X02 AspectRatio"),
    ("AnimatedBuilder*", "X02 AnimatedBuilder"),
    ("animated_builder", "X02 AnimatedBuilder"),
    ("TweenAnimationBuilder*", "X02 TweenAnimationBuilder"),
    ("tween_animation_builder", "X02 TweenAnimationBuilder"),
    ("AnimatedSignal", "X02 AnimatedSignal"),
    ("AnimatedSlot", "X02 AnimatedSignal"),
    ("use_animated_state*", "X02 AnimatedSignal"),
    ("ProxyAnimation", "X02 ProxyAnimation"),
    ("AlertAction", "X02 .alert"),
    ("alert_modal", "X02 .alert"),
    ("confirmation_dialog*", "X02 .alert"),
    (".alert(", "X02 .alert"),
];

/// Directories scanned, relative to the workspace root.
const ROOTS: &[&str] = &["crates", "examples", "docs"];

/// Workspace-root files scanned.
const ROOT_FILES: &[&str] = &["Cargo.toml", "architecture.md"];

/// Workspace-relative path prefixes never scanned: this gate, the dated
/// plan/spec/measurement records, and the documents that list removals.
const EXCLUDED: &[&str] = &[
    "crates/kui/tests/v2_deleted_surface_gate.rs",
    "docs/superpowers/",
    "docs/perf/",
    "docs/MIGRATION-v2.md",
    "docs/v2/",
];

/// File extensions scanned.
const EXTENSIONS: &[&str] = &["rs", "toml", "md"];

#[test]
fn deleted_surfaces_do_not_reappear() {
    let root = workspace_root();
    let mut files = Vec::new();
    for dir in ROOTS {
        collect_files(&root, &root.join(dir), &mut files);
    }
    for file in ROOT_FILES {
        files.push(root.join(file));
    }
    files.sort();

    let mut hits = Vec::new();
    for file in &files {
        let relative = relative_path(&root, file);
        let body = fs::read_to_string(file)
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        for (index, line) in body.lines().enumerate() {
            for (needle, reason) in DELETED {
                if matches_needle(line, needle) {
                    hits.push(format!(
                        "{relative}:{}: `{needle}` ({reason})\n    {}",
                        index + 1,
                        line.trim()
                    ));
                }
            }
        }
    }

    assert!(
        hits.is_empty(),
        "{} reference(s) to deleted KUI v2 surfaces:\n{}",
        hits.len(),
        hits.join("\n")
    );
}

#[test]
fn needle_matching_respects_identifier_boundaries() {
    assert!(matches_needle(
        "use kui::forms::FormControl;",
        "FormControl"
    ));
    assert!(!matches_needle("impl FormGroupState for X {}", "FormGroup"));
    assert!(!matches_needle("ShaderUniforms::new(layout)", "kui::forms"));
    assert!(matches_needle(
        "let e = LazyVStackElement::new();",
        "LazyVStack*"
    ));
    assert!(!matches_needle("struct MyLazyVStack;", "LazyVStack*"));
    assert!(matches_needle("view.drawing_group()", ".drawing_group("));
    assert!(!matches_needle(
        "Primitive::drawing_group(children, hash)",
        ".drawing_group("
    ));
    assert!(!matches_needle(
        "ctx.with_drawing_group(|ctx| {})",
        ".drawing_group("
    ));
    assert!(matches_needle("use kui::render::Scene;", "render::Scene"));
    assert!(!matches_needle("use kui::scene::SceneId;", "render::Scene"));
    assert!(!matches_needle("impl Scene for Replay {}", "render::Scene"));
    assert!(matches_needle(
        "let scene = kui::Scene::new();",
        "kui::Scene"
    ));
    assert!(!matches_needle("use kui::SceneId;", "kui::Scene"));
    assert!(!matches_needle(
        "use kui_perf_harness::Scene;",
        "kui::Scene"
    ));
    assert!(!matches_needle(
        "group.blend_mode() != usvg::BlendMode::Normal",
        "kui::BlendMode"
    ));
}

#[test]
fn every_needle_is_unique_and_non_blank() {
    let mut seen = std::collections::BTreeSet::new();
    for (needle, reason) in DELETED {
        assert!(!needle.trim().is_empty(), "blank needle ({reason})");
        assert!(!reason.trim().is_empty(), "needle `{needle}` has no reason");
        assert!(seen.insert(*needle), "needle `{needle}` is listed twice");
    }
}

/// Whether `line` contains `needle` under the identifier-boundary rules
/// in the module docs.
fn matches_needle(line: &str, needle: &str) -> bool {
    let (text, prefix_only) = needle
        .strip_suffix('*')
        .map_or((needle, false), |stem| (stem, true));
    let check_before = text.bytes().next().is_some_and(is_ident_byte);
    let check_after = !prefix_only && text.bytes().last().is_some_and(is_ident_byte);
    let bytes = line.as_bytes();
    let mut from = 0;
    while let Some(offset) = line[from..].find(text) {
        let start = from + offset;
        let end = start + text.len();
        let before_ok = !check_before
            || start
                .checked_sub(1)
                .is_none_or(|index| !is_ident_byte(bytes[index]));
        let after_ok = !check_after || bytes.get(end).is_none_or(|b| !is_ident_byte(*b));
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

const fn is_ident_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn collect_files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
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
        let relative = relative_path(root, &path);
        if EXCLUDED.iter().any(|prefix| relative.starts_with(prefix)) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            collect_files(root, &path, out);
        } else if path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| EXTENSIONS.contains(&extension))
        {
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
