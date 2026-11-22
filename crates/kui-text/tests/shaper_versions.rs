//! `TextShaping::Numeric` turns off a fixed list of OpenType features
//! (`calt`, `liga`, `clig`, `kern`, `rand`) and turns on `tnum`. That list
//! is correct only against the features the shaper enables by default: a
//! shaper release that turns on another position-dependent feature would
//! change numeric text with no other test going red. This test fails when
//! the locked version of cosmic-text or of its shaper changes, so a bump
//! forces that list to be checked again.

use std::path::Path;

/// The versions the numeric feature list was checked against.
const CHECKED: [(&str, &str); 2] = [("cosmic-text", "0.19.0"), ("harfrust", "0.5.2")];

/// Every version of `name` in the lock file.
fn locked_versions(lock: &str, name: &str) -> Vec<String> {
    let name_line = format!("name = \"{name}\"");
    let mut versions = Vec::new();
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line.trim() == name_line {
            let version = lines
                .next()
                .and_then(|line| line.trim().strip_prefix("version = \""))
                .and_then(|rest| rest.strip_suffix('"'))
                .unwrap_or_else(|| panic!("no version line after {name_line}"));
            versions.push(version.to_owned());
        }
    }
    versions
}

#[test]
fn the_numeric_feature_list_was_checked_against_the_locked_shaper() {
    let lock_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.lock");
    let lock = std::fs::read_to_string(&lock_path)
        .unwrap_or_else(|error| panic!("read {}: {error}", lock_path.display()));
    for (name, checked) in CHECKED {
        let locked = locked_versions(&lock, name);
        assert_eq!(
            locked,
            [checked],
            "the locked {name} is {locked:?}, but TextShaping::Numeric's feature list \
             (crates/kui-text/src/style.rs, NUMERIC_FEATURES) was checked against {name} \
             {checked}. Re-check that list against the new shaper's default features (a \
             default-on feature that depends on position must be turned off), and the \
             numeric proof's walk (crates/kui-text/src/numeric/walk.rs: its default feature \
             list, stages, the morx rule and the kerning gates) against the new shaper, then \
             update CHECKED in this test."
        );
    }
}
