//! The `wgpu-core` `kui-render` builds is the patched copy in `vendor/wgpu-core`
//! (`vendor/wgpu-core/KUI-PATCH.md`), carrying upstream's `Device::maintain`
//! poll-race fix (gfx-rs/wgpu PR 9958), KUI's Metal frame-end capture
//! (F-249) and the present's skipped submit (gfx-rs/wgpu PR 11101, F-448).
//!
//! Two gates hold that invariant (F-214):
//! 1. `the_lock_builds_the_vendored_wgpu_core`: a `wgpu` version bump that the
//!    vendored copy does not follow makes Cargo ignore `[patch.crates-io]` with
//!    only a warning and build the registry package. `Cargo.lock` must hold a
//!    single `wgpu-core` entry with no `source = ` registry line, matching
//!    `vendor/wgpu-core/Cargo.toml` and `KUI-PATCH.md`.
//! 2. `outside_workspace_compiles_with_patches_and_refuses_unpatched_registry`:
//!    an external crate outside KUI's workspace compiles offline against `kui`
//!    when its root manifest carries `[patch.crates-io]` for `vendor/wgpu-core`
//!    and `vendor/cosmic-text`, and fails to compile offline (without touching
//!    any registry cache) when pointed at:
//!    - an unmarked `wgpu-core` copy (missing `KUI_WGPU_CORE_PATCH`),
//!    - a stale `wgpu-core` copy (`KUI_WGPU_CORE_PATCH == 2` instead of `3`),
//!    - an unpatched `cosmic-text` copy (missing `FontSystem::set_shape_plan_limit`).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const EXPECTED_WGPU_CORE_PATCH: u32 = 3;

/// Compile-time proof that this test binary links the exact patched `wgpu-core`
/// revision expected by `kui-render`.
const _: () = assert!(wgpu::wgc::KUI_WGPU_CORE_PATCH == EXPECTED_WGPU_CORE_PATCH);

/// The value of the `version = "..."` line in the `[package]` table.
fn package_version(manifest: &str) -> &str {
    manifest
        .lines()
        .skip_while(|line| line.trim() != "[package]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .find_map(|line| line.strip_prefix("version = \""))
        .and_then(|rest| rest.strip_suffix('"'))
        .expect("the [package] table has a version")
}

/// Recursively copy a vendored crate tree into a scratch directory.
fn copy_dir_all(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap_or_else(|e| panic!("mkdir {}: {e}", dst.display()));
    for entry in fs::read_dir(src).unwrap_or_else(|e| panic!("readdir {}: {e}", src.display())) {
        let entry = entry.expect("dir entry");
        let file_type = entry.file_type().expect("file type");
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_all(&from, &to);
        } else {
            fs::copy(&from, &to)
                .unwrap_or_else(|e| panic!("copy {} -> {}: {e}", from.display(), to.display()));
        }
    }
}

/// Reset `dir` to a fresh empty directory.
fn reset_dir(dir: &Path) {
    if dir.exists() {
        fs::remove_dir_all(dir).unwrap_or_else(|e| panic!("clean {}: {e}", dir.display()));
    }
    fs::create_dir_all(dir).unwrap_or_else(|e| panic!("mkdir {}: {e}", dir.display()));
}

/// Fixed scratch directories under `target/tmp/f214-outside/` (V3).
///
/// Using deterministic paths instead of per-PID temp directories keeps Cargo's
/// metadata hashes for the patched and mutated path sources constant across
/// test runs, so repeated offline runs overwrite the same units in
/// `target/tmp/f214-outside` instead of growing `deps/` on every PID. The
/// source subdirs are cleaned on drop while Cargo's reusable `debug/` cache
/// stays in `target/tmp/f214-outside`.
struct FixedScratch {
    dirs: Vec<PathBuf>,
}

impl FixedScratch {
    fn new(root: &Path, names: &[&str]) -> Self {
        let dirs: Vec<PathBuf> = names.iter().map(|name| root.join(name)).collect();
        for dir in &dirs {
            reset_dir(dir);
        }
        Self { dirs }
    }
}

impl Drop for FixedScratch {
    fn drop(&mut self) {
        for dir in &self.dirs {
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// Escape a filesystem path as a TOML basic string literal.
fn toml_path(path: &Path) -> String {
    let s = path
        .to_str()
        .unwrap_or_else(|| panic!("non-UTF-8 path: {}", path.display()));
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn cargo_bin() -> OsString {
    std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"))
}

fn run_offline_check(dir: &Path, target_dir: &Path, label: &str) -> Output {
    Command::new(cargo_bin())
        .current_dir(dir)
        .args(["check", "--offline"])
        .env("CARGO_TARGET_DIR", target_dir)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .unwrap_or_else(|e| panic!("spawn cargo check for {label}: {e}"))
}

fn write_outside_crate(dir: &Path, manifest: &str, lib_rs: &str, lock: &str) {
    fs::create_dir_all(dir.join("src")).expect("create outside workspace src");
    fs::write(dir.join("Cargo.toml"), manifest).expect("write Cargo.toml");
    fs::write(dir.join("src/lib.rs"), lib_rs).expect("write src/lib.rs");
    fs::write(dir.join("Cargo.lock"), lock).expect("seed Cargo.lock");
}

struct OutsideCtx<'a> {
    kui_root: &'a Path,
    kui_lock: &'a str,
    target_dir: &'a Path,
}

fn assert_patched_outside_workspace(ctx: &OutsideCtx<'_>) {
    let dir = ctx.target_dir.join("src-patched");
    let kui_crate = toml_path(&ctx.kui_root.join("crates/kui"));
    let vendor_wgpu = toml_path(&ctx.kui_root.join("vendor/wgpu-core"));
    let vendor_cosmic = toml_path(&ctx.kui_root.join("vendor/cosmic-text"));
    let manifest = format!(
        r#"[workspace]

[package]
name = "outside-app"
version = "0.1.0"
edition = "2024"

[dependencies]
kui = {{ path = "{kui_crate}" }}

[patch.crates-io]
wgpu-core = {{ path = "{vendor_wgpu}" }}
cosmic-text = {{ path = "{vendor_cosmic}" }}
"#
    );
    // The prelude names neither `WindowOptions` nor `Config` (an app goes
    // through `kui::App`), so the smoke crate reaches them by module path.
    let lib_rs = r"use kui::app::WindowOptions;
use kui::core::phase::Config;
use kui::prelude::*;

pub fn smoke() -> (WindowOptions, Config, Color) {
    (WindowOptions::default(), Config::default(), Color::BLACK)
}
";
    write_outside_crate(&dir, &manifest, lib_rs, ctx.kui_lock);

    let out = run_offline_check(&dir, ctx.target_dir, "patched outside workspace");
    assert!(
        out.status.success(),
        "outside workspace WITH [patch.crates-io] failed `cargo check --offline`:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );

    let outside_lock = fs::read_to_string(dir.join("Cargo.lock")).expect("read patched Cargo.lock");
    for patched_name in ["wgpu-core", "cosmic-text"] {
        let entries: Vec<&str> = outside_lock
            .split("[[package]]\n")
            .filter(|entry| entry.starts_with(&format!("name = \"{patched_name}\"\n")))
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "outside Cargo.lock should hold one {patched_name}: {entries:?}"
        );
        assert!(
            !entries[0].contains("\nsource = "),
            "outside Cargo.lock resolved {patched_name} from a registry: {}",
            entries[0]
        );
    }
}

fn check_wgpu_negative_arm(
    ctx: &OutsideCtx<'_>,
    arm_dir: &str,
    pkg_name: &str,
    edit_lib: impl FnOnce(&str, &str) -> String,
) -> Output {
    let marker_line = format!("pub const KUI_WGPU_CORE_PATCH: u32 = {EXPECTED_WGPU_CORE_PATCH};");
    let base = ctx.target_dir.join(arm_dir);
    let copied_vendor = base.join("wgpu-core");
    copy_dir_all(&ctx.kui_root.join("vendor/wgpu-core"), &copied_vendor);
    let lib_path = copied_vendor.join("src/lib.rs");
    let orig = fs::read_to_string(&lib_path).expect("read copied wgpu-core lib");
    assert!(
        orig.contains(&marker_line),
        "copied vendor/wgpu-core/src/lib.rs must contain `{marker_line}`"
    );
    let edited = edit_lib(&orig, &marker_line);
    assert_ne!(edited, orig, "{pkg_name}: edit_lib must mutate src/lib.rs");
    fs::write(&lib_path, edited).expect("write mutated wgpu-core lib");

    let dir = base.join("crate");
    let kui_render_crate = toml_path(&ctx.kui_root.join("crates/kui-render"));
    let vendor_toml = toml_path(&copied_vendor);
    let manifest = format!(
        r#"[workspace]

[package]
name = "{pkg_name}"
version = "0.1.0"
edition = "2024"

[dependencies]
kui-render = {{ path = "{kui_render_crate}" }}

[patch.crates-io]
wgpu-core = {{ path = "{vendor_toml}" }}
"#
    );
    write_outside_crate(
        &dir,
        &manifest,
        "pub fn touch(_: kui_render::DeviceOptions) {}\n",
        ctx.kui_lock,
    );
    run_offline_check(&dir, ctx.target_dir, pkg_name)
}

fn assert_unmarked_wgpu_core_refused(ctx: &OutsideCtx<'_>) {
    let out = check_wgpu_negative_arm(
        ctx,
        "src-unmarked",
        "outside-unmarked-wgpu",
        |orig, marker_line| {
            let stripped = orig
                .replace(&format!("#[doc(hidden)]\n{marker_line}"), "")
                .replace(marker_line, "");
            assert!(
                !stripped.contains("KUI_WGPU_CORE_PATCH"),
                "marker must be stripped from unmarked copy"
            );
            stripped
        },
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "outside workspace with unmarked wgpu-core unexpectedly compiled!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        stderr,
    );
    assert!(
        stderr.contains("KUI_WGPU_CORE_PATCH"),
        "expected unmarked wgpu-core build to fail on KUI_WGPU_CORE_PATCH, got:\n{stderr}"
    );
}

fn assert_stale_wgpu_core_refused(ctx: &OutsideCtx<'_>) {
    let out = check_wgpu_negative_arm(
        ctx,
        "src-stale",
        "outside-stale-wgpu",
        |orig, marker_line| {
            orig.replacen(marker_line, "pub const KUI_WGPU_CORE_PATCH: u32 = 2;", 1)
        },
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "outside workspace with stale KUI_WGPU_CORE_PATCH=2 unexpectedly compiled!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        stderr,
    );
    assert!(
        stderr.contains("KUI_WGPU_CORE_PATCH")
            && (stderr.contains("assertion failed") || stderr.contains("evaluation panicked")),
        "expected stale wgpu-core build to fail the KUI_WGPU_CORE_PATCH == 3 assert, got:\n{stderr}"
    );
}

fn assert_unpatched_cosmic_text_refused(ctx: &OutsideCtx<'_>) {
    let base = ctx.target_dir.join("src-cosmic");
    let copied_vendor = base.join("cosmic-text");
    copy_dir_all(&ctx.kui_root.join("vendor/cosmic-text"), &copied_vendor);
    let system_path = copied_vendor.join("src/font/system.rs");
    let orig = fs::read_to_string(&system_path).expect("read copied cosmic-text system.rs");
    let patched_sig = "pub fn set_shape_plan_limit(";
    assert!(
        orig.contains(patched_sig),
        "copied vendor/cosmic-text/src/font/system.rs must define `{patched_sig}`"
    );
    let stripped = orig.replacen(
        patched_sig,
        "#[allow(dead_code)]\n    fn _unpatched_set_shape_plan_limit(",
        1,
    );
    fs::write(&system_path, stripped).expect("write unpatched cosmic-text system.rs");

    let dir = base.join("crate");
    let kui_text_crate = toml_path(&ctx.kui_root.join("crates/kui-text"));
    let vendor_toml = toml_path(&copied_vendor);
    let manifest = format!(
        r#"[workspace]

[package]
name = "outside-unpatched-cosmic"
version = "0.1.0"
edition = "2024"

[dependencies]
kui-text = {{ path = "{kui_text_crate}" }}

[patch.crates-io]
cosmic-text = {{ path = "{vendor_toml}" }}
"#
    );
    write_outside_crate(
        &dir,
        &manifest,
        "pub fn touch(_: &kui_text::FontLibrary) {}\n",
        ctx.kui_lock,
    );

    let out = run_offline_check(&dir, ctx.target_dir, "unpatched cosmic-text");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "outside workspace with unpatched cosmic-text unexpectedly compiled!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        stderr,
    );
    assert!(
        stderr.contains("set_shape_plan_limit"),
        "expected unpatched cosmic-text build to fail on set_shape_plan_limit, got:\n{stderr}"
    );
}

#[test]
fn the_lock_builds_the_vendored_wgpu_core() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &str| {
        fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
    };
    let vendored = read("vendor/wgpu-core/Cargo.toml");
    let version = package_version(&vendored);
    let lock = read("Cargo.lock");
    let entries: Vec<&str> = lock
        .split("[[package]]\n")
        .filter(|entry| entry.starts_with("name = \"wgpu-core\"\n"))
        .collect();
    assert_eq!(entries.len(), 1, "one wgpu-core in Cargo.lock: {entries:?}");
    let entry = entries[0];
    assert!(
        entry.contains(&format!("\nversion = \"{version}\"\n")),
        "Cargo.lock's wgpu-core is not the vendored {version}: {entry}"
    );
    assert!(
        !entry.contains("\nsource = "),
        "Cargo.lock's wgpu-core comes from a registry, so the [patch] entry is unused: {entry}"
    );
    let notes = read("vendor/wgpu-core/KUI-PATCH.md");
    assert!(
        notes.contains(&format!("version **{version}**")),
        "KUI-PATCH.md names another version than the copy's {version}"
    );
    let expected_decl = format!("pub const KUI_WGPU_CORE_PATCH: u32 = {EXPECTED_WGPU_CORE_PATCH};");
    assert!(
        notes.contains(&expected_decl),
        "KUI-PATCH.md documents the compile-time marker `{expected_decl}`"
    );
}

#[test]
fn outside_workspace_compiles_with_patches_and_refuses_unpatched_registry() {
    let kui_root = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("canonicalize KUI workspace root");
    let kui_lock = fs::read_to_string(kui_root.join("Cargo.lock")).expect("read KUI Cargo.lock");

    // Reuse a fixed target directory and fixed deterministic source paths
    // inside `target/tmp/f214-outside/` so repeated runs overwrite the same
    // metadata-hashed units instead of growing `deps/` per PID (V3).
    let target_dir = kui_root.join("target/tmp/f214-outside");
    fs::create_dir_all(&target_dir).expect("create target/tmp/f214-outside");

    let _scratch = FixedScratch::new(
        &target_dir,
        &["src-patched", "src-unmarked", "src-stale", "src-cosmic"],
    );
    let ctx = OutsideCtx {
        kui_root: &kui_root,
        kui_lock: &kui_lock,
        target_dir: &target_dir,
    };

    assert_patched_outside_workspace(&ctx);
    assert_unmarked_wgpu_core_refused(&ctx);
    assert_stale_wgpu_core_refused(&ctx);
    assert_unpatched_cosmic_text_refused(&ctx);
}
