//! The core's allocation rows for `cargo perfcheck`:
//!
//! - `core/paint_tick`, the paint allocation floor's desk ticking on a
//!   window's phases with no renderer (`kui_core::ab::PaintLoad`, the
//!   timing check's `core/paint_tick`): each chart's live chunk
//!   re-records, the crosshair moves by its origin row, and the grid and
//!   the strip grow within their reserves. kui-app's `paint_floor` asserts
//!   the same scene allocates nothing.
//! - `core/layout_text_resize_cut_1k`, the timing check's row of the same
//!   name (`kui_core::ab::TextLoad::resize_cut`): 1,000 labels in a column
//!   whose width grows a device pixel a frame, the ten notes on one line
//!   and cut with an ellipsis at each new width. What a resize costs a
//!   label that overflows: each cut is a new shape, so it allocates, and
//!   the row holds how much.
//! - `core/layout_text_resize_cut_jump_1k`, its twin stepping 397 device
//!   pixels a frame (`kui_core::ab::TextLoad::resize_cut_jump`), to a width
//!   far from the last and not seen before, so every frame cuts every
//!   note: what a cut allocates when it misses.
//! - `core/layout_text_resize_bold_1k`, the timing check's row of the same
//!   name (`kui_core::ab::TextLoad::resize_bold`): the resize with its ten
//!   notes bold in a family with no bold face, so each note's glyphs are
//!   keyed at the weight the face draws (the text engine's second pass):
//!   each shape allocates, and the row holds how much.
//! - `core/layout_text_tofu_resize_1k` and
//!   `core/layout_text_tofu_basic_resize_1k` (F-741), the timing check's
//!   rows of those names (`kui_core::ab::TextLoad::tofu_resize` and
//!   `tofu_basic_resize`): the resize over IBM Plex Sans and the curated
//!   host fonts, each wrapping note holding characters the fonts lack, so
//!   each note's shape walks the fallback faces, under Advanced or Basic
//!   shaping. What the walk allocates on each step of a live resize; it
//!   depends on the machine's fonts. Exact in perfcheck on this machine's
//!   fonts: an OS update that changes the curated faces changes its
//!   counts; re-seed through the tool and name the update.
//! - `core/paint_wake_frame`, `core/paint_wake_128` and
//!   `core/paint_wake_scroll`, the timing check's rows of those names
//!   (`kui_core::ab::PaintWakeLoad`): one node, or 128, whose Paint asks
//!   for the next frame, each frame firing its wake and storing the next;
//!   and a port scrolled over 64 tiles that declare Paint wakes, none
//!   pending. A wake's entry is reserved at mount, so each allocates
//!   nothing.
//! - `core/focus_tabs_1k`, the timing check's hidden-page Tab workload
//!   (`kui_core::ab::FocusTabsLoad::focus_tabs_1k`): four tab pages of 250
//!   focusable fields between header and footer fields, Tabbing forward and
//!   backward across hidden pages and switching the active page each 4-frame
//!   cycle. Allocates nothing once warm.
//! - `core/focus_scopes_1k` and `core/focus_scopes_1k_unmarked`
//!   (`kui_core::ab::FocusScopesLoad`): Tab with Full Keyboard Access off
//!   past 31 toolbars of 32 controls into a scope of fields, arrow steps in
//!   it, Tab past 256 labels that take no focus, and Tab and Shift-Tab
//!   through a row with a Tab order of its own;
//!   the toolbars marked as controls, so Tab passes each whole, and not, so
//!   Tab finds each has no member it can take and scans the window again.
//!   Each allocates nothing once warm.
//! - `core/oneshot_hidden_64`, the timing check's row of the same name
//!   (`kui_core::ab::HiddenOneshotLoad`, F-627): 64 live one-shots under a
//!   hidden pane beside one visible sibling whose `Props` runs every frame.
//! - `core/loop_scroll_outside`, `core/loop_move_outside`,
//!   `core/loop_toggle` and `core/loop_move_all`, the timing check's rows of
//!   those names (`kui_core::ab::LoopOutsideLoad`, F-631): 128 loops beside
//!   a scrolled port or a moved group, the last of them cancelled and
//!   registered again by turns, or all of them under a moved group. A
//!   loop's counts are sized at its node's mount, so each allocates nothing.
//! - `core/layout_resize_100k`, the timing check's row of the same name
//!   (`kui_core::ab::LayoutLoad::new(LayoutStep::Resize100k)`): 100,002 nodes
//!   (4.8 MB `Entry` column past L2 cache) resizing by a device pixel a frame,
//!   allocating nothing once warm.
//! - `core/layout_boxed_1k`, the timing check's row of the same name
//!   (`kui_core::ab::BoxedLoad::new()`): 1,000 leaves given `BoxProps::width(120)`
//!   whose height ticks per frame, allocating nothing once warm.
//! - `core/key_route`, the timing check's key-route workload
//!   (`kui_core::ab::KeyRouteLoad::new`, MT-D2 §6.1): a focused leaf nested
//!   8 levels deep beneath alternating `KEYS` and plain ancestors dispatching
//!   an unhandled key press and release per frame. Allocates nothing once warm.
//! - `core/key_route_deadline`, the timing check's row of the same name
//!   (`kui_core::ab::KeyRouteDeadlineLoad::new`, 1.3 P0): that window with
//!   the leaf holding a node deadline an hour away, a pointer move over the
//!   leaf before each press and release. Allocates nothing once warm.
//!
//! Each row prints one `[alloc-totals]` record over a fixed sample of
//! frames after a warm-up (past the desk's growth; past the text window's
//! first shapes), so its counts are exact. Criterion then times one frame.
//! Wall time is advisory (ADR-001).

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::measurement::WallTime;
use criterion::{BenchmarkGroup, Criterion, criterion_group, criterion_main};
use kui_core::ab::{
    BoxedLoad, FocusScopesLoad, FocusTabsLoad, HiddenOneshotLoad, KeyRouteDeadlineLoad,
    KeyRouteHotkeysLoad, KeyRouteLoad, LayoutLoad, LayoutStep, LoopOutsideKind, LoopOutsideLoad,
    PaintKind, PaintLoad, PaintWakeKind, PaintWakeLoad, TextLoad,
};
use kui_counters::alloc::{Counting, Snapshot};
use kui_perf_schema::AllocTotals;
use kui_text::FontLibrary;

#[global_allocator]
static ALLOC: Counting = Counting::untagged();

/// The desk's frames before its sample: past the grid's and the strip's
/// growth.
const PAINT_WARMUP: u64 = 600;
/// The text window's frames before its sample, as the timing check's.
const TEXT_WARMUP: u64 = 60;
/// The wake windows' frames before their sample, as the timing check's.
const WAKE_WARMUP: u64 = 60;
/// Warm-up and sample frames for `core/layout_resize_100k`.
const LAYOUT_100K_WARMUP: u64 = 10;
const LAYOUT_100K_SAMPLE: u64 = 30;

/// Frames in each allocation sample.
const SAMPLE_FRAMES: u64 = 240;

/// The counts of `frame` over `frames` frames, after `warmup`.
fn sample_for(warmup: u64, frames: u64, mut frame: impl FnMut(u64)) -> AllocTotals {
    for k in 0..warmup {
        frame(k);
    }
    let start = Snapshot::now();
    for k in warmup..warmup + frames {
        frame(k);
    }
    let counts = Snapshot::now().since(start).region(0);
    AllocTotals {
        iters: frames,
        allocs: counts.allocs,
        deallocs: counts.deallocs,
        alloc_bytes: counts.alloc_bytes,
        dealloc_bytes: counts.dealloc_bytes,
    }
}

/// The counts of `frame` over [`SAMPLE_FRAMES`] frames, after `warmup`.
fn sample(warmup: u64, frame: impl FnMut(u64)) -> AllocTotals {
    sample_for(warmup, SAMPLE_FRAMES, frame)
}

/// The paint row `core/paint_tick`: its counts over [`SAMPLE_FRAMES`]
/// frames after [`PAINT_WARMUP`], then one frame timed.
fn paint_tick_row(group: &mut BenchmarkGroup<'_, WallTime>) {
    // Made on the first call: listing the row builds nothing.
    let mut load: Option<(PaintLoad, u64)> = None;
    group.bench_function("paint_tick", move |b| {
        let (load, k) = match &mut load {
            Some(load) => load,
            empty => {
                let mut load = PaintLoad::new(PaintKind::Tick);
                let totals = sample(PAINT_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/paint_tick", &totals)
                );
                empty.insert((load, PAINT_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

fn core_alloc(c: &mut Criterion) {
    let mut group = c.benchmark_group("core");
    paint_tick_row(&mut group);
    text_row(
        &mut group,
        "layout_text_resize_cut_1k",
        TextLoad::resize_cut,
        kui_text::testing::plex_sans,
    );
    for (id, kind) in [
        ("paint_wake_frame", PaintWakeKind::Frame),
        ("paint_wake_128", PaintWakeKind::Many),
        ("paint_wake_scroll", PaintWakeKind::Scroll),
    ] {
        wake_row(&mut group, id, kind);
    }
    text_row(
        &mut group,
        "layout_text_resize_cut_jump_1k",
        TextLoad::resize_cut_jump,
        kui_text::testing::plex_sans,
    );
    text_row(
        &mut group,
        "layout_text_resize_bold_1k",
        TextLoad::resize_bold,
        kui_text::testing::plex_sans,
    );
    text_row(
        &mut group,
        "layout_text_tofu_resize_1k",
        TextLoad::tofu_resize,
        kui_text::testing::plex_sans_over_host,
    );
    text_row(
        &mut group,
        "layout_text_tofu_basic_resize_1k",
        TextLoad::tofu_basic_resize,
        kui_text::testing::plex_sans_over_host,
    );
    focus_tabs_row(&mut group);
    focus_scopes_row(
        &mut group,
        "focus_scopes_1k",
        FocusScopesLoad::focus_scopes_1k,
    );
    focus_scopes_row(
        &mut group,
        "focus_scopes_1k_unmarked",
        FocusScopesLoad::unmarked,
    );
    hidden_oneshot_row(&mut group);
    for (id, kind) in [
        ("loop_scroll_outside", LoopOutsideKind::Scroll),
        ("loop_move_outside", LoopOutsideKind::Move),
        ("loop_toggle", LoopOutsideKind::Toggle),
        ("loop_move_all", LoopOutsideKind::MoveAll),
    ] {
        loop_row(&mut group, id, kind);
    }
    let mut layout_100k: Option<(LayoutLoad, u64)> = None;
    group.bench_function("layout_resize_100k", move |b| {
        let (load, k) = match &mut layout_100k {
            Some(load) => load,
            empty => {
                let mut load = LayoutLoad::new(LayoutStep::Resize100k);
                let totals = sample_for(LAYOUT_100K_WARMUP, LAYOUT_100K_SAMPLE, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/layout_resize_100k", &totals)
                );
                empty.insert((load, LAYOUT_100K_WARMUP + LAYOUT_100K_SAMPLE))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
    let mut layout_boxed: Option<(BoxedLoad, u64)> = None;
    group.bench_function("layout_boxed_1k", move |b| {
        let (load, k) = match &mut layout_boxed {
            Some(load) => load,
            empty => {
                let mut load = BoxedLoad::new();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/layout_boxed_1k", &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
    key_route_rows(&mut group);
    group.finish();
}

/// The key routing rows: `core/key_route`, its two hotkey arms and its
/// held-deadline arm.
fn key_route_rows(group: &mut BenchmarkGroup<'_, WallTime>) {
    key_route_row(group);
    key_route_hotkeys_row(
        group,
        "key_route_typing",
        "core/key_route_typing",
        KeyRouteHotkeysLoad::typing,
    );
    key_route_hotkeys_row(
        group,
        "key_route_both",
        "core/key_route_both",
        KeyRouteHotkeysLoad::both,
    );
    key_route_deadline_row(group);
}

/// MT-24 key-route arm (`core/key_route_typing` or `core/key_route_both`):
/// exact allocation counts over [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`],
/// then one frame timed.
fn key_route_hotkeys_row(
    group: &mut BenchmarkGroup<'_, WallTime>,
    name: &'static str,
    row_id: &'static str,
    make: fn() -> KeyRouteHotkeysLoad,
) {
    let mut route: Option<(KeyRouteHotkeysLoad, u64)> = None;
    group.bench_function(name, move |b| {
        let (load, k) = match &mut route {
            Some(load) => load,
            empty => {
                let mut load = make();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(row_id, &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The key-route row `core/key_route`: its counts over [`SAMPLE_FRAMES`]
/// frames after [`WAKE_WARMUP`], then one frame timed.
fn key_route_row(group: &mut BenchmarkGroup<'_, WallTime>) {
    let mut route: Option<(KeyRouteLoad, u64)> = None;
    group.bench_function("key_route", move |b| {
        let (load, k) = match &mut route {
            Some(load) => load,
            empty => {
                let mut load = KeyRouteLoad::new();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/key_route", &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The held-deadline row `core/key_route_deadline` (1.3 P0): its counts
/// over [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`], then one frame
/// timed.
fn key_route_deadline_row(group: &mut BenchmarkGroup<'_, WallTime>) {
    let mut route: Option<(KeyRouteDeadlineLoad, u64)> = None;
    group.bench_function("key_route_deadline", move |b| {
        let (load, k) = match &mut route {
            Some(load) => load,
            empty => {
                let mut load = KeyRouteDeadlineLoad::new();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/key_route_deadline", &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The hidden-page Tab row `core/focus_tabs_1k`: its counts over
/// [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`], then one frame timed.
fn focus_tabs_row(group: &mut BenchmarkGroup<'_, WallTime>) {
    let mut tabs: Option<(FocusTabsLoad, u64)> = None;
    group.bench_function("focus_tabs_1k", move |b| {
        let (load, k) = match &mut tabs {
            Some(load) => load,
            empty => {
                let mut load = FocusTabsLoad::focus_tabs_1k();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/focus_tabs_1k", &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// A focus scope row `core/<id>`, `make`'s window: its counts over
/// [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`] (a whole number of its
/// 4-frame cycles), then one frame timed.
fn focus_scopes_row(
    group: &mut BenchmarkGroup<'_, WallTime>,
    id: &'static str,
    make: fn() -> FocusScopesLoad,
) {
    let mut held: Option<(FocusScopesLoad, u64)> = None;
    group.bench_function(id, move |b| {
        let (load, k) = held.get_or_insert_with(|| {
            let mut load = make();
            let totals = sample(WAKE_WARMUP, |k| {
                black_box(load.frame(k));
            });
            let name = format!("core/{id}");
            eprintln!(
                "{}",
                kui_perf_schema::format_alloc_totals_line(&name, &totals)
            );
            (load, WAKE_WARMUP + SAMPLE_FRAMES)
        });
        b.iter(|| {
            black_box(load.frame(*k));
            *k += 1;
        });
    });
}

/// The text window row `core/<id>`, `make`'s window over `fonts`' library:
/// its counts over [`SAMPLE_FRAMES`] frames after [`TEXT_WARMUP`], then one
/// frame timed.
fn text_row(
    group: &mut BenchmarkGroup<'_, WallTime>,
    id: &str,
    make: fn(Arc<FontLibrary>) -> TextLoad,
    fonts: fn() -> FontLibrary,
) {
    let row = format!("core/{id}");
    // Made on the first call: listing the row builds nothing.
    let mut text: Option<(TextLoad, u64)> = None;
    group.bench_function(id, move |b| {
        let (load, k) = match &mut text {
            Some(load) => load,
            empty => {
                let mut load = make(Arc::new(fonts()));
                let totals = sample(TEXT_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&row, &totals)
                );
                empty.insert((load, TEXT_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The Paint wake row `core/<id>`, a `kind` window: its counts over
/// [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`], then one frame timed.
fn wake_row(group: &mut BenchmarkGroup<'_, WallTime>, id: &str, kind: PaintWakeKind) {
    let row = format!("core/{id}");
    // Made on the first call: listing the row builds nothing.
    let mut wake: Option<(PaintWakeLoad, u64)> = None;
    group.bench_function(id, move |b| {
        let (load, k) = match &mut wake {
            Some(load) => load,
            empty => {
                let mut load = PaintWakeLoad::new(kind);
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&row, &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The hidden one-shots row `core/oneshot_hidden_64` (F-627): its counts over
/// [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`], then one frame timed.
fn hidden_oneshot_row(group: &mut BenchmarkGroup<'_, WallTime>) {
    let mut hidden: Option<(HiddenOneshotLoad, u64)> = None;
    group.bench_function("oneshot_hidden_64", move |b| {
        let (load, k) = match &mut hidden {
            Some(load) => load,
            empty => {
                let mut load = HiddenOneshotLoad::new();
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line("core/oneshot_hidden_64", &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

/// The loop row `core/<id>`, `kind`'s window (F-631): its counts over
/// [`SAMPLE_FRAMES`] frames after [`WAKE_WARMUP`], then one frame timed.
fn loop_row(group: &mut BenchmarkGroup<'_, WallTime>, id: &str, kind: LoopOutsideKind) {
    let name = format!("core/{id}");
    let mut loops: Option<(LoopOutsideLoad, u64)> = None;
    group.bench_function(id, move |b| {
        let (load, k) = match &mut loops {
            Some(load) => load,
            empty => {
                let mut load = LoopOutsideLoad::new(kind);
                let totals = sample(WAKE_WARMUP, |k| {
                    black_box(load.frame(k));
                });
                eprintln!(
                    "{}",
                    kui_perf_schema::format_alloc_totals_line(&name, &totals)
                );
                empty.insert((load, WAKE_WARMUP + SAMPLE_FRAMES))
            }
        };
        b.iter(|| {
            *k += 1;
            black_box(load.frame(*k))
        });
    });
}

criterion_group!(
    name = benches;
    config = Criterion::default()
        .warm_up_time(Duration::from_secs(1))
        .measurement_time(Duration::from_secs(3))
        .sample_size(20);
    targets = core_alloc
);
criterion_main!(benches);
