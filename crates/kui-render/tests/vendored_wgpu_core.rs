//! The `wgpu-core` `kui-render` builds is the patched copy in `vendor/wgpu-core`
//! (`vendor/wgpu-core/KUI-PATCH.md`), carrying upstream's `Device::maintain`
//! poll-race fix (gfx-rs/wgpu PR 9958) and KUI's Metal frame-end capture
//! (F-249).
//!
//! Two gates hold that invariant (F-214):
//! 1. `the_lock_builds_the_vendored_wgpu_core`: a `wgpu` version bump that the
//!    vendored copy does not follow makes Cargo ignore `[patch.crates-io]` with
//!    only a warning and build the registry package. `Cargo.lock` must hold a
//!    single `wgpu-core` entry with no `source = ` registry line, matching
//!    `vendor/wgpu-core/Cargo.toml` and `KUI-PATCH.md`.
//! 2. `outside_workspace_compiles_with_patches_and_refuses_unpatched_registry`:
//!    an external crate outside KUI's workspace compiles against `kui` when its
//!    root manifest carries `[patch.crates-io]` for `vendor/wgpu-core` and
//!    `vendor/cosmic-text`, and fails to compile `kui-render` if the
//!    `wgpu-core` patch is omitted rather than silently linking the unpatched
//!    registry crate.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Compile-time proof that this test binary links the patched `wgpu-core`.
const _: u32 = wgpu::wgc::KUI_WGPU_CORE_PATCH_9958;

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

/// Remove a single `[[package]]` entry by crate name from a `Cargo.lock` string
/// so Cargo re-resolves only that package from the offline registry cache.
fn strip_lock_package(lock: &str, name: &str) -> String {
    let header = format!("name = \"{name}\"\n");
    let mut out = String::with_capacity(lock.len());
    let mut parts = lock.split("[[package]]\n");
    if let Some(preamble) = parts.next() {
        out.push_str(preamble);
    }
    for entry in parts {
        if entry.starts_with(&header) {
            continue;
        }
        out.push_str("[[package]]\n");
        out.push_str(entry);
    }
    out
}

/// RAII temporary workspace directory cleaned on drop, even on panic.
struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("kui-f214-{label}-{}-{id}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).expect("clean stale temp dir");
        }
        fs::create_dir_all(&root).expect("create temp workspace dir");
        Self { root }
    }

    fn path(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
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
    assert!(
        notes.contains("KUI_WGPU_CORE_PATCH_9958"),
        "KUI-PATCH.md documents the compile-time marker KUI_WGPU_CORE_PATCH_9958"
    );
}

#[test]
fn outside_workspace_compiles_with_patches_and_refuses_unpatched_registry() {
    let kui_root = fs::canonicalize(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .expect("canonicalize KUI workspace root");
    let kui_lock = fs::read_to_string(kui_root.join("Cargo.lock")).expect("read KUI Cargo.lock");

    let scratch = TempWorkspace::new("outside");
    let target_dir = scratch.path().join("target");
    let patched_dir = scratch.path().join("with-patches");
    let unpatched_dir = scratch.path().join("without-wgpu-patch");
    fs::create_dir_all(patched_dir.join("src")).expect("create patched src");
    fs::create_dir_all(unpatched_dir.join("src")).expect("create unpatched src");

    let kui_crate = toml_path(&kui_root.join("crates/kui"));
    let kui_render_crate = toml_path(&kui_root.join("crates/kui-render"));
    let vendor_wgpu = toml_path(&kui_root.join("vendor/wgpu-core"));
    let vendor_cosmic = toml_path(&kui_root.join("vendor/cosmic-text"));

    // (a) Outside workspace WITH `[patch.crates-io]` for both vendored crates:
    //     depends on the `kui` facade and compiles `use kui::prelude::*;`.
    let patched_manifest = format!(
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
    let patched_lib = r"use kui::prelude::*;

pub fn smoke() -> (WindowOptions, Config, Color) {
    (WindowOptions::default(), Config::default(), Color::BLACK)
}
";
    fs::write(patched_dir.join("Cargo.toml"), patched_manifest).expect("write patched Cargo.toml");
    fs::write(patched_dir.join("src/lib.rs"), patched_lib).expect("write patched src/lib.rs");
    fs::write(patched_dir.join("Cargo.lock"), &kui_lock).expect("seed patched Cargo.lock");

    let ok_out = Command::new(cargo_bin())
        .current_dir(&patched_dir)
        .args(["check", "--offline"])
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .expect("spawn cargo check for patched outside workspace");
    assert!(
        ok_out.status.success(),
        "outside workspace WITH [patch.crates-io] failed `cargo check --offline`:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&ok_out.stdout),
        String::from_utf8_lossy(&ok_out.stderr),
    );

    // Verify the outside workspace's resolved lockfile keeps both vendored
    // crates off crates.io.
    let outside_lock =
        fs::read_to_string(patched_dir.join("Cargo.lock")).expect("read patched Cargo.lock");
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

    // (b) Outside workspace WITHOUT `[patch.crates-io]` for `wgpu-core`,
    //     depending directly on `kui-render` (isolating `device.rs`'s
    //     unconditional `KUI_WGPU_CORE_PATCH_9958` guard from macOS-only
    //     `kui-host/wgpu-frame-end` and `kui-text`'s `cosmic-text` patch).
    //     Seed `Cargo.lock` with `wgpu-core` stripped so Cargo resolves the
    //     unpatched registry `wgpu-core` from the local offline cache.
    let unpatched_manifest = format!(
        r#"[workspace]

[package]
name = "outside-unpatched"
version = "0.1.0"
edition = "2024"

[dependencies]
kui-render = {{ path = "{kui_render_crate}" }}
"#
    );
    let unpatched_lib = "pub fn touch(_: kui_render::DeviceOptions) {}\n";
    fs::write(unpatched_dir.join("Cargo.toml"), unpatched_manifest)
        .expect("write unpatched Cargo.toml");
    fs::write(unpatched_dir.join("src/lib.rs"), unpatched_lib).expect("write unpatched src/lib.rs");
    fs::write(
        unpatched_dir.join("Cargo.lock"),
        strip_lock_package(&kui_lock, "wgpu-core"),
    )
    .expect("seed unpatched Cargo.lock");

    let fail_out = Command::new(cargo_bin())
        .current_dir(&unpatched_dir)
        .args(["check", "--offline"])
        .env("CARGO_TARGET_DIR", &target_dir)
        .env("CARGO_INCREMENTAL", "0")
        .env("CARGO_TERM_COLOR", "never")
        .output()
        .expect("spawn cargo check for unpatched outside workspace");
    let stderr = String::from_utf8_lossy(&fail_out.stderr);
    assert!(
        !fail_out.status.success(),
        "outside workspace WITHOUT wgpu-core [patch.crates-io] unexpectedly compiled!\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&fail_out.stdout),
        stderr,
    );
    // When the unpatched crates.io `wgpu-core` archive is present in the local
    // cargo cache, compilation reaches `kui-render` and must fail on the
    // unconditional marker rather than succeeding silently.
    let offline_cache_miss =
        stderr.contains("no matching package named") || stderr.contains("not available offline");
    assert!(
        offline_cache_miss || stderr.contains("KUI_WGPU_CORE_PATCH_9958"),
        "expected unpatched outside workspace to fail on KUI_WGPU_CORE_PATCH_9958 (or offline cache miss), got:\n{stderr}"
    );
}
