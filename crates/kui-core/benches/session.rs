//! The remembered values' rows for `cargo perfcheck` (design 1.12 §6):
//!
//! - `session/remember_write`: one write by slot, its value changed each
//!   time (an equal value marks nothing): no search, no allocation;
//! - `session/capture_dirty_1`: the window's end-of-step hand-over with one
//!   entry written, as a runner's window does it: the hand-off's lock
//!   (uncontended here, as it is except while the session's pull drains
//!   it), the take into the hand-off (its key already there), and the
//!   session's change mark: no allocation. Each timed hand-over follows an
//!   untimed write.
//!
//! Each prints one `[alloc-totals]` record over a fixed sample after a
//! warm-up, so its counts are exact; both rows' gate is none
//! (`AllocGate::Exact`). Wall time is advisory (ADR-001), reviewed against
//! an A/A band. The rows are not seeded here.

use std::hint::black_box;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::phase::{Config, Phases, RememberHandOff};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_types::{RememberKey, Remembered, Slot};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Calls before a sample.
const WARMUP: u64 = 4_096;
/// Calls in an allocation sample.
const SAMPLE: u64 = 65_536;

const COLS: RememberKey = RememberKey::new("ledger.cols");

/// A window with 32 remembered values claimed, its hand-off holding
/// their keys, and the session's change mark (a count, for the store's
/// touch).
struct Window {
    phases: Phases,
    hand_off: Mutex<RememberHandOff>,
    marks: AtomicU32,
    slot: Slot,
}

impl Window {
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let mut hand_off = RememberHandOff::default();
        let slots: Vec<Slot> = (0..32)
            .map(|sub| phases.lease().remember_slot(COLS, sub))
            .collect();
        for &slot in &slots {
            phases.lease().remember(slot, Remembered::Num(1.0));
        }
        assert!(phases.take_remembered(&mut hand_off));
        hand_off.drain(|_| {});
        Self {
            phases,
            hand_off: Mutex::new(hand_off),
            marks: AtomicU32::new(0),
            slot: slots[17],
        }
    }

    /// One write, of a value that differs from the last.
    #[inline]
    fn write(&mut self, i: u64) {
        let phases = black_box(&mut self.phases);
        phases
            .lease()
            .remember(black_box(self.slot), Remembered::Num(i as f64));
    }

    /// The end-of-step hand-over: the gate, the lock, the take, and the
    /// change mark when it copied (as the runner's window does).
    #[inline]
    fn hand_over(&mut self) {
        let phases = black_box(&mut self.phases);
        if phases.remembered_changed() {
            let copied = phases
                .take_remembered(&mut self.hand_off.lock().unwrap_or_else(PoisonError::into_inner));
            if copied {
                self.marks.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// One write, then the end-of-step hand-over.
    #[inline]
    fn capture(&mut self, i: u64) {
        self.write(i);
        self.hand_over();
    }
}

/// The counts of `SAMPLE` calls of `step`.
fn sample(mut step: impl FnMut(u64)) -> AllocTotals {
    let start = Snapshot::now();
    for i in 0..SAMPLE {
        step(i);
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: SAMPLE,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

/// A warmed window, its row's `[alloc-totals]` line printed once: the
/// row's own step runs [`WARMUP`] times before the sample.
fn warmed(id: &str, step: fn(&mut Window, u64)) -> Window {
    let mut window = Window::new();
    for i in 0..WARMUP {
        step(&mut window, i);
    }
    let totals = sample(|i| step(&mut window, i));
    eprintln!("{}", kui_perf_schema::format_alloc_totals_line(id, &totals));
    window
}

fn session(c: &mut Criterion) {
    let mut group = c.benchmark_group("session");
    // Made on the first call: listing the rows builds nothing.
    let mut write: Option<Window> = None;
    group.bench_function("remember_write", move |b| {
        let window = write.get_or_insert_with(|| warmed("session/remember_write", Window::write));
        let mut i = 0;
        b.iter(|| {
            i += 1;
            window.write(i);
        });
    });
    let mut capture: Option<Window> = None;
    group.bench_function("capture_dirty_1", move |b| {
        let window =
            capture.get_or_insert_with(|| warmed("session/capture_dirty_1", Window::capture));
        // Each timed take carries one clock pair (tens of nanoseconds,
        // against the row's 200 ns bar); the write before it runs untimed.
        let mut i = 0;
        b.iter_custom(|iters| {
            let mut spent = Duration::ZERO;
            for _ in 0..iters {
                i += 1;
                window.write(i);
                let start = Instant::now();
                window.hand_over();
                spent += start.elapsed();
            }
            spent
        });
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = session
);
criterion_main!(benches);
