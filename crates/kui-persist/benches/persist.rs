//! The stores' rows for `cargo perfcheck` (design 1.12 §6):
//!
//! - `persist/set_burst`: a `set` on a store that is already unsaved: the
//!   value's lock, the change count, no wake of the save thread (a test in
//!   the crate holds the wake count). Bar: 200 ns plus the app's value.
//! - `persist/set_first`: the `set` that makes a saved store unsaved, which
//!   wakes the save thread once. Between two timed sets an untimed flush
//!   finds the same bytes in the file and writes nothing. The thread may
//!   still be ending that flush's pass when the next set wakes it, so a
//!   wake is an unpark of a running or a parked thread. Bar: 5 µs.
//! - `persist/touch_steady`: a `touch` (no lock) on a store already
//!   unsaved: the change count, no wake. The capture of a window's
//!   remembered values and placement pays it at each step end that
//!   changed one.
//! - `persist/touch_first`: the `touch` that makes a saved store unsaved,
//!   which wakes the save thread once (an untimed flush between two, as
//!   `set_first`'s).
//! - `persist/touch_under_save`: touches while the save thread saves the
//!   same store over and over (a 64 KB value, saved with no quiet period,
//!   whose bytes never change, so each save serializes and writes
//!   nothing): most find the burst open, and the first after each save's
//!   first step opens the next and wakes the running thread.
//! - `persist/lock_hold_64k`: the longest hold of a store's lock: one
//!   serialization of a 64 KB value into a kept buffer, the work the save
//!   thread does with the value locked. Bar: 150 µs, recorded.
//! - `persist/save_64k_full`: one save of a 64 KB value with
//!   [`Durability::Full`], through `flush`: serialize, parse back, write,
//!   `F_FULLFSYNC`, link, rename, folder sync. Bar: p99 50 ms, recorded on
//!   the owner's machine (bench profile).
//! - `persist/save_64k_barrier`: the same with [`Durability::Barrier`]:
//!   `F_BARRIERFSYNC` and no folder sync. A flush would add the full sync
//!   that settles ordering-only saves, so the save runs on its own (no
//!   quiet period) and the row times the `set` until the file's identity
//!   changes, which the rename, the save's last step, does. Bar: p99 5 ms,
//!   recorded.
//! - `persist/load_64k`: an open of a 64 KB file on the calling thread:
//!   read, parse and deserialize, the serialization of the loaded value an
//!   open keeps (a later save that writes the same bytes is skipped), the
//!   open's folder and lock checks, and the clean store's close (the
//!   store's own block, which its entry on the save thread's list keeps,
//!   is freed by the next open). Bar: 3 ms.
//!
//! The set rows, the lock hold and the load print one `[alloc-totals]`
//! record each over a fixed sample after a warm-up, counted on the calling
//! thread, so their counts are exact. The two saves are wall-only: their
//! work runs on the save thread; each prints its own p50, p99 and largest
//! time at the end, since a bar names a p99. Wall time is advisory
//! (ADR-001). Every row leaves its store saved, so no save runs after it.

use std::fs;
use std::hint::black_box;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use criterion::{Criterion, SamplingMode, criterion_group, criterion_main};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_persist::{Durability, Flushed, Persisted, Store, StoreOptions};
use serde::{Deserialize, Serialize};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Calls before an allocation sample.
const WARMUP: u64 = 256;
/// Calls in the set rows' allocation samples.
const SAMPLE: u64 = 4_096;
/// Calls in the 64 KB rows' allocation samples.
const SAMPLE_64K: u64 = 64;
/// How long a flush or a save may take before the row fails.
const BOUND: Duration = Duration::from_secs(10);

/// A small value, as a settings store holds: no heap.
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Small {
    size: u32,
    columns: [u16; 8],
}

impl Persisted for Small {
    const NAME: &'static str = "small";
    const VERSION: u32 = 1;
}

impl Small {
    fn new(size: u32) -> Self {
        Self {
            size,
            columns: [120; 8],
        }
    }
}

/// One column of a table's layout.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Column {
    key: String,
    width: u32,
    visible: bool,
}

/// About 64 KB as a store writes it (indented): a table layout.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
struct Layout {
    stamp: u64,
    columns: Vec<Column>,
}

/// Columns in [`Layout::new`]'s value.
const COLUMNS: u32 = 780;

impl Layout {
    fn new(stamp: u64) -> Self {
        Self {
            stamp,
            columns: (0..COLUMNS)
                .map(|i| Column {
                    key: format!("column-{i:04}"),
                    width: 80 + i % 120,
                    visible: i % 3 != 0,
                })
                .collect(),
        }
    }
}

/// The 64 KB rows' type, once per row: a name opens once per folder, and
/// each row has its own folder.
macro_rules! layout_store {
    ($ty:ident, $name:literal) => {
        #[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
        struct $ty(Layout);

        impl Persisted for $ty {
            const NAME: &'static str = $name;
            const VERSION: u32 = 1;
        }
    };
}

layout_store!(FullLayout, "layout_full");
layout_store!(BarrierLayout, "layout_barrier");
layout_store!(LoadLayout, "layout_load");
layout_store!(HeldLayout, "layout_held");
layout_store!(UnderLayout, "layout_under");

/// A row's own folder, removed when the row's state drops (each row's
/// store is saved by then, so no save runs into the removal).
struct Folder(PathBuf);

impl Folder {
    /// The row's folder: under `/tmp`, not the environment's temporary
    /// folder, and with the process id at a fixed width, so its path (and
    /// so the bytes `load_64k` allocates for it) is the same length in
    /// every run, whoever runs it (on one host: macOS resolves `/tmp` to
    /// `/private/tmp`).
    fn new(row: &str) -> Self {
        let path = Path::new("/tmp").join(format!(
            "kui-persist-bench-{row}-{:010}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("make the row's folder");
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

/// Options whose quiet period and ceiling never pass while a row runs:
/// only its own flushes save.
fn manual() -> StoreOptions {
    StoreOptions {
        quiet: Duration::from_hours(1),
        ceiling: Duration::from_hours(1),
        ..StoreOptions::default()
    }
}

/// The counts between two snapshots, as an `[alloc-totals]` record over
/// `iters` calls.
fn totals(iters: u64, counts: kui_counters::alloc::Counts) -> AllocTotals {
    AllocTotals {
        iters,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

fn print(id: &str, totals: &AllocTotals) {
    eprintln!("{}", kui_perf_schema::format_alloc_totals_line(id, totals));
}

/// Flushes `store`, which must not fail or time out.
fn flush<T: Persisted>(store: &Store<T>) {
    let flushed = store.flush(BOUND);
    assert!(
        matches!(flushed, Flushed::Saved | Flushed::Clean),
        "a flush in a row: {flushed:?}"
    );
}

/// `persist/set_burst`'s store, unsaved and staying so while the row runs.
struct Burst {
    store: Store<Small>,
    _folder: Folder,
    n: u32,
}

impl Burst {
    fn new() -> Self {
        let folder = Folder::new("set-burst");
        let (store, _) = Store::<Small>::open(folder.path(), manual()).expect("open");
        // Unsaved from here on: no quiet period passes and nothing flushes.
        store.set(Small::new(1));
        Self {
            store,
            _folder: folder,
            n: 1,
        }
    }

    #[inline]
    fn set(&mut self) {
        self.n = self.n.wrapping_add(1);
        self.store.set(black_box(Small::new(self.n)));
    }

    fn sample(&mut self) -> AllocTotals {
        for _ in 0..WARMUP {
            self.set();
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE {
            self.set();
        }
        totals(SAMPLE, Snapshot::now().since(start).region(0))
    }
}

impl Drop for Burst {
    fn drop(&mut self) {
        flush(&self.store);
    }
}

/// `persist/set_first`'s store: saved before each timed set.
struct First {
    store: Store<Small>,
    _folder: Folder,
}

impl First {
    fn new() -> Self {
        let folder = Folder::new("set-first");
        let (store, _) = Store::<Small>::open(folder.path(), manual()).expect("open");
        store.set(Small::new(7));
        flush(&store);
        Self {
            store,
            _folder: folder,
        }
    }

    /// One timed set from saved to unsaved; the flush after it finds the
    /// same bytes and writes nothing.
    #[inline]
    fn set(&self) -> Duration {
        let start = Instant::now();
        self.store.set(black_box(Small::new(7)));
        let took = start.elapsed();
        flush(&self.store);
        took
    }

    /// The sets' counts only, not the flushes'.
    fn sample(&self) -> AllocTotals {
        for _ in 0..WARMUP {
            self.set();
        }
        let mut counts = kui_counters::alloc::Counts::default();
        for _ in 0..SAMPLE {
            let start = Snapshot::now();
            self.store.set(black_box(Small::new(7)));
            let one = Snapshot::now().since(start).region(0);
            flush(&self.store);
            counts.allocs += one.allocs;
            counts.deallocs += one.deallocs;
            counts.alloc_bytes += one.alloc_bytes;
            counts.dealloc_bytes += one.dealloc_bytes;
        }
        totals(SAMPLE, counts)
    }
}

/// `persist/touch_steady`'s store, unsaved and staying so while the row
/// runs.
struct TouchSteady {
    store: Store<Small>,
    _folder: Folder,
}

impl TouchSteady {
    fn new() -> Self {
        let folder = Folder::new("touch-steady");
        let (store, _) = Store::<Small>::open(folder.path(), manual()).expect("open");
        // Unsaved from here on: no quiet period passes and nothing flushes.
        store.touch();
        Self {
            store,
            _folder: folder,
        }
    }

    #[inline]
    fn touch(&self) {
        black_box(&self.store).touch();
    }

    fn sample(&self) -> AllocTotals {
        for _ in 0..WARMUP {
            self.touch();
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE {
            self.touch();
        }
        totals(SAMPLE, Snapshot::now().since(start).region(0))
    }
}

impl Drop for TouchSteady {
    fn drop(&mut self) {
        flush(&self.store);
    }
}

/// `persist/touch_first`'s store: saved before each timed touch.
struct TouchFirst {
    store: Store<Small>,
    _folder: Folder,
}

impl TouchFirst {
    fn new() -> Self {
        let folder = Folder::new("touch-first");
        let (store, _) = Store::<Small>::open(folder.path(), manual()).expect("open");
        store.set(Small::new(7));
        flush(&store);
        Self {
            store,
            _folder: folder,
        }
    }

    /// One timed touch from saved to unsaved; the flush after it finds the
    /// same bytes and writes nothing.
    #[inline]
    fn touch(&self) -> Duration {
        let start = Instant::now();
        black_box(&self.store).touch();
        let took = start.elapsed();
        flush(&self.store);
        took
    }

    /// The touches' counts only, not the flushes'.
    fn sample(&self) -> AllocTotals {
        for _ in 0..WARMUP {
            self.touch();
        }
        let mut counts = kui_counters::alloc::Counts::default();
        for _ in 0..SAMPLE {
            let start = Snapshot::now();
            black_box(&self.store).touch();
            let one = Snapshot::now().since(start).region(0);
            flush(&self.store);
            counts.allocs += one.allocs;
            counts.deallocs += one.deallocs;
            counts.alloc_bytes += one.alloc_bytes;
            counts.dealloc_bytes += one.dealloc_bytes;
        }
        totals(SAMPLE, counts)
    }
}

/// `persist/touch_under_save`'s store: a 64 KB value saved with no quiet
/// period or ceiling, so the save thread saves it again as soon as a touch
/// follows a save's first step.
struct UnderSave {
    store: Store<UnderLayout>,
    _folder: Folder,
}

impl UnderSave {
    fn new() -> Self {
        let folder = Folder::new("touch-under-save");
        let options = StoreOptions {
            quiet: Duration::ZERO,
            ceiling: Duration::ZERO,
            ..StoreOptions::default()
        };
        let (store, _) = Store::<UnderLayout>::open(folder.path(), options).expect("open");
        store.set(UnderLayout(Layout::new(1)));
        flush(&store);
        Self {
            store,
            _folder: folder,
        }
    }

    #[inline]
    fn touch(&self) {
        black_box(&self.store).touch();
    }

    fn sample(&self) -> AllocTotals {
        for _ in 0..WARMUP {
            self.touch();
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE {
            self.touch();
        }
        totals(SAMPLE, Snapshot::now().since(start).region(0))
    }
}

impl Drop for UnderSave {
    fn drop(&mut self) {
        flush(&self.store);
    }
}

/// `persist/lock_hold_64k`'s store and the kept buffer a save serializes
/// into.
struct Held {
    store: Store<HeldLayout>,
    _folder: Folder,
    out: Vec<u8>,
}

impl Held {
    fn new() -> Self {
        let folder = Folder::new("lock-hold");
        let (store, _) = Store::<HeldLayout>::open(folder.path(), manual()).expect("open");
        store.set(HeldLayout(Layout::new(1)));
        flush(&store);
        let mut held = Self {
            store,
            _folder: folder,
            out: Vec::new(),
        };
        let size = held.hold();
        assert!(
            (60_000..70_000).contains(&size),
            "the 64 KB value serializes to {size} bytes"
        );
        held
    }

    /// One serialization with the value locked, as the save makes it:
    /// indented, into a buffer kept from the last one.
    #[inline]
    fn hold(&mut self) -> usize {
        let out = &mut self.out;
        self.store.read(|value| {
            out.clear();
            serde_json::to_writer_pretty(&mut *out, value).expect("serialize");
        });
        black_box(&self.out).len()
    }

    fn sample(&mut self) -> AllocTotals {
        for _ in 0..WARMUP / 16 {
            black_box(self.hold());
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE_64K {
            black_box(self.hold());
        }
        totals(SAMPLE_64K, Snapshot::now().since(start).region(0))
    }
}

/// A 64 KB save row's store, with two values whose bytes differ, so every
/// save writes; and its times, for the row's percentiles.
struct Save<T: Persisted + Clone> {
    id: &'static str,
    store: Store<T>,
    folder: Folder,
    values: [T; 2],
    next: usize,
    times: Vec<Duration>,
}

impl<T: Persisted + Clone> Save<T> {
    fn new(
        id: &'static str,
        row: &str,
        durability: Durability,
        quiet: Duration,
        values: [T; 2],
    ) -> Self {
        let folder = Folder::new(row);
        let options = StoreOptions {
            quiet,
            ceiling: quiet,
            durability,
            ..StoreOptions::default()
        };
        let (store, _) = Store::<T>::open(folder.path(), options).expect("open");
        Self {
            id,
            store,
            folder,
            values,
            next: 0,
            times: Vec::with_capacity(4_096),
        }
    }

    /// The next value to set, cloned outside the timed part.
    fn value(&mut self) -> T {
        self.next ^= 1;
        self.values[self.next].clone()
    }

    /// The file's identity: each save renames a new file into place.
    fn file_id(&self) -> Option<(u64, u64)> {
        let path = self.folder.path().join(format!("{}.json", T::NAME));
        fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
    }

    /// One flushed save: the set and the flush that saves it.
    fn flushed(&mut self) -> Duration {
        let value = self.value();
        let start = Instant::now();
        self.store.set(value);
        flush(&self.store);
        let took = start.elapsed();
        self.times.push(took);
        took
    }

    /// One save on its own: the set, until the file is replaced.
    fn landed(&mut self) -> Duration {
        let value = self.value();
        let before = self.file_id();
        let start = Instant::now();
        self.store.set(value);
        while self.file_id() == before {
            assert!(start.elapsed() < BOUND, "the save never landed");
            std::thread::yield_now();
        }
        let took = start.elapsed();
        self.times.push(took);
        took
    }
}

impl<T: Persisted + Clone> Drop for Save<T> {
    /// Saves what is left, then prints the row's percentiles (warm-up
    /// included).
    fn drop(&mut self) {
        flush(&self.store);
        let times = &mut self.times;
        if times.is_empty() {
            return;
        }
        times.sort_unstable();
        let at = |q: usize| times[(times.len() - 1) * q / 100];
        eprintln!(
            "[save-times] {}: n={} p50={:?} p99={:?} max={:?}",
            self.id,
            times.len(),
            at(50),
            at(99),
            times[times.len() - 1]
        );
    }
}

/// `persist/load_64k`'s folder, holding a 64 KB file.
struct Load {
    folder: Folder,
}

impl Load {
    fn new() -> Self {
        let folder = Folder::new("load");
        {
            let (store, _) = Store::<LoadLayout>::open(folder.path(), manual()).expect("open");
            store.set(LoadLayout(Layout::new(1)));
            flush(&store);
        }
        let load = Self { folder };
        assert_eq!(load.open(), COLUMNS as usize);
        // A pass the flush's wake may still owe runs now, not in the
        // sample: each open frees the store the one before it left on the
        // save thread's list, and a pass would free it on the thread.
        std::thread::sleep(Duration::from_millis(200));
        load
    }

    /// One open, which loads the file, and the loaded value's length; the
    /// store, saved, closes on the calling thread.
    #[inline]
    fn open(&self) -> usize {
        let (store, opened) =
            Store::<LoadLayout>::open(self.folder.path(), manual()).expect("open");
        assert_eq!(opened, kui_persist::Opened::Loaded);
        store.read(|value| value.0.columns.len())
    }

    fn sample(&self) -> AllocTotals {
        for _ in 0..WARMUP {
            black_box(self.open());
        }
        let start = Snapshot::now();
        for _ in 0..SAMPLE_64K {
            black_box(self.open());
        }
        totals(SAMPLE_64K, Snapshot::now().since(start).region(0))
    }
}

fn fast(c: &mut Criterion) {
    let mut group = c.benchmark_group("persist");
    // Each row's state is made on its first call: listing the rows makes
    // nothing.
    let mut burst: Option<Burst> = None;
    group.bench_function("set_burst", move |b| {
        let burst = burst.get_or_insert_with(|| {
            let mut burst = Burst::new();
            print("persist/set_burst", &burst.sample());
            burst
        });
        b.iter(|| burst.set());
    });
    let mut steady: Option<TouchSteady> = None;
    group.bench_function("touch_steady", move |b| {
        let steady = steady.get_or_insert_with(|| {
            let steady = TouchSteady::new();
            print("persist/touch_steady", &steady.sample());
            steady
        });
        b.iter(|| steady.touch());
    });
    let mut under: Option<UnderSave> = None;
    group.bench_function("touch_under_save", move |b| {
        let under = under.get_or_insert_with(|| {
            let under = UnderSave::new();
            print("persist/touch_under_save", &under.sample());
            under
        });
        b.iter(|| under.touch());
    });
    let mut held: Option<Held> = None;
    group.bench_function("lock_hold_64k", move |b| {
        let held = held.get_or_insert_with(|| {
            let mut held = Held::new();
            print("persist/lock_hold_64k", &held.sample());
            held
        });
        b.iter(|| held.hold());
    });
    let mut load: Option<Load> = None;
    group.bench_function("load_64k", move |b| {
        let load = load.get_or_insert_with(|| {
            let load = Load::new();
            print("persist/load_64k", &load.sample());
            load
        });
        b.iter(|| load.open());
    });
    group.finish();

    // Each timed set pays an untimed flush (a wake of the save thread and a
    // serialization) about ten times its own cost: a short measurement
    // keeps the row's run to seconds.
    let mut group = c.benchmark_group("persist");
    group
        .warm_up_time(Duration::from_millis(50))
        .measurement_time(Duration::from_millis(100));
    let mut first: Option<First> = None;
    group.bench_function("set_first", move |b| {
        let first = first.get_or_insert_with(|| {
            let first = First::new();
            print("persist/set_first", &first.sample());
            first
        });
        b.iter_custom(|iters| (0..iters).map(|_| first.set()).sum());
    });
    let mut touch_first: Option<TouchFirst> = None;
    group.bench_function("touch_first", move |b| {
        let first = touch_first.get_or_insert_with(|| {
            let first = TouchFirst::new();
            print("persist/touch_first", &first.sample());
            first
        });
        b.iter_custom(|iters| (0..iters).map(|_| first.touch()).sum());
    });
    group.finish();
}

fn saves(c: &mut Criterion) {
    let mut group = c.benchmark_group("persist");
    group.sampling_mode(SamplingMode::Flat);
    let mut full: Option<Save<FullLayout>> = None;
    group.bench_function("save_64k_full", move |b| {
        let full = full.get_or_insert_with(|| {
            let values = [FullLayout(Layout::new(1)), FullLayout(Layout::new(2))];
            Save::new(
                "persist/save_64k_full",
                "save-full",
                Durability::Full,
                Duration::from_hours(1),
                values,
            )
        });
        b.iter_custom(|iters| (0..iters).map(|_| full.flushed()).sum());
    });
    let mut barrier: Option<Save<BarrierLayout>> = None;
    group.bench_function("save_64k_barrier", move |b| {
        let barrier = barrier.get_or_insert_with(|| {
            let values = [BarrierLayout(Layout::new(1)), BarrierLayout(Layout::new(2))];
            Save::new(
                "persist/save_64k_barrier",
                "save-barrier",
                Durability::Barrier,
                Duration::ZERO,
                values,
            )
        });
        b.iter_custom(|iters| (0..iters).map(|_| barrier.landed()).sum());
    });
    group.finish();
}

criterion_group!(
    name = rows;
    config = Criterion::default()
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(2))
        .sample_size(20);
    targets = fast
);
criterion_group!(
    name = disk;
    config = Criterion::default()
        .warm_up_time(Duration::from_millis(500))
        .measurement_time(Duration::from_secs(3))
        .sample_size(10);
    targets = saves
);
criterion_main!(rows, disk);
