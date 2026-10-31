//! KUI v2 frame-loop gate (test-harness plan HA2; test-spine map D5).
//!
//! A frame is opened, fired and recorded in one place: `FrameStep::run`,
//! under the window's scheduler (design.md §2 "Enforced by construction",
//! rules 1, 4 and 5). This gate scans every workspace package's `src/`,
//! `tests/` and `benches/` (under `crates/` and `examples/`) for the three
//! calls that do that by hand: a scheduler fire, the container's animation
//! clock set from outside a frame, and a frame recorded outside the step.
//! A hit outside [`EXCLUDED`] fails unless [`PENDING`] lists its file, its
//! needle and the exact count, with the PR that removes it. A listed site
//! that is gone fails too, so each PR that migrates a site shrinks
//! `PENDING`; HA6 empties it.
//!
//! Matching is textual. Each needle is a method-call pattern with no
//! argument, because several calls break the line right after the
//! opening parenthesis. Comment lines are skipped. In kui's own sources
//! an inline module under `#[cfg(test)]` or `#[cfg(all(test, ..))]` is
//! unit test code and is skipped too, up to its closing brace; the
//! production code after it is read. An out-of-line `#[cfg(test)] mod
//! name;` skips nothing: its file is a unit test file by name (`tests.rs`,
//! `tests/`) or is read as any other. The needles and the self-tests'
//! samples are built with `concat!` or `format!`, so this file holds no
//! needle and needs no exclusion of its own.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// A scheduler fire. The code has no `SchedulerBinding::fire(` call, so the
/// needle is the method call (index `:744-753`).
const FIRE: &str = concat!(".fi", "re(");
/// The container's animation clock, set from outside a frame.
const SET_ANIMATION_TIME: &str = concat!(".set_animation", "_time(");
/// A frame recorded outside the step.
const RENDER_OWNED_SNAPSHOT: &str = concat!("render_owned", "_snapshot");

const NEEDLES: [&str; 3] = [FIRE, SET_ANIMATION_TIME, RENDER_OWNED_SNAPSHOT];

/// Workspace-relative path prefixes that call the needles on purpose
/// (index `:744-753`). kui's unit tests are excluded by rule: see
/// [`is_kui_unit_test_file`] and [`scanned_lines`].
const EXCLUDED: &[&str] = &[
    // The frame step: the one place a frame is opened and recorded.
    "crates/kui/src/app/frame_step.rs",
    // The binding and the registry define `fire`.
    "crates/kui/src/scheduler/",
    // The production forwarders that call `set_animation_time` and
    // `render_owned_snapshot`. `component/context.rs` and
    // `render/context.rs` only define `set_animation_time` (no needle
    // matches a definition), so they are not excluded.
    "crates/kui/src/view_host/container.rs",
    "crates/kui/src/view_host/container/rebuild.rs",
    // The anchored-overlay refresh hands the container's animation time to
    // its build context.
    "crates/kui/src/view_host/container/overlay_integration.rs",
    // kui's benches drive the binding directly.
    "crates/kui/benches/",
    // Names the removed V1 surfaces.
    "crates/kui/tests/v2_deleted_surface_gate.rs",
];

/// `(path, needle, count, removed by)`: the sites still to migrate.
const PENDING: &[(&str, &str, usize, &str)] = &[
    (
        "crates/kui-test/src/harness.rs",
        SET_ANIMATION_TIME,
        3,
        "HA6: the legacy pump",
    ),
    (
        "crates/kui-test/src/harness.rs",
        FIRE,
        1,
        "HA6: the legacy pump",
    ),
    (
        "crates/kui-test/tests/shader_modifiers.rs",
        FIRE,
        2,
        "HA3: the animation's own binding",
    ),
    (
        "crates/kui-canary/src/scenes/rs02_replay.rs",
        FIRE,
        1,
        "HA4: the readout test's hand-built frame",
    ),
    (
        "crates/kui/src/app/window_task.rs",
        RENDER_OWNED_SNAPSHOT,
        1,
        "HA6: the devtools screenshot",
    ),
];

#[test]
fn frames_are_opened_only_by_the_frame_step() {
    let root = workspace_root();
    let mut found: BTreeMap<(String, &str), Vec<usize>> = BTreeMap::new();
    for file in workspace_sources(&root) {
        let relative = relative_path(&root, &file);
        if is_excluded(&relative) {
            continue;
        }
        let body = fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("could not read {relative}: {error}"));
        for (line_number, line) in scanned_lines(&relative, &body) {
            for needle in NEEDLES {
                for _ in 0..line.matches(needle).count() {
                    found
                        .entry((relative.clone(), needle))
                        .or_default()
                        .push(line_number);
                }
            }
        }
    }

    let mut problems = Vec::new();
    for ((path, needle), lines) in &found {
        match PENDING.iter().find(|(p, n, _, _)| p == path && n == needle) {
            None => problems.push(format!(
                "{path}: `{needle}` at line(s) {lines:?}: only FrameStep::run opens a frame; \
                 drive kui-test's Harness (or HeadlessLoop) instead"
            )),
            Some((_, _, expected, by)) if *expected != lines.len() => problems.push(format!(
                "{path}: `{needle}`: PENDING lists {expected} (removed by {by}), found {} at \
                 line(s) {lines:?}; a PR that migrates a site lowers or removes its entry",
                lines.len()
            )),
            Some(_) => {}
        }
    }
    for (path, needle, expected, by) in PENDING {
        if !found.contains_key(&((*path).to_owned(), *needle)) {
            problems.push(format!(
                "{path}: `{needle}`: PENDING lists {expected} (removed by {by}) but none is \
                 left; delete the entry"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "{} frame-loop gate problem(s):\n{}",
        problems.len(),
        problems.join("\n")
    );
}

#[test]
fn needles_match_the_calls_and_nothing_near_them() {
    // Each call is written out in two fragments, apart from the needle it
    // is checked against, so a wrong needle fails here.
    let fire = concat!(
        "        let fired = scheduler.fi",
        "re(&info, &self.activity);"
    );
    assert!(fire.contains(FIRE));
    let split = concat!("        let fired = harness.scheduler().fi", "re(");
    assert!(
        split.contains(FIRE),
        "a call that breaks the line still matches"
    );
    assert!(!"self.harness.fire_deadline(at);".contains(FIRE));
    let clock = concat!("        self.container.set_animation", "_time(info.now);");
    assert!(clock.contains(SET_ANIMATION_TIME));
    let screenshot = concat!(
        "let snap = self.step.container.render_owned",
        "_snapshot_reusing(None);"
    );
    assert!(screenshot.contains(RENDER_OWNED_SNAPSHOT));
    assert!(
        !"    pub fn set_animation_time(&mut self, animation_time: Instant) {"
            .contains(SET_ANIMATION_TIME),
        "a definition is not a call"
    );
}

#[test]
fn comments_and_kuis_unit_tests_are_not_scanned() {
    let body = format!(
        "fn a() {{}}\n// x{FIRE}\n#[cfg(test)]\nmod tests {{\n    fn b() {{ y{FIRE}1); }}\n}}\n"
    );
    let numbers = |relative: &str| -> Vec<usize> {
        scanned_lines(relative, &body)
            .iter()
            .map(|(number, _)| *number)
            .collect()
    };
    assert_eq!(
        numbers("crates/kui/src/a.rs"),
        vec![1],
        "kui's unit-test module is skipped"
    );
    assert_eq!(
        numbers("crates/kui-test/src/a.rs"),
        vec![1, 3, 4, 5, 6],
        "elsewhere only comment lines are skipped"
    );
    assert!(is_excluded(
        "crates/kui/src/view_host/container/tests/text_field.rs"
    ));
    assert!(is_excluded("crates/kui/src/animation/controller/tests.rs"));
    assert!(!is_excluded("crates/kui-test/tests/shader_modifiers.rs"));
    assert!(!is_excluded("crates/kui/src/app/window_task.rs"));
}

#[test]
fn production_code_after_a_test_module_is_scanned() {
    let numbers = |body: &str| -> Vec<usize> {
        scanned_lines("crates/kui/src/a.rs", body)
            .iter()
            .map(|(number, _)| *number)
            .collect()
    };
    let out_of_line = format!("#[cfg(test)]\nmod tests;\n\nfn a() {{ x{FIRE}1); }}\n");
    assert_eq!(
        numbers(&out_of_line),
        vec![1, 2, 3, 4],
        "an out-of-line test module is a file of its own and hides no line here"
    );
    let inline = format!(
        "#[cfg(test)]\nmod tests {{\n    fn b() {{ y{FIRE}1); }}\n}}\n\nfn c() {{ z{FIRE}1); }}\n"
    );
    assert_eq!(
        numbers(&inline),
        vec![5, 6],
        "an inline test module is skipped up to its closing brace, and no further"
    );
    let nested = format!(
        "mod outer {{\n    #[cfg(test)]\n    mod tests {{\n        fn b() {{ y{FIRE}1); }}\n    }}\n    fn c() {{ z{FIRE}1); }}\n}}\n"
    );
    assert_eq!(
        numbers(&nested),
        vec![1, 6, 7],
        "a nested test module closes at its own indentation"
    );
    let one_line = format!("#[cfg(test)]\nmod tests {{}}\nfn c() {{ z{FIRE}1); }}\n");
    assert_eq!(
        numbers(&one_line),
        vec![3],
        "a one-line test module ends on its own line"
    );
}

#[test]
fn a_test_module_that_also_needs_a_feature_is_skipped() {
    let numbers = |body: &str| -> Vec<usize> {
        scanned_lines("crates/kui/src/a.rs", body)
            .iter()
            .map(|(number, _)| *number)
            .collect()
    };
    let gated = format!(
        "#[cfg(all(test, feature = \"metrics\"))]\nmod tests {{\n    fn b() {{ y{FIRE}1); }}\n}}\nfn c() {{ z{FIRE}1); }}\n"
    );
    assert_eq!(
        numbers(&gated),
        vec![5],
        "`all(test, ..)` builds the module only in a test"
    );
    let either = format!(
        "#[cfg(any(test, feature = \"testing\"))]\nmod seams {{\n    fn b() {{ y{FIRE}1); }}\n}}\n"
    );
    assert_eq!(
        numbers(&either),
        vec![1, 2, 3, 4],
        "`any(test, ..)` builds the module outside a test too"
    );
}

#[test]
fn every_workspace_member_is_scanned() {
    let root = workspace_root();
    let manifest =
        fs::read_to_string(root.join("Cargo.toml")).expect("the workspace has a manifest");
    let members = manifest
        .lines()
        .find_map(|line| line.trim_start().strip_prefix("members = ["))
        .expect("the workspace lists its members on one line");
    let scanned: Vec<String> = workspace_sources(&root)
        .iter()
        .map(|file| relative_path(&root, file))
        .collect();
    let mut checked = 0;
    for member in members.split('"').skip(1).step_by(2) {
        let prefix = format!("{}/", member.trim_end_matches("/*"));
        assert!(
            scanned.iter().any(|file| file.starts_with(&prefix)),
            "workspace member `{member}`: no file under {prefix} is scanned"
        );
        checked += 1;
    }
    assert!(checked > 0, "no workspace member found in the manifest");
}

#[test]
fn pending_entries_are_unique_live_and_owned() {
    let mut seen = BTreeSet::new();
    for (path, needle, count, by) in PENDING {
        assert!(NEEDLES.contains(needle), "{path}: not a needle");
        assert!(
            *count > 0,
            "{path}: `{needle}`: a zero count is a removed entry"
        );
        assert!(
            by.starts_with("HA"),
            "{path}: `{needle}`: name the PR that removes it"
        );
        assert!(
            seen.insert((*path, *needle)),
            "{path}: `{needle}` is listed twice"
        );
        assert!(!is_excluded(path), "{path} is both excluded and pending");
    }
}

fn is_excluded(relative: &str) -> bool {
    EXCLUDED.iter().any(|prefix| relative.starts_with(prefix)) || is_kui_unit_test_file(relative)
}

/// kui's unit-test files: `crates/kui/src/**/tests.rs` and
/// `crates/kui/src/**/tests/**`.
fn is_kui_unit_test_file(relative: &str) -> bool {
    relative
        .strip_prefix("crates/kui/src/")
        .is_some_and(|rest| {
            rest == "tests.rs"
                || rest.ends_with("/tests.rs")
                || rest.starts_with("tests/")
                || rest.contains("/tests/")
        })
}

/// The lines the gate reads, numbered from 1. Comment lines are skipped,
/// and in kui's sources so is each inline module that only a test builds
/// (kui's unit tests, see [`builds_only_in_a_test`]), from the attribute to
/// the module's closing brace.
fn scanned_lines<'a>(relative: &str, body: &'a str) -> Vec<(usize, &'a str)> {
    let kui_source = relative.starts_with("crates/kui/src/");
    let lines: Vec<&str> = body.lines().collect();
    let mut scanned = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        let code = line.trim_start();
        if kui_source
            && builds_only_in_a_test(code)
            && let Some(end) = test_module_end(&lines, index)
        {
            index = end + 1;
            continue;
        }
        if !code.starts_with("//") {
            scanned.push((index + 1, line));
        }
        index += 1;
    }
    scanned
}

/// Whether `code` is a `cfg` attribute the gate reads as test-only:
/// `#[cfg(test)]` or `#[cfg(all(test, ..))]`, the two forms kui's unit
/// tests are gated by. An item under any other predicate is read, so one
/// under `any(test, ..)`, which a production build can have, is never
/// skipped.
fn builds_only_in_a_test(code: &str) -> bool {
    code.starts_with("#[cfg(test)]") || code.starts_with("#[cfg(all(test, ")
}

/// The index of the line that closes the inline module gated by the
/// test-only `cfg` at `attribute`: the first line after the `mod` line that
/// is a lone `}` at the `mod` line's indentation (rustfmt's layout), or the
/// last line when there is none. `None` when the attribute gates anything
/// else, an out-of-line `mod name;` included, since that module's lines
/// are in a file of their own.
fn test_module_end(lines: &[&str], attribute: usize) -> Option<usize> {
    let (offset, declaration) = lines[attribute + 1..]
        .iter()
        .enumerate()
        .find(|(_, line)| {
            let line = line.trim_start();
            !line.is_empty() && !line.starts_with("#[") && !line.starts_with("//")
        })?;
    let item = declaration.trim_start();
    let indent = &declaration[..declaration.len() - item.len()];
    let item = ["pub(crate) ", "pub(super) ", "pub "]
        .iter()
        .find_map(|visibility| item.strip_prefix(visibility))
        .unwrap_or(item)
        .trim_end();
    if !item.starts_with("mod ") || item.ends_with(';') {
        return None;
    }
    let start = attribute + 1 + offset;
    if item.ends_with('}') {
        return Some(start);
    }
    let closing = format!("{indent}}}");
    Some(
        lines[start + 1..]
            .iter()
            .position(|line| line.trim_end() == closing)
            .map_or(lines.len() - 1, |offset| start + 1 + offset),
    )
}

/// The directories that hold the workspace's packages, where the root
/// manifest's `members` place them (`every_workspace_member_is_scanned`
/// checks that each member's files are scanned).
const PACKAGE_DIRS: [&str; 2] = ["crates", "examples"];

/// Every `.rs` file under each workspace package's `src/`, `tests/` and
/// `benches/`.
fn workspace_sources(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for packages in PACKAGE_DIRS {
        let entries = fs::read_dir(root.join(packages))
            .unwrap_or_else(|error| panic!("could not read {packages}/: {error}"));
        for entry in entries.flatten() {
            for dir in ["src", "tests", "benches"] {
                collect_rust_files(&entry.path().join(dir), &mut files);
            }
        }
    }
    files.sort();
    files
}

fn collect_rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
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
