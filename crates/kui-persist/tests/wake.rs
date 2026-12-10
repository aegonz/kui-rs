//! A save the thread refuses still leaves the next change to wake it. Its
//! own test binary, so no other test's store wakes the thread for it.

use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use kui_persist::{Persisted, Pull, SaveError, Store, StoreOptions};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Prefs {
    size: u32,
}

impl Persisted for Prefs {
    const NAME: &'static str = "prefs";
    const VERSION: u32 = 1;
}

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("kui-persist-wake-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quick() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_millis(20),
        ceiling: Duration::from_millis(100),
        ..StoreOptions::default()
    }
}

/// The `size` the file holds, if it holds one.
fn saved(dir: &Path) -> Option<u64> {
    let bytes = std::fs::read(dir.join("prefs.json")).ok()?;
    serde_json::from_slice::<serde_json::Value>(&bytes).ok()?["data"]["size"].as_u64()
}

fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(5);
    while Instant::now() < end {
        if done() {
            return true;
        }
        thread::sleep(Duration::from_millis(2));
    }
    done()
}

static FAIL: AtomicBool = AtomicBool::new(false);

/// After a torn update the thread refuses the save; a `set` after it is
/// still saved by the thread on its own, with no flush. After a pull that
/// panicked, a `touch` is, once the pull completes.
#[test]
fn a_refused_save_still_wakes_for_the_next_change() {
    let dir = Folder::new("torn");
    let (store, _) = Store::<Prefs>::open(&dir.0, quick()).expect("open");
    store.set(Prefs { size: 13 });
    assert!(eventually(|| saved(&dir.0) == Some(13)));
    let torn = panic::catch_unwind(AssertUnwindSafe(|| {
        store.update(|p| {
            p.size = 99;
            panic!("an edit that fails part way");
        });
    }));
    assert!(torn.is_err());
    store.touch();
    assert!(eventually(
        || store.last_error() == Some(SaveError::Interrupted)
    ));
    store.set(Prefs { size: 17 });
    assert!(
        eventually(|| saved(&dir.0) == Some(17)),
        "the change after a refused save was never saved"
    );
    drop(store);

    let dir = Folder::new("pull");
    let pull: Pull<Prefs> = Box::new(|p| {
        assert!(!FAIL.load(Ordering::Relaxed), "the source failed");
        p.size = 21;
    });
    let (store, _) = Store::<Prefs>::open_with_pull(&dir.0, quick(), pull).expect("open");
    FAIL.store(true, Ordering::Relaxed);
    store.touch();
    assert!(eventually(
        || store.last_error() == Some(SaveError::Interrupted)
    ));
    FAIL.store(false, Ordering::Relaxed);
    store.touch();
    assert!(
        eventually(|| saved(&dir.0) == Some(21)),
        "the touch after a panicked pull was never saved"
    );
}
