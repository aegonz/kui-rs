//! The session's disk rules (design 1.12, test 67): the headless harness
//! touches no app data. Its identity is a scratch one, carried by its fake
//! host, whose data folder is a path under the temporary folder that a
//! harness run never reads or makes.

use kui_app::testing::{Env, Harness};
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
