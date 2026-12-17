//! The `persist` feature, the one switch (design 1.12 §3.8, §11's facade
//! row): an app built with it, and with no line of its own about keeping
//! anything, gets back what its views remembered at the last launch. Each
//! launch here is a harness window whose session is kept on disk, as a
//! runner keeps it (`Harness::with_session`), ended as a run ends
//! (`Harness::end_run`); the next on the same data folder is the app's
//! relaunch.

// The facade takes no dev-dependency (kui-core's `tests/dependency_gate.rs`):
// these run with `--features testing`, and in a workspace test run, where
// kui-reference's dev-dependency turns `testing` on.
#![cfg(all(feature = "testing", feature = "default-theme", feature = "persist"))]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use kui::prelude::*;
use kui::testing::{Env, Harness, fonts_for};

const THEME: Theme = kui::theme_rubber::THEME;

/// A value the app's setup remembers.
const SPLIT: RememberKey = RememberKey::new("ledger.split");
/// A value the app remembers as its window closes.
const TAB: RememberKey = RememberKey::new("ledger.tab");

#[derive(PartialEq)]
struct Blank;

impl Component for Blank {
    fn view(&self, _ui: &mut Ui<'_>) {}
}

/// An app's data folder of the test's own, under the system's temporary
/// folder, removed after the test.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kui-facade-persist-{test}-{}-{n}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// One launch of `app` on the data folder `data`: what its setup reads of
/// the split and the tab the last launch left. It then remembers `split`
/// in its setup and `tab` in a close handler, as its window closes.
fn launch(app: App, data: &Path, split: f64, tab: i64) -> (Option<Remembered>, Option<Remembered>) {
    // The harness's bundled face, so the window's text is the same on every
    // machine: not a line about keeping anything.
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut read = None;
    let harness = Harness::with_session(Env::PANEL, app.options(), data, |cx| {
        app.setup(cx, |setup| {
            let split_slot = setup.remember_slot(SPLIT, 0);
            let tab_slot = setup.remember_slot(TAB, 0);
            read = Some((setup.restored(split_slot), setup.restored(tab_slot)));
            setup.remember(split_slot, Remembered::Num(split));
            setup.on_close(move |lease| lease.remember(tab_slot, Remembered::Int(tab)));
            Blank
        })
    });
    harness.end_run();
    read.expect("the setup ran")
}

/// The app is `App::new(THEME)` and nothing else about its session: the
/// first launch finds nothing, each relaunch reads what the launch before
/// it remembered, its setup's value and its close handler's.
#[test]
fn an_app_with_persist_restores_what_it_remembered_across_a_relaunch() {
    let data = Folder::new("relaunch");
    assert_eq!(
        launch(App::new(THEME), data.path(), 0.28, 2),
        (None, None),
        "a first launch restores nothing"
    );
    assert!(
        data.path().join("kui").join("session.json").is_file(),
        "the first launch saved no session in the app's data folder"
    );
    assert_eq!(
        launch(App::new(THEME), data.path(), 0.5, 3),
        (Some(Remembered::Num(0.28)), Some(Remembered::Int(2))),
        "the relaunch did not restore what the first launch remembered"
    );
    assert_eq!(
        launch(App::new(THEME), data.path(), 0.5, 3),
        (Some(Remembered::Num(0.5)), Some(Remembered::Int(3))),
        "the third launch did not restore the second's"
    );
}

/// The control: an app that turns its session off keeps nothing, and
/// writes nothing in its data folder.
#[test]
fn an_app_whose_session_is_off_keeps_nothing() {
    let data = Folder::new("off");
    let off = || App::new(THEME).session(None);
    assert_eq!(launch(off(), data.path(), 0.28, 2), (None, None));
    assert_eq!(
        launch(off(), data.path(), 0.5, 3),
        (None, None),
        "a window with no session restored a value"
    );
    assert!(
        !data.path().join("kui").exists(),
        "a window with no session wrote in the app's data folder"
    );
}

/// An app that gives its session a new epoch (what its values mean
/// changed) gets none of the last launch's values back; the launch after
/// it, at the same epoch, gets that launch's.
#[test]
fn a_new_epoch_drops_the_last_launch_s_values() {
    let data = Folder::new("epoch");
    let _ = launch(App::new(THEME), data.path(), 0.28, 2);
    let next = || {
        App::new(THEME).session(Some(SessionOptions {
            epoch: 1,
            ..SessionOptions::default()
        }))
    };
    assert_eq!(
        launch(next(), data.path(), 0.5, 3),
        (None, None),
        "values remembered under epoch 0 were restored at epoch 1"
    );
    assert_eq!(
        launch(next(), data.path(), 0.6, 4),
        (Some(Remembered::Num(0.5)), Some(Remembered::Int(3)))
    );
}
