//! The cosmic-text kui-text builds is the patched copy in `vendor/cosmic-text`
//! (`vendor/cosmic-text/KUI-PATCH.md`), which keeps the shape plans an engine
//! asks for and counts the ones it builds (F-321).
//!
//! A cosmic-text version bump that the copy does not follow makes cargo drop
//! the `[patch]` entry with only a warning and build the registry package. This
//! test fails then: Cargo.lock's cosmic-text must come from no registry and
//! carry the copy's version.

use std::path::Path;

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

#[test]
fn the_lock_builds_the_vendored_cosmic_text() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let read = |path: &str| {
        std::fs::read_to_string(root.join(path)).unwrap_or_else(|error| panic!("{path}: {error}"))
    };
    let vendored = read("vendor/cosmic-text/Cargo.toml");
    let version = package_version(&vendored);
    let lock = read("Cargo.lock");
    let entries: Vec<&str> = lock
        .split("[[package]]\n")
        .filter(|entry| entry.starts_with("name = \"cosmic-text\"\n"))
        .collect();
    assert_eq!(
        entries.len(),
        1,
        "one cosmic-text in Cargo.lock: {entries:?}"
    );
    let entry = entries[0];
    assert!(
        entry.contains(&format!("\nversion = \"{version}\"\n")),
        "Cargo.lock's cosmic-text is not the vendored {version}: {entry}"
    );
    assert!(
        !entry.contains("\nsource = "),
        "Cargo.lock's cosmic-text comes from a registry, so the [patch] entry is unused: {entry}"
    );
    let notes = read("vendor/cosmic-text/KUI-PATCH.md");
    assert!(
        notes.contains(&format!("version **{version}**")),
        "KUI-PATCH.md names another version than the copy's {version}"
    );
}
