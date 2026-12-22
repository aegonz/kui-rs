//! The run-time menu titles' publish row for `cargo perfcheck`:
//!
//! - `menu/titles_publish`: one title change, from the lease's write to
//!   the host's cell: the write (`Lease::set_command_title`, which marks
//!   the window's inline flags byte), and the end-of-step hand-over
//!   (`Phases::take_menu_titles`, one compare of that byte, and
//!   `HostCallCell::publish_titles`: one lock for the one changed entry's
//!   copy, one relaxed store, one release bump), run as a covered window's
//!   `CoreWindow::next_wake` runs it after the step that wrote it. The
//!   pre-registered bar: at most 300 ns, 0 allocations, 0 wakes, no
//!   frame.
//!
//! The row prints one `[alloc-totals]` record over a fixed sample of
//! changes after a warm-up, so its counts are exact: perfcheck gates its
//! allocations (0; the window's titles box is made by the setup's first
//! title, before the sample). Criterion then times one change; wall time is
//! advisory (ADR-001). The setup checks, in every profile, that each
//! change is published (the cell holds the newest title, its generation
//! moves once per change: one lock each), that the other entry is not
//! copied (its stamp stays), that no change wakes the main thread, and
//! that the window builds and presents nothing after them.

use std::hint::black_box;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use kui_app::CoreWindow;
use kui_app::testing::{Env, Harness};
use kui_core::phase::Config;
use kui_counters::alloc::{Counting, Snapshot};
use kui_frame::ControlFlow;
use kui_host::app::host_calls::{CountingSink, HostCallCell};
use kui_host::app::window_loop::UiCore;
use kui_host::event::WindowEvent;
use kui_host::window::WindowId;
use kui_perf_schema::AllocTotals;
use kui_types::{CheckedBar, CommandId, Item, Menu, assert_bar, plain};

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// Changes before the sample.
const WARMUP: u64 = 60;
/// Changes in the allocation sample.
const SAMPLE: u64 = 240;

/// Retitled: the item each change retitles.
const TOTALS: CommandId = CommandId(1);
/// Retitled: set once by the setup, never copied again.
const SYNC: CommandId = CommandId(2);

const BAR: CheckedBar = assert_bar(&[
    Menu::app(&[]),
    Menu::new(
        plain("View"),
        &[
            Item::new(plain("Show Totals"), TOTALS).retitled(),
            Item::new(plain("Sync"), SYNC).retitled(),
        ],
    ),
    Menu::Edit,
]);

/// The titles each change alternates between.
const TITLES: [&str; 2] = ["Hide Totals", "Show Totals Only"];

/// A covered window with its titles box made, its host-call cell counting
/// wakes.
struct Window {
    harness: Harness,
    calls: Arc<HostCallCell>,
    sink: Arc<CountingSink>,
    now: Instant,
    changes: usize,
}

fn window() -> Window {
    let config = Config {
        menu_bar: &BAR,
        ..Config::default()
    };
    let (calls, sink) = HostCallCell::counting(WindowId::next());
    let attached = Arc::clone(&calls);
    let mut harness = Harness::with_attached(Env::PANEL, config, (), |mut core: CoreWindow| {
        let mut lease = core.phases_mut().lease();
        lease.set_command_title(SYNC, "Sync Now");
        lease.set_command_title(TOTALS, TITLES[1]);
        core.with_host_calls(attached)
    });
    harness.send(WindowEvent::Occluded { occluded: true });
    let now = harness.now();
    harness.run_until(now);
    Window {
        harness,
        calls,
        sink,
        now,
        changes: 0,
    }
}

impl Window {
    /// One title change: the write, then the hand-over of the step that
    /// wrote it.
    fn change(&mut self) -> ControlFlow {
        self.changes += 1;
        let title = TITLES[self.changes % 2];
        let core = self.harness.core_mut();
        core.phases_mut()
            .lease()
            .set_command_title(TOTALS, black_box(title));
        UiCore::<()>::next_wake(core, self.now)
    }

    /// Entry `id`'s title and stamp as the host's cell holds them.
    fn held(&self, id: CommandId) -> (String, u32) {
        let entry = BAR.index().title_entry(id).expect("retitled");
        let (text, stamp) = self.calls.titles().entry(entry);
        (text.as_str().to_owned(), stamp)
    }
}

fn menu_titles(c: &mut Criterion) {
    let mut group = c.benchmark_group("menu");
    // Made on the first call: listing the row builds nothing.
    let mut covered: Option<Window> = None;
    group.bench_function("titles_publish", move |b| {
        let window = match &mut covered {
            Some(window) => window,
            empty => {
                let mut window = window();
                assert_eq!(
                    window.change(),
                    ControlFlow::Break,
                    "a covered window parks after the hand-over"
                );
                let sync = window.held(SYNC);
                assert_eq!(sync.0, "Sync Now", "the setup's, attached");
                let wakes = window.sink.wakes();
                for _ in 0..WARMUP {
                    black_box(window.change());
                }
                let generation = window.calls.titles().generation();
                let start = Snapshot::now();
                for _ in 0..SAMPLE {
                    black_box(window.change());
                }
                let counts = Snapshot::now().since(start).region(0);
                let moved = window.calls.titles().generation() - generation;
                assert_eq!(u64::from(moved), SAMPLE, "one lock and one bump a change");
                assert_eq!(
                    window.held(TOTALS).0,
                    TITLES[window.changes % 2],
                    "the newest published"
                );
                assert_eq!(window.held(SYNC), sync, "the unchanged entry not copied");
                assert_eq!(window.sink.wakes(), wakes, "no main-thread wake");
                let more = window.harness.steps(4);
                assert_eq!((more.frames, more.builds), (0, 0), "no frame, no build");
                let totals = AllocTotals {
                    iters: SAMPLE,
                    allocs: counts.allocs,
                    deallocs: counts.deallocs,
                    alloc_bytes: counts.alloc_bytes,
                    dealloc_bytes: counts.dealloc_bytes,
                };
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("menu/titles_publish", &totals)
                );
                empty.insert(window)
            }
        };
        b.iter(|| black_box(window.change()));
    });
    group.finish();
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = menu_titles
);
criterion_main!(benches);
