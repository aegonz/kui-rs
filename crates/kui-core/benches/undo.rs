//! The app undo hub's rows for `cargo perfcheck` (design 1.12 §6):
//!
//! - `undo/push_copy_edit`: one `Copy` edit's push, after warm-up, past
//!   the group limit (each push drops the oldest group);
//! - `undo/push_mixed_types`: pushes alternating three edit types;
//! - `undo/undo_group_1`: the hub's work around one edit's `undo`: the
//!   seal, the hub taken out and put back, the group moved to the redo
//!   list. Each timed Undo is followed by an untimed Redo;
//! - `undo/clean_step` (U1b): the window's end-of-iteration calls when
//!   nothing changed, the Edit menu's compose and the drops' free, on a
//!   window with an undo history: each a compare of an inline byte;
//! - `undo/compose_changed` (U1b): the compose after a push, two tiers
//!   asked, two names read, one title changed (the pushes alternate two
//!   types of two names). Each timed compose follows an untimed push.
//!
//! Each prints one `[alloc-totals]` record over a fixed sample after a
//! warm-up, so its counts are exact: the two push rows' gate is none
//! (`AllocGate::Exact`); the Undo row's sample is Undo and Redo pairs; the
//! compose rows' gate is none, `compose_changed`'s sample a push and its
//! compose.
//! Wall time is advisory (ADR-001), reviewed against an A/A band. The rows
//! are not seeded here.

use std::hint::black_box;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_core::phase::{Config, Lease, Phases, StateId};
use kui_core::undo::{Outcome, UndoEdit};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_types::{Command, MenuText};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Pushes before a sample: past the default 100 groups.
const WARMUP: u64 = 4_096;
/// Calls in an allocation sample.
const SAMPLE: u64 = 65_536;

/// The app's data: one value per edit type.
#[derive(Default)]
struct Doc {
    values: [i32; 3],
}

/// The edit types' names, by `N`.
const NAMES: [&str; 3] = ["Step", "Nudge", "Shift"];

/// A plain `Copy` edit of `values[N]`: three types, by `N`.
#[derive(Clone, Copy)]
struct Step<const N: usize> {
    doc: StateId<Doc>,
    from: i32,
    to: i32,
}

impl<const N: usize> Step<N> {
    fn write(self, cx: &mut Lease<'_>, value: i32) -> Outcome {
        cx.update(self.doc, |doc, _| doc.values[N] = value)
            .map_or(Outcome::Gone, |()| Outcome::Done)
    }
}

impl<const N: usize> UndoEdit for Step<N> {
    fn name(&self) -> MenuText {
        MenuText::from_static(NAMES[N])
    }

    fn undo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, self.from)
    }

    fn redo(&mut self, cx: &mut Lease<'_>) -> Outcome {
        self.write(cx, self.to)
    }
}

/// A window and its data.
struct Window {
    phases: Phases,
    doc: StateId<Doc>,
    at: i32,
}

impl Window {
    fn new() -> Self {
        let mut phases = Phases::new(Config::default(), || {}, ());
        let doc = phases.lease().insert_state(|_| Doc::default());
        let mut window = Self { phases, doc, at: 0 };
        for i in 0..WARMUP {
            window.mixed(i);
        }
        while window.phases.app_undo(Command::Undo) {}
        while window.phases.app_undo(Command::Redo) {}
        window
    }

    /// Push a `Copy` edit of type `N` (its change is the app's, not
    /// timed apart).
    #[inline]
    fn push<const N: usize>(&mut self) {
        self.at = self.at.wrapping_add(1);
        let edit = Step::<N> {
            doc: self.doc,
            from: self.at.wrapping_sub(1),
            to: self.at,
        };
        black_box(self.phases.lease().undo_push(black_box(edit)));
    }

    /// The push of the type `i` picks, of three.
    #[inline]
    fn mixed(&mut self, i: u64) {
        match i % 3 {
            0 => self.push::<0>(),
            1 => self.push::<1>(),
            _ => self.push::<2>(),
        }
    }

    /// One Undo and its Redo.
    #[inline]
    fn cycle(&mut self) {
        black_box(self.phases.app_undo(Command::Undo));
        black_box(self.phases.app_undo(Command::Redo));
    }

    /// The window's end-of-iteration calls.
    #[inline]
    fn clean(&mut self) {
        let phases = black_box(&mut self.phases);
        phases.compose_edit_menu();
        phases.free_undo_drops();
    }

    /// A push of the type `i` picks, of two (two names).
    #[inline]
    fn alternate(&mut self, i: u64) {
        if i.is_multiple_of(2) {
            self.push::<0>();
        } else {
            self.push::<1>();
        }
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

fn undo(c: &mut Criterion) {
    let mut group = c.benchmark_group("undo");
    // Made on the first call: listing the rows builds nothing.
    let mut copy: Option<Window> = None;
    group.bench_function("push_copy_edit", move |b| {
        let window = copy
            .get_or_insert_with(|| warmed("undo/push_copy_edit", |window, _| window.push::<0>()));
        b.iter(|| window.push::<0>());
    });
    let mut mixed: Option<Window> = None;
    group.bench_function("push_mixed_types", move |b| {
        let window = mixed
            .get_or_insert_with(|| warmed("undo/push_mixed_types", |window, i| window.mixed(i)));
        let mut i = 0;
        b.iter(|| {
            i += 1;
            window.mixed(i);
        });
    });
    let mut one: Option<Window> = None;
    group.bench_function("undo_group_1", move |b| {
        let window =
            one.get_or_insert_with(|| warmed("undo/undo_group_1", |window, _| window.cycle()));
        // Each timed Undo carries one clock pair (tens of nanoseconds,
        // against the row's 1 us bar); the Redo that restores the group
        // runs untimed.
        b.iter_custom(|iters| {
            let mut spent = Duration::ZERO;
            for _ in 0..iters {
                let start = Instant::now();
                black_box(window.phases.app_undo(Command::Undo));
                spent += start.elapsed();
                black_box(window.phases.app_undo(Command::Redo));
            }
            spent
        });
    });
    let mut clean: Option<Window> = None;
    group.bench_function("clean_step", move |b| {
        let window = clean.get_or_insert_with(|| warmed("undo/clean_step", |w, _| w.clean()));
        b.iter(|| window.clean());
    });
    let mut changed: Option<Window> = None;
    group.bench_function("compose_changed", move |b| {
        let window = changed.get_or_insert_with(|| {
            warmed("undo/compose_changed", |window, i| {
                window.alternate(i);
                window.phases.compose_edit_menu();
            })
        });
        // Each timed compose carries one clock pair, about the compose's
        // own size (two tier checks and one title compare): the row's time
        // is an upper bound, read against its A/A band. Its gate is the
        // allocation count. The push before it runs untimed.
        let mut i = 0;
        b.iter_custom(|iters| {
            let mut spent = Duration::ZERO;
            for _ in 0..iters {
                i += 1;
                window.alternate(i);
                let start = Instant::now();
                black_box(&mut window.phases).compose_edit_menu();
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
    targets = undo
);
criterion_main!(benches);
