//! What the reference app keeps across launches ([`Keep`]): the counter and
//! the two fields' text, in its own store, restored at the next launch; and
//! nothing, read or written, in a run that keeps no session
//! (`KUI_SESSION=off`). Each launch is a headless window over a scratch
//! data folder; the run's exit flush is `kui::persist::flush_all`.
//!
//! A read-only store's test lives in `keep_read_only.rs`, its own binary:
//! a change to a read-only store marks the whole process, and every later
//! `flush_all` here would report it.

mod common;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use common::{AppSnapshot, snapshot};
use kui::app::LastLaunch;
use kui::persist::{Flushed, OpenError, flush_all};
use kui::testing::{Env, Harness, fonts_for};
use kui::widgets::AppRoot;
use kui_reference::{FIELD_CAPACITY, INITIAL_SUBMITTED, Keep, Kept, Reference, app, format_count};

/// A scratch data folder, removed on drop.
struct Folder(PathBuf);

impl Folder {
    fn new(test: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kui-reference-keep-{test}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The names, sizes and modification times in `dir`, or `None` if it is
/// not there.
fn listing(dir: &Path) -> Option<Vec<(String, u64, SystemTime)>> {
    let mut found: Vec<_> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let meta = entry.metadata().ok()?;
            let name = entry.file_name().to_string_lossy().into_owned();
            Some((name, meta.len(), meta.modified().ok()?))
        })
        .collect();
    found.sort();
    Some(found)
}

/// The most running time [`open`] tries again for.
const NO_HURRY: Duration = Duration::from_mins(1);

/// [`Keep::try_open_in`] over `dir`, tried again while the folder's store
/// is still closing: the last launch dropped its last handle as it ended,
/// and a pass of the save thread closes it, which a loaded or stopped
/// machine can run later than an open waits (half a second). At most
/// [`NO_HURRY`] of running time: each try counts what passed since the last,
/// but at most a second, so a run the fence stopped counts little of the
/// stop. Any other error fails the test, and so does a store that does not
/// open for a launch that keeps a session.
fn open(last: LastLaunch, dir: &Path) -> Keep {
    let (mut ran, mut at) = (Duration::ZERO, Instant::now());
    loop {
        match Keep::try_open_in(last, Some(dir)) {
            Ok(keep) => {
                assert_eq!(
                    keep.is_open(),
                    last != LastLaunch::Off,
                    "the store in {} is open: {}, for a launch found as {last:?}",
                    dir.display(),
                    keep.is_open()
                );
                return keep;
            }
            Err(OpenError::AlreadyOpen) if ran < NO_HURRY => {
                thread::sleep(Duration::from_millis(5));
                let now = Instant::now();
                ran += now.duration_since(at).min(Duration::from_secs(1));
                at = now;
            }
            Err(e) => panic!("the store in {} did not open: {e:?}", dir.display()),
        }
    }
}

/// One launch of the reference over `dir`, its session found as `last`:
/// its screen as it opens, then `edit` sets the counter and the fields as
/// a user would leave them, and the window closes. Returns the opening
/// screen.
fn launch(dir: &Path, last: LastLaunch, edit: Option<(u32, &str, &str)>) -> AppSnapshot {
    let keep = Arc::new(open(last, dir));
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut harness = Harness::with_options(Env::PANEL, app.options(), |cx| {
        app.setup(cx, |setup| Reference::keeping(setup, &keep))
    });
    let _ = harness.step();
    let screen = *harness
        .body::<AppRoot<Reference>>(harness.root())
        .expect("window root is AppRoot<Reference>")
        .component();
    let opened = snapshot(harness.core_mut(), screen);
    if let Some((count, name, note)) = edit {
        let _ = harness
            .core_mut()
            .lease()
            .update(screen.app(), |st, marks| {
                let _ = st.count.set(marks, count);
                let _ = st.count_text.set(marks, format_count(count));
                let _ = st.name.set_text(marks, name);
                let _ = st.note.set_text(marks, note);
            });
        let _ = harness.step();
    }
    harness.end_run();
    let flushed = flush_all(Duration::from_mins(2));
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "the exit flush did not save: {flushed:?}"
    );
    drop(keep);
    opened
}

fn the_defaults(opened: &AppSnapshot) {
    assert_eq!(
        (opened.count, opened.name.text(), opened.note.text()),
        (0, "", ""),
        "the screen did not open at its defaults"
    );
}

#[test]
fn the_reference_keeps_its_count_and_fields_across_a_relaunch() {
    let folder = Folder::new("relaunch");
    let first = launch(
        &folder.0,
        LastLaunch::Restored,
        Some((3, "Plan", "Draft 1")),
    );
    the_defaults(&first);
    assert!(
        folder.0.join("reference.json").exists(),
        "the first launch kept no reference.json in {}",
        folder.0.display()
    );
    let second = launch(&folder.0, LastLaunch::Restored, Some((4, "Plan B", "")));
    assert_eq!(
        (second.count, second.name.text(), second.note.text()),
        (3, "Plan", "Draft 1"),
        "the relaunch did not restore what the first launch kept"
    );
    let third = launch(&folder.0, LastLaunch::Restored, None);
    assert_eq!(
        (third.count, third.name.text(), third.note.text()),
        (4, "Plan B", ""),
        "the third launch did not restore what the second kept"
    );
    assert_eq!(
        (third.submissions, third.last_submitted.as_str()),
        (0, INITIAL_SUBMITTED),
        "the submissions are not kept: they start over"
    );
}

#[test]
fn the_restored_count_shows_in_its_readout() {
    let folder = Folder::new("readout");
    let _ = launch(&folder.0, LastLaunch::Restored, Some((12, "", "")));
    let keep = Arc::new(open(LastLaunch::Restored, &folder.0));
    let app = app();
    let fonts = fonts_for(&app);
    let app = app.fonts(fonts);
    let mut harness = Harness::with_options(Env::PANEL, app.options(), |cx| {
        app.setup(cx, |setup| Reference::keeping(setup, &keep))
    });
    let _ = harness.step();
    let screen = *harness
        .body::<AppRoot<Reference>>(harness.root())
        .expect("window root is AppRoot<Reference>")
        .component();
    let lease = harness.core_mut().lease();
    let shown = *lease
        .state(screen.app())
        .expect("AppState installed")
        .count_text
        .get(&lease);
    assert_eq!(
        shown,
        format_count(12),
        "the readout does not show the restored count"
    );
}

#[test]
fn a_run_that_keeps_no_session_starts_clean_and_writes_nothing() {
    let folder = Folder::new("off");
    let _ = launch(
        &folder.0,
        LastLaunch::Restored,
        Some((3, "Plan", "Draft 1")),
    );
    let before = listing(&folder.0).expect("the kept run's folder");
    // KUI_SESSION=off: the run reads its session as off (kui-app's test 67,
    // `session_off_env`), and the scope opens no store.
    let off = launch(&folder.0, LastLaunch::Off, Some((7, "Other", "Other")));
    the_defaults(&off);
    assert_eq!(
        listing(&folder.0).as_ref(),
        Some(&before),
        "a run with no session wrote to the data folder"
    );
    let next = launch(&folder.0, LastLaunch::Restored, None);
    assert_eq!(
        (next.count, next.name.text(), next.note.text()),
        (3, "Plan", "Draft 1"),
        "the run with no session changed what the app keeps"
    );

    let fresh = Folder::new("off-fresh");
    the_defaults(&launch(
        &fresh.0,
        LastLaunch::Off,
        Some((7, "Other", "Other")),
    ));
    assert!(
        !fresh.0.exists(),
        "a run with no session made its data folder {}",
        fresh.0.display()
    );
}

#[test]
fn the_store_opens_with_a_session_and_a_folder() {
    let folder = Folder::new("opens");
    assert!(!Keep::open_in(LastLaunch::Restored, None).is_open());
    assert!(!Keep::open_in(LastLaunch::Off, Some(&folder.0)).is_open());
    assert!(
        Keep::open_in(LastLaunch::DiedRestoring, Some(&folder.0)).is_open(),
        "a launch that died restoring the window keeps the app's store"
    );
}

#[test]
fn a_store_that_cannot_open_says_why() {
    let folder = Folder::new("held");
    let held = Keep::open_in(LastLaunch::Restored, Some(&folder.0));
    assert!(held.is_open(), "the first open keeps the app's store");
    let refused = Keep::try_open_in(LastLaunch::Restored, Some(&folder.0));
    assert!(
        matches!(refused, Err(OpenError::AlreadyOpen)),
        "a second open of a held store did not report it: {refused:?}"
    );
    assert!(
        !Keep::open_in(LastLaunch::Restored, Some(&folder.0)).is_open(),
        "open_in keeps nothing when the store cannot open"
    );
    assert!(
        matches!(
            Keep::try_open_in(LastLaunch::Off, Some(&folder.0)),
            Ok(ref keep) if !keep.is_open()
        ),
        "a run that keeps no session opens no store and no error"
    );
    drop(held);
    assert!(
        open(LastLaunch::Restored, &folder.0).is_open(),
        "the store did not open again once its holder closed"
    );
}

#[test]
fn a_kept_text_is_cut_to_what_a_field_holds() {
    let folder = Folder::new("clamp");
    // One byte, then two-byte characters: the field's last byte falls
    // inside one, so the cut steps back to its start.
    let long = format!("a{}", "é".repeat(FIELD_CAPACITY));
    {
        let keep = open(LastLaunch::Restored, &folder.0);
        keep.keep(Kept {
            count: 1,
            name: long.clone(),
            note: "one\nline".to_owned(),
        });
        assert!(matches!(
            flush_all(Duration::from_mins(2)),
            Flushed::Saved | Flushed::Clean
        ));
    }
    let opened = launch(&folder.0, LastLaunch::Restored, None);
    assert_eq!(
        opened.name.text(),
        &long[..FIELD_CAPACITY - 1],
        "the kept name was not cut to the field's capacity on a character's boundary"
    );
    assert!(
        !opened.note.text().contains('\n'),
        "a kept note broke the single-line field: {:?}",
        opened.note.text()
    );
}
