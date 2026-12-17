//! A store opened and closed again and again costs each open the same
//! allocations, and frees them all on the calling thread: the save thread's
//! list of stores does not grow with the opens, nor keep their memory. Its
//! own test binary, with a counting allocator, so no other test's store
//! wakes the thread or allocates on this one.

use std::path::PathBuf;
use std::time::Duration;

use kui_counters::alloc::{Counting, Counts, Snapshot};
use kui_persist::{Flushed, Opened, Persisted, Store, StoreOptions, save_thread_passes};
use serde::{Deserialize, Serialize};

#[path = "../src/tests/time.rs"]
mod time;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Prefs {
    size: u32,
    keys: Vec<String>,
}

impl Persisted for Prefs {
    const NAME: &'static str = "prefs";
    const VERSION: u32 = 1;
}

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// No quiet period or ceiling passes while the test runs: a store that is
/// not changed never wakes the save thread.
fn manual() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_hours(1),
        ceiling: Duration::from_hours(1),
        ..StoreOptions::default()
    }
}

/// One open that loads the file, and the store's close, clean.
fn reopen(folder: &Folder) {
    let (store, opened) = Store::<Prefs>::open(&folder.0, manual()).expect("open");
    assert_eq!(opened, Opened::Loaded);
    drop(store);
}

/// The calling thread's counts over `opens` opens.
fn counted(folder: &Folder, opens: u32) -> Counts {
    let start = Snapshot::now();
    for _ in 0..opens {
        reopen(folder);
    }
    Snapshot::now().since(start).region(0)
}

/// Two runs of 64 opens, each after the other with the thread parked
/// throughout, count the same; and each frees what it allocated (the store
/// one open leaves listed is freed by the next).
#[test]
fn each_open_costs_the_same_and_frees_its_store() {
    let folder =
        Folder(std::env::temp_dir().join(format!("kui-persist-reopen-{}", std::process::id())));
    let _ = std::fs::remove_dir_all(&folder.0);
    {
        let (store, _) = Store::<Prefs>::open(&folder.0, manual()).expect("open");
        store.set(Prefs {
            size: 3,
            keys: (0..16).map(|i| format!("key-{i}")).collect(),
        });
        assert_eq!(store.flush(time::WALL), Flushed::Saved);
    }
    // The flush's pass ends and the thread parks (its pass count settles);
    // no open after it wakes the thread, so no pass runs in the runs below.
    time::settled(save_thread_passes);
    for _ in 0..8 {
        reopen(&folder);
    }
    let passes = save_thread_passes();
    let first = counted(&folder, 64);
    let second = counted(&folder, 64);
    // A pass would free the closed store's block on the save thread, not
    // here: the counts below are only exact without one.
    assert_eq!(
        save_thread_passes(),
        passes,
        "the save thread ran a pass during the runs"
    );
    assert_eq!(first, second, "two runs of opens counted differently");
    assert_eq!(
        (first.deallocs, first.dealloc_bytes),
        (first.allocs, first.alloc_bytes),
        "the opens kept memory they allocated"
    );
}
