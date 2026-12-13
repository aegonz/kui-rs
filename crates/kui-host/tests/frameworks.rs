//! The system frameworks `kui-host` links by hand are a reviewed list
//! (host-seam note §6).
//!
//! The dependency gate holds the host's packages to an exact list, so a new
//! `objc2-*` binding needs a reviewed row. A `#[link(name = …)]` in the
//! host's own source needs no package, so it would bypass that gate: this
//! test holds every name linked in `src/` to the list below. A service PR
//! that links a framework adds it here, reviewed (the type-identifier
//! framework with the panels, Security with the Keychain).
//!
//! The note's list started at AudioToolbox alone; the host already linked
//! AppKit (the text view's `NSTextInputContext` symbols) and Carbon (secure
//! input), so the list held all three as found when the check landed.
//! Security joined with the Keychain seam (B6, `app/services/keychain.rs`),
//! UniformTypeIdentifiers with the panels (`app/services/panels.rs`:
//! the `UTType` class, looked up at run time). ColorSync joined with
//! window placement (`window/placement.rs`, design 1.12 §3.7, S1b): a
//! display's UUID, `CGDisplayCreateUUIDFromDisplayID`, which CoreGraphics'
//! headers declare and only ColorSync exports (its `.tbd` in the SDK); no
//! binding package has it.

use std::collections::BTreeSet;
use std::path::Path;

/// The frameworks the host's source may link by hand.
const REVIEWED: &[&str] = &[
    "AppKit",
    "AudioToolbox",
    "Carbon",
    "ColorSync",
    "Security",
    "UniformTypeIdentifiers",
];

#[test]
fn the_frameworks_linked_by_hand_are_the_reviewed_list() {
    let mut found = BTreeSet::new();
    scan(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    let reviewed: BTreeSet<String> = REVIEWED.iter().map(|&name| name.to_owned()).collect();
    assert_eq!(
        found, reviewed,
        "a framework linked by hand needs a reviewed row here"
    );
}

/// The scan reads each spelling a `link` attribute takes; a planted one is
/// found, so the check above cannot pass by reading nothing.
#[test]
fn the_scan_finds_a_planted_link() {
    let planted = concat!(
        "#[cfg(not(test))]\n",
        "#[link(name = \"Security\", kind = \"framework\")]\n",
        "unsafe extern \"C\" {}\n",
        "#[link( kind = \"framework\", name=\"UniformTypeIdentifiers\" )]\n",
        "// #[link(name = \"Commented\")] still counts: a reviewer reads it\n",
    );
    assert_eq!(
        names(planted),
        ["Security", "UniformTypeIdentifiers", "Commented"]
    );
    assert!(names("#[linkage = \"weak\"]\nfn link_name() {}").is_empty());
}

/// Every name linked in the `.rs` files under `dir`.
fn scan(dir: &Path, found: &mut BTreeSet<String>) {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            scan(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let source = std::fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            found.extend(names(&source));
        }
    }
}

/// The `name = "…"` of each `#[link(…)]` attribute in `source`, in order.
fn names(source: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find("#[link(") {
        let attribute = &rest[at + "#[link(".len()..];
        let end = attribute.find(")]").unwrap_or(attribute.len());
        let inner = &attribute[..end];
        if let Some(name) = inner.split(',').find_map(|part| {
            let (key, value) = part.split_once('=')?;
            (key.trim() == "name").then(|| value.trim().trim_matches('"').to_owned())
        }) {
            names.push(name);
        }
        rest = &attribute[end..];
    }
    names
}
