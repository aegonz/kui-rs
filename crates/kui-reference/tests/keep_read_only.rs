//! A read-only store keeps nothing ([`Keep::keep`]): a file a newer build
//! wrote opens read-only at the defaults (as a folder another instance
//! holds opens read-only), the window's close changes nothing in it, and
//! the run's exit flush has nothing to refuse. Its own test binary: a
//! change to a read-only store marks the whole process.

mod common;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use common::open;
use kui::app::LastLaunch;
use kui::persist::{Flushed, flush_all};
use kui::testing::{Env, Harness, fonts_for};
use kui_reference::app;
use kui_reference::basics::{Kept, Reference, format_count};

/// A scratch data folder, removed on drop.
struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_read_only_store_keeps_nothing_and_its_flush_refuses_nothing() {
    let folder = Folder(std::env::temp_dir().join(format!(
        "kui-reference-keep-read-only-{}",
        std::process::id()
    )));
    let _ = std::fs::remove_dir_all(&folder.0);
    {
        let keep = open(LastLaunch::Restored, &folder.0);
        keep.keep(Kept {
            count: 5,
            name: "Saved".to_owned(),
            note: String::new(),
        });
        assert!(matches!(
            flush_all(Duration::from_mins(2)),
            Flushed::Saved | Flushed::Clean
        ));
    }
    // A newer build's file: version 2 of a type at version 1.
    let file = folder.0.join("reference.json");
    let text = std::fs::read_to_string(&file).expect("the kept file");
    let newer = ["\"version\":1,", "\"version\": 1,"]
        .iter()
        .find(|old| text.matches(*old).count() == 1)
        .map(|old| text.replacen(old, &old.replace('1', "2"), 1))
        .expect("the file names its version 1 once");
    std::fs::write(&file, &newer).expect("write the newer file");

    let keep = Arc::new(open(LastLaunch::Restored, &folder.0));
    assert!(keep.is_open(), "a newer build's file opens, read-only");
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut harness = Harness::with_options(Env::PANEL, app.options(), |cx| {
        app.setup(cx, |setup| Reference::keeping(setup, &keep))
    });
    let _ = harness.step();
    let screen = *harness
        .body::<kui::widgets::AppRoot<Reference>>(harness.root())
        .expect("window root is AppRoot<Reference>")
        .component();
    let _ = harness
        .core_mut()
        .lease()
        .update(screen.app(), |st, marks| {
            let _ = st.count.set(marks, 9);
            let _ = st.count_text.set(marks, format_count(9));
        });
    let _ = harness.step();
    harness.end_run();

    let flushed = flush_all(Duration::from_mins(2));
    assert!(
        matches!(flushed, Flushed::Clean | Flushed::Saved),
        "the close changed a read-only store, and the exit flush refused it: {flushed:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("the newer file"),
        newer,
        "the run changed a newer build's file"
    );
}
