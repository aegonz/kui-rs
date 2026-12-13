//! The session's disk rules (design 1.12, test 67): the headless harness
//! touches no app data. Its identity is a scratch one, carried by its fake
//! host, whose data folder is a path under the temporary folder that a
//! harness run never reads or makes.

use std::path::Path;
use std::time::SystemTime;

use kui_app::testing::{Env, Harness};
use kui_app::{SessionOptions, WindowOptions};
use kui_core::phase::Body;
use kui_host::app::identity::identity;

/// A root with nothing to show.
struct Blank;

impl Body for Blank {}

/// Test 67, the harness: its identity is a scratch one, not the
/// process's, with a data folder under the temporary folder. (That a run
/// leaves the folder unmade holds trivially here, since nothing in a
/// harness run opens a store; part 2, with a session asked for, is the
/// one that can fail.)
#[test]
fn harness_no_disk() {
    let mut harness = Harness::new(Env::PANEL, Blank);
    let _step = harness.step();
    let scratch = harness.identity().clone();
    assert!(
        scratch.id().starts_with("dev.kui.test."),
        "the harness carries the app's own identity: {}",
        scratch.id()
    );
    let dir = scratch
        .data_dir()
        .expect("a scratch data folder")
        .to_path_buf();
    assert!(
        dir.starts_with(std::env::temp_dir()),
        "the harness's data folder is not a scratch one: {}",
        dir.display()
    );
    assert_ne!(Some(dir.as_path()), identity().data_dir());
    assert_eq!(harness.identity(), &scratch, "one identity per harness");
    assert!(!dir.exists(), "a harness run made {}", dir.display());
}

/// The names and modification times in `dir`, or `None` if it is not
/// there.
fn listing(dir: &Path) -> Option<Vec<(String, SystemTime)>> {
    let entries = std::fs::read_dir(dir).ok()?;
    let mut found: Vec<_> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let modified = entry.metadata().and_then(|m| m.modified()).ok()?;
            Some((entry.file_name().to_string_lossy().into_owned(), modified))
        })
        .collect();
    found.sort();
    Some(found)
}

/// Test 67, the harness asked for a session: it opens none, neither in its
/// own data folder nor in the process identity's.
#[test]
fn harness_with_a_session_opens_none() {
    let process_kui = identity().data_dir().map(|dir| dir.join("kui"));
    let before = process_kui.as_deref().map(listing);
    let options = WindowOptions {
        session: Some(SessionOptions::default()),
        ..WindowOptions::default()
    };
    let mut harness = Harness::with_options(Env::PANEL, options, |_| Blank);
    let _step = harness.step();
    let dir = harness
        .identity()
        .data_dir()
        .expect("a scratch data folder")
        .to_path_buf();
    assert!(
        !dir.exists(),
        "a harness asked for a session made {}",
        dir.display()
    );
    assert_eq!(
        process_kui.as_deref().map(listing),
        before,
        "a harness asked for a session touched the process's session folder"
    );
}
