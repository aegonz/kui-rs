//! Zero-production-cost gate.
//!
//! Asserts the framework invariant that [`kui-test`] is **never**
//! linked into a production binary: for every `Cargo.toml` in the
//! workspace, `kui-test` must appear only under `[dev-dependencies]`
//! (or `[target.<cfg>.dev-dependencies]`), never in `[dependencies]`
//! or `[build-dependencies]`.
//!
//! Running this as part of `cargo test` makes the gate fail fast
//! inside the normal CI pipeline — no separate shell script required.
//! The plan's other two checks (release-binary symbol scan, `cargo
//! bloat` byte-parity) remain useful belt-and-suspenders for
//! downstream consumers and should be added to *their* CI when they
//! adopt kui-test.
//!
//! The same file gates kui's test-only `incremental-oracle` feature (the
//! hooks behind `kui::incremental_oracle`, KUI v2 A5, and the shaped-text
//! cache's hooks in kui-text, which kui's feature turns on): it may be turned on
//! only from a `[dev-dependencies]` section, and only of a package that
//! builds no benches (no `[[bench]]`, no `benches/` directory), since
//! `cargo bench -p <package>`, which perfcheck runs, builds the package's
//! dev-dependencies into its bench binaries. kui-canary and kui-perf-harness
//! depend on kui-test normally, so an edit that moved the feature into
//! kui-test's `[dependencies]`, into kui's `default` list or into any other
//! feature would compile the visit counters into the perf binaries and shift
//! their baselines.
//!
//! The parser here is intentionally line-oriented and prose-tolerant
//! rather than a full TOML parser: workspace Cargo.toml files are
//! human-written, mostly flat, and easy to grep. Pulling in `toml` or
//! `cargo_metadata` for one check would dwarf the check itself.

use std::fs;
use std::path::{Path, PathBuf};

const TARGET_CRATE: &str = "kui-test";

/// kui's test-only feature that may be enabled from dev-dependencies only.
const ORACLE_FEATURE: &str = "incremental-oracle";

/// The manifests that declare the oracle feature: kui, and kui-text, which
/// holds the shaped-text cache's hooks and which kui's feature turns on.
const DECLARING_MANIFESTS: &[&str] = &["crates/kui/Cargo.toml", "crates/kui-text/Cargo.toml"];

#[test]
fn incremental_oracle_is_only_enabled_from_dev_dependencies() {
    let workspace_root = workspace_root();
    let cargo_tomls = collect_cargo_tomls(&workspace_root);
    let kui_manifest = cargo_tomls
        .iter()
        .find(|p| p.ends_with("crates/kui/Cargo.toml"))
        .unwrap_or_else(|| {
            panic!(
                "test must locate kui's Cargo.toml under {}",
                workspace_root.display()
            )
        });
    let kui_body = fs::read_to_string(kui_manifest).expect("read kui's Cargo.toml");
    assert!(
        oracle_feature_declared(&kui_body),
        "kui's Cargo.toml no longer declares `{ORACLE_FEATURE} = [...]` under [features]; \
         update this gate together with the feature",
    );

    let mut offenders: Vec<String> = Vec::new();
    for path in &cargo_tomls {
        let body = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                offenders.push(format!("could not read {}: {e}", path.display()));
                continue;
            }
        };
        let declares = DECLARING_MANIFESTS
            .iter()
            .any(|manifest| path.ends_with(manifest));
        let dev_allowed = !has_benches(&body, path.parent());
        for hit in oracle_feature_hits(&body, declares, dev_allowed) {
            offenders.push(format!("{}: {hit}", path.display()));
        }
    }

    assert!(
        offenders.is_empty(),
        "`{ORACLE_FEATURE}` may be enabled only from a [dev-dependencies] section of a package \
         that builds no benches, so no release binary and no `cargo bench` target (perfcheck \
         runs `cargo bench -p <package>`) compiles the oracle hooks. Offenders:\n{}",
        offenders.join("\n"),
    );
}

/// Whether the package `body` describes builds bench targets: a `[[bench]]`
/// table, or a `benches/` directory beside its manifest, which Cargo
/// discovers on its own. `cargo bench -p <package>` builds that package's
/// dev-dependencies into its benches, so a dev-dependency there that enables
/// the oracle feature would put the hooks into a perf binary.
fn has_benches(body: &str, manifest_dir: Option<&Path>) -> bool {
    body.lines()
        .any(|line| strip_comment(line).starts_with("[[bench]]"))
        || manifest_dir.is_some_and(|dir| dir.join("benches").is_dir())
}

/// Whether `body` declares the oracle feature as a key under `[features]`.
fn oracle_feature_declared(body: &str) -> bool {
    let mut section = String::new();
    for line in body.lines() {
        let code = strip_comment(line);
        if let Some(header) = parse_section_header(code) {
            section = header;
            continue;
        }
        if section == "features" && is_oracle_feature_key(code) {
            return true;
        }
    }
    false
}

/// Every line of `body` that mentions the oracle feature where it may not,
/// as `line N: [section] text`: outside a dev-dependency section, or inside
/// one when `dev_allowed` is false (the package builds benches, see
/// [`has_benches`]). `declares` is true for the [`DECLARING_MANIFESTS`],
/// whose `[features]` key declaring the feature is allowed. Comments are ignored.
/// Line-oriented, so a feature listed on the continuation line of a
/// multi-line array is still caught under its section.
fn oracle_feature_hits(body: &str, declares: bool, dev_allowed: bool) -> Vec<String> {
    let mut hits = Vec::new();
    let mut section = String::new();
    for (index, line) in body.lines().enumerate() {
        let code = strip_comment(line);
        if let Some(header) = parse_section_header(code) {
            section = header;
            continue;
        }
        if !code.contains(ORACLE_FEATURE) {
            continue;
        }
        if is_dev_dependency_section(&section) {
            if !dev_allowed {
                hits.push(format!(
                    "line {}: [{section}] {code} (a package with benches)",
                    index + 1
                ));
            }
            continue;
        }
        if declares && section == "features" && is_oracle_feature_key(code) {
            continue;
        }
        hits.push(format!("line {}: [{section}] {code}", index + 1));
    }
    hits
}

fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or(line).trim()
}

/// `[dev-dependencies]`, `[dev-dependencies.kui]` and their
/// `[target.<cfg>.…]` forms; never a `[workspace.…]` declaration, which
/// every inheriting crate picks up.
fn is_dev_dependency_section(section: &str) -> bool {
    !section.starts_with("workspace") && section.split('.').any(|part| part == "dev-dependencies")
}

/// The line is the `incremental-oracle = [...]` key itself.
fn is_oracle_feature_key(code: &str) -> bool {
    code.split_once('=')
        .is_some_and(|(key, _)| key.trim().trim_matches('"') == ORACLE_FEATURE)
}

#[test]
fn kui_test_is_only_consumed_as_a_dev_dependency() {
    let workspace_root = workspace_root();
    let cargo_tomls = collect_cargo_tomls(&workspace_root);
    assert!(
        cargo_tomls
            .iter()
            .any(|p| p.ends_with("crates/kui-test/Cargo.toml")),
        "test must locate this crate's own Cargo.toml under {}",
        workspace_root.display(),
    );

    let mut offenders: Vec<String> = Vec::new();
    for path in &cargo_tomls {
        let body = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) => {
                offenders.push(format!("could not read {}: {e}", path.display()));
                continue;
            }
        };
        // Skip kui-test's own Cargo.toml — it legitimately references
        // itself in `[package].name`.
        if path.ends_with("crates/kui-test/Cargo.toml") {
            continue;
        }
        // Allow-list internal developer tools that intentionally drive
        // kui-test from a production-graph dep. These crates are perf
        // / measurement binaries, never consumer-facing.
        if path.ends_with("crates/kui-perf-harness/Cargo.toml")
            || path.ends_with("crates/kui-canary/Cargo.toml")
        {
            continue;
        }
        for hit in find_production_hits(&body) {
            offenders.push(format!(
                "{}: {TARGET_CRATE} appears in [{hit}] (production graph)",
                path.display(),
            ));
        }
    }

    assert!(
        offenders.is_empty(),
        "kui-test must only appear as a dev-dependency. Offenders:\n{}",
        offenders.join("\n"),
    );
}

/// Walk the workspace root and return every `Cargo.toml` we find
/// (excluding `target/` and hidden directories).
fn collect_cargo_tomls(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    walk(root, &mut out);
    out
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.file_type() else {
            continue;
        };
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default();
        if name.starts_with('.') || name == "target" {
            continue;
        }
        if meta.is_dir() {
            walk(&path, out);
        } else if name == "Cargo.toml" {
            out.push(path);
        }
    }
}

/// Find every production-graph reference to `kui-test` in a Cargo.toml
/// body. Returns the section names (e.g. `dependencies`,
/// `build-dependencies`, `target."cfg(unix)".dependencies`) in which
/// the hit occurred.
fn find_production_hits(body: &str) -> Vec<String> {
    let mut hits = Vec::new();
    let mut current_section: Option<String> = None;
    for line in body.lines() {
        let trimmed = line.trim();
        if let Some(section) = parse_section_header(trimmed) {
            current_section = Some(section);
            continue;
        }
        let Some(section) = &current_section else {
            continue;
        };
        if !is_production_dep_section(section) {
            continue;
        }
        if line_mentions_target(trimmed) {
            hits.push(section.clone());
        }
    }
    hits
}

/// Detect `[section.name]` or `[section.name.subsection]` header lines.
/// Returns the inner section path or `None` for non-header lines.
fn parse_section_header(line: &str) -> Option<String> {
    let line = line.trim();
    let line = line.split('#').next().unwrap_or(line).trim();
    if line.starts_with("[[") {
        return None; // [[bin]] array tables — we don't care
    }
    let stripped = line.strip_prefix('[')?.strip_suffix(']')?;
    Some(stripped.to_string())
}

/// Returns true for sections that contribute to the production graph:
/// `[dependencies]`, `[build-dependencies]`, and any
/// `[target.<cfg>.dependencies]` / `[target.<cfg>.build-dependencies]`.
/// `[dev-dependencies]` / `[target.<cfg>.dev-dependencies]` are
/// excluded. `[workspace.dependencies]` and
/// `[workspace.dev-dependencies]` are *declarations*, not graph
/// memberships — they're excluded because what matters is whether a
/// crate-level `[dependencies] foo.workspace = true` references them.
fn is_production_dep_section(section: &str) -> bool {
    if section.starts_with("workspace") {
        return false;
    }
    let last = section.rsplit('.').next().unwrap_or(section);
    matches!(last, "dependencies" | "build-dependencies")
}

/// Detect a key/value pair inside a section that references
/// `kui-test`. Matches both shorthand (`kui-test = "..."`) and table
/// form (`kui-test = { ... }` / `kui-test.workspace = true`).
fn line_mentions_target(line: &str) -> bool {
    // Strip inline comments.
    let line = line.split('#').next().unwrap_or(line).trim();
    if line.is_empty() {
        return false;
    }
    // Match the key as the first identifier on the line (everything
    // before the first `=`, then take the first dotted segment of
    // that).
    let lhs = line.split_once('=').map_or(line, |(k, _)| k).trim();
    let first_segment = lhs.split('.').next().unwrap_or(lhs).trim();
    // Strip surrounding quotes if present (TOML keys can be quoted).
    let first_segment = first_segment.trim_matches('"');
    first_segment == TARGET_CRATE
}

/// Find the workspace root by walking up from the test's manifest dir
/// until we find a `Cargo.toml` containing `[workspace]`.
fn workspace_root() -> PathBuf {
    let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    loop {
        let candidate = p.join("Cargo.toml");
        if let Ok(s) = fs::read_to_string(&candidate)
            && s.contains("[workspace]")
        {
            return p;
        }
        assert!(
            p.pop(),
            "could not find workspace root from {}",
            p.display()
        );
    }
}

#[cfg(test)]
mod self_tests {
    //! Negative-control tests for the parser. These ensure that if a
    //! consumer ever moves `kui-test` from `[dev-dependencies]` to
    //! `[dependencies]`, the gate above fires.

    use super::*;

    const FIXTURE_OK: &str = r#"
[package]
name = "consumer"

[dependencies]
serde = "1"

[dev-dependencies]
kui-test = { path = "../kui-test" }
"#;

    const FIXTURE_BAD_DEPS: &str = r#"
[package]
name = "consumer"

[dependencies]
kui-test = "0.1"
"#;

    const FIXTURE_BAD_BUILD: &str = r#"
[package]
name = "consumer"

[build-dependencies]
kui-test = { workspace = true }
"#;

    const FIXTURE_BAD_TARGET_DEP: &str = r#"
[package]
name = "consumer"

[target."cfg(unix)".dependencies]
kui-test = { path = "../kui-test" }
"#;

    const FIXTURE_OK_TARGET_DEV: &str = r#"
[package]
name = "consumer"

[target."cfg(unix)".dev-dependencies]
kui-test = { path = "../kui-test" }
"#;

    const FIXTURE_WORKSPACE_DECL: &str = r#"
[workspace]
members = ["crates/*"]

[workspace.dependencies]
kui-test = { path = "crates/kui-test" }
"#;

    const FIXTURE_WORKSPACE_INHERIT_DEV: &str = r#"
[package]
name = "consumer"

[dev-dependencies]
kui-test.workspace = true
"#;

    const FIXTURE_WORKSPACE_INHERIT_PROD: &str = r#"
[package]
name = "consumer"

[dependencies]
kui-test.workspace = true
"#;

    #[test]
    fn no_hits_when_only_in_dev_dependencies() {
        assert!(find_production_hits(FIXTURE_OK).is_empty());
    }

    #[test]
    fn hits_when_in_plain_dependencies() {
        let hits = find_production_hits(FIXTURE_BAD_DEPS);
        assert_eq!(hits, vec!["dependencies".to_string()]);
    }

    #[test]
    fn hits_when_in_build_dependencies() {
        let hits = find_production_hits(FIXTURE_BAD_BUILD);
        assert_eq!(hits, vec!["build-dependencies".to_string()]);
    }

    #[test]
    fn hits_when_in_target_specific_production_deps() {
        let hits = find_production_hits(FIXTURE_BAD_TARGET_DEP);
        assert_eq!(hits, vec![r#"target."cfg(unix)".dependencies"#.to_string()]);
    }

    #[test]
    fn no_hits_when_only_in_target_specific_dev_deps() {
        assert!(find_production_hits(FIXTURE_OK_TARGET_DEV).is_empty());
    }

    #[test]
    fn no_hits_for_workspace_dependency_declaration() {
        // [workspace.dependencies] is a *declaration* of available
        // versions, not a graph membership. Crates that inherit it
        // via `.workspace = true` are what we actually check.
        assert!(find_production_hits(FIXTURE_WORKSPACE_DECL).is_empty());
    }

    #[test]
    fn no_hits_when_workspace_inherited_in_dev_deps() {
        assert!(find_production_hits(FIXTURE_WORKSPACE_INHERIT_DEV).is_empty());
    }

    #[test]
    fn hits_when_workspace_inherited_in_production_deps() {
        let hits = find_production_hits(FIXTURE_WORKSPACE_INHERIT_PROD);
        assert_eq!(hits, vec!["dependencies".to_string()]);
    }

    const ORACLE_KUI_OK: &str = r#"
[package]
name = "kui"

[features]
default = []
# `incremental-oracle` hooks, off by default
incremental-oracle = []
"#;

    const ORACLE_KUI_DEFAULT: &str = r#"
[package]
name = "kui"

[features]
default = ["incremental-oracle"]
incremental-oracle = []
"#;

    const ORACLE_KUI_IMPLIED: &str = r#"
[package]
name = "kui"

[features]
default = ["testing"]
testing = [
    "incremental-oracle",
]
incremental-oracle = []
"#;

    const ORACLE_CONSUMER_DEV: &str = r#"
[package]
name = "kui-test"

[dependencies]
kui = { path = "../kui", features = ["devtools"] }

[dev-dependencies]
kui = { path = "../kui", features = ["devtools", "incremental-oracle"] }

[target."cfg(unix)".dev-dependencies.kui]
path = "../kui"
features = ["incremental-oracle"]
"#;

    const ORACLE_CONSUMER_PROD: &str = r#"
[package]
name = "kui-test"

[dependencies]
kui = { path = "../kui", features = [
    "devtools",
    "incremental-oracle",
] }
"#;

    const ORACLE_CONSUMER_FORWARD: &str = r#"
[package]
name = "kui-test"

[features]
oracle = ["kui/incremental-oracle"]
"#;

    const ORACLE_WORKSPACE_DECL: &str = r#"
[workspace]
members = ["crates/*"]

[workspace.dependencies]
kui = { path = "crates/kui", features = ["incremental-oracle"] }
"#;

    #[test]
    fn oracle_declaration_and_dev_dependency_use_pass() {
        assert!(oracle_feature_declared(ORACLE_KUI_OK));
        assert!(oracle_feature_hits(ORACLE_KUI_OK, true, true).is_empty());
        assert!(oracle_feature_hits(ORACLE_CONSUMER_DEV, false, true).is_empty());
    }

    #[test]
    fn oracle_in_kuis_default_list_is_caught() {
        assert_eq!(
            oracle_feature_hits(ORACLE_KUI_DEFAULT, true, true),
            vec![r#"line 6: [features] default = ["incremental-oracle"]"#.to_string()]
        );
    }

    #[test]
    fn oracle_implied_by_another_feature_is_caught() {
        assert_eq!(
            oracle_feature_hits(ORACLE_KUI_IMPLIED, true, true),
            vec![r#"line 8: [features] "incremental-oracle","#.to_string()]
        );
    }

    #[test]
    fn oracle_in_production_dependencies_is_caught() {
        assert_eq!(
            oracle_feature_hits(ORACLE_CONSUMER_PROD, false, true),
            vec![r#"line 8: [dependencies] "incremental-oracle","#.to_string()]
        );
    }

    #[test]
    fn oracle_forwarded_by_a_consumer_feature_is_caught() {
        assert_eq!(
            oracle_feature_hits(ORACLE_CONSUMER_FORWARD, false, true).len(),
            1
        );
    }

    #[test]
    fn oracle_in_a_workspace_declaration_is_caught() {
        assert_eq!(
            oracle_feature_hits(ORACLE_WORKSPACE_DECL, false, true).len(),
            1
        );
    }

    #[test]
    fn oracle_declared_only_in_kuis_manifest() {
        // The declaration key is allowed in kui's own manifest only.
        assert_eq!(oracle_feature_hits(ORACLE_KUI_OK, false, true).len(), 1);
    }

    const ORACLE_BENCHED_DEV: &str = r#"
[package]
name = "kui-perf-harness"

[dev-dependencies]
kui = { path = "../kui", features = ["incremental-oracle"] }

[[bench]]
name = "frame_steady_state"
harness = false
"#;

    #[test]
    fn oracle_enabled_from_the_dev_dependencies_of_a_benched_package_is_caught() {
        // `cargo bench -p kui-perf-harness` would build the dev-dependency's
        // features into the bench binary perfcheck times.
        let dev_allowed = !has_benches(ORACLE_BENCHED_DEV, None);
        assert!(
            !dev_allowed,
            "a [[bench]] table means the package builds benches"
        );
        assert_eq!(
            oracle_feature_hits(ORACLE_BENCHED_DEV, false, dev_allowed),
            vec![
                r#"line 6: [dev-dependencies] kui = { path = "../kui", features = ["incremental-oracle"] } (a package with benches)"#
                    .to_string()
            ]
        );
        // The same dev-dependency in a package without benches passes.
        assert!(!has_benches(ORACLE_CONSUMER_DEV, None));
        assert!(oracle_feature_hits(ORACLE_CONSUMER_DEV, false, true).is_empty());
    }

    #[test]
    fn a_benches_directory_counts_as_benches() {
        let kui_dir = workspace_root().join("crates/kui");
        assert!(
            kui_dir.join("benches").is_dir(),
            "kui has a benches/ directory; update this self-test if it moved"
        );
        assert!(has_benches("[package]\nname = \"kui\"\n", Some(&kui_dir)));
    }
}
