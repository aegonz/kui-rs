//! `--check` on every bundle table in KUI's workspace: each binary and
//! example of each package with a `[package.metadata.kui.bundle]` table
//! resolves to an Info.plist, without building anything.

use std::path::Path;
use std::process::Command;
use std::time::Instant;

use serde_json::Value;

/// The workspace's packages, from `cargo metadata` (members only).
fn packages(manifest: &Path) -> Vec<Value> {
    let output = Command::new(env!("CARGO"))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
        ])
        .arg(manifest)
        .output()
        .expect("cargo metadata");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let metadata: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    metadata["packages"].as_array().cloned().unwrap_or_default()
}

#[test]
fn every_bundle_table_in_the_workspace_resolves() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let mut checked = Vec::new();
    for package in packages(&manifest) {
        if package["metadata"]["kui"]["bundle"].is_null() {
            continue;
        }
        let name = package["name"].as_str().expect("a name");
        for target in package["targets"].as_array().expect("targets") {
            let kind = match target["kind"][0].as_str() {
                Some("bin") => "--bin",
                Some("example") => "--example",
                _ => continue,
            };
            let target = target["name"].as_str().expect("a target name");
            let started = Instant::now();
            let output = Command::new(env!("CARGO_BIN_EXE_cargo-kui-bundle"))
                .arg("--manifest-path")
                .arg(&manifest)
                .args(["-p", name, kind, target, "--check"])
                .output()
                .expect("run kui-bundle --check");
            let took = started.elapsed();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{name} {kind} {target}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                stdout.starts_with("<?xml") && stdout.contains("<key>CFBundleIdentifier</key>"),
                "{name} {kind} {target}:\n{stdout}"
            );
            #[cfg(target_os = "macos")]
            {
                let file = Path::new(env!("CARGO_TARGET_TMPDIR"))
                    .join(format!("check-{name}-{target}.plist"));
                std::fs::write(&file, stdout.as_bytes()).expect("write the plist");
                let lint = Command::new("/usr/bin/plutil")
                    .arg("-lint")
                    .arg(&file)
                    .output()
                    .expect("plutil");
                assert!(lint.status.success(), "{name} {kind} {target}:\n{stdout}");
                std::fs::remove_file(&file).expect("remove the plist");
            }
            checked.push(format!("{name} {kind} {target} ({} ms)", took.as_millis()));
        }
    }
    // kui-reference (its binary and the dashboard) and kui-host's probe,
    // at least: a table that stops resolving fails here.
    assert!(checked.len() >= 3, "{checked:?}");
    eprintln!("checked: {}", checked.join(", "));
}
