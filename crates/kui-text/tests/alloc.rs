//! Copying a text style allocates nothing, and neither does a hit in an
//! owned engine's shape cache, nor reading and placing a numeric table, nor
//! finding an icon.
//!
//! This binary installs its own counting allocator: `kui-text` cannot reach
//! `kui`'s `alloc_counter`, and a test binary may have one global
//! allocator. The counter is per thread, so the test harness's other
//! threads do not move it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::hint::black_box;

use kui_icons::PHOSPHOR;
use kui_text::{FontLibrary, FontSpec, GlyphPlace, SystemFonts, TextEngine, TextStyle};
use kui_types::icon::{IconId, IconWeight};

#[path = "support/otf.rs"]
mod otf;

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn note_allocation() {
    // `try_with`: the allocator also runs while thread-locals are torn down.
    let _ = ALLOCATIONS.try_with(|count| count.set(count.get() + 1));
}

// SAFETY: every call forwards to `System` unchanged; the counter only reads
// a const-initialized thread-local, which never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note_allocation();
        // SAFETY: the caller's contract is passed through.
        unsafe { System.realloc(ptr, layout, new_size) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller's contract is passed through.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn allocations() -> u64 {
    ALLOCATIONS.with(Cell::get)
}

#[test]
fn a_style_clone_allocates_nothing() {
    let style = TextStyle::new()
        .font_family("JetBrainsMono Nerd Font")
        .font_size(13.0)
        .bold();
    let before = allocations();
    for _ in 0..1_000 {
        #[allow(clippy::clone_on_copy)]
        let copy = black_box(&style).clone();
        black_box(copy);
    }
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 1,000 style clones"
    );
}

/// The deterministic face this crate's tests bundle (`fonts/`).
const TUFFY: &[u8] = include_bytes!("../fonts/Tuffy.ttf");

#[test]
fn an_engine_hit_allocates_nothing() {
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let mut engine = TextEngine::new(&library);
    let plain = TextStyle::default();
    let label = engine.style(&TextStyle::default().single_line());
    let texts = [
        "TEMP 187.42",
        "LOAD 411.20",
        "a label that wraps at sixty pixels",
    ];
    let frame = |engine: &mut TextEngine| {
        for text in texts {
            black_box(engine.shape_style(text, &plain, None, 1.0));
            // A width it fits: served from the unbounded entry.
            black_box(engine.shape_style(text, &plain, Some(400), 1.0));
            // Wrapped at 120 device pixels, then at its laid-out width: a
            // key of its own (no alias), a miss once and a hit after.
            let wrapped = engine.shape_style(text, &plain, Some(120), 2.0).width() as u32;
            black_box(engine.shape_style(text, &plain, Some(wrapped), 2.0));
            // Truncated by the ellipsis search.
            black_box(engine.shape(text, label, Some(40), 1.0));
        }
    };
    // Control: the misses allocate, so the counter sees this thread's work.
    let before = allocations();
    frame(&mut engine);
    let misses = engine.shape_invocations();
    assert!(misses >= 9, "anchor: the first frame shapes ({misses})");
    assert!(allocations() - before > 0, "a miss allocates");

    let before = allocations();
    for _ in 0..1_000 {
        frame(&mut engine);
    }
    assert_eq!(
        engine.shape_invocations(),
        misses,
        "every later lookup hits"
    );
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 1,000 frames of cache hits"
    );
}

#[test]
fn a_handle_hit_allocates_nothing() {
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let mut engine = TextEngine::new(&library);
    let plain = engine.style(&TextStyle::default());
    let label = engine.style(&TextStyle::default().single_line());
    let texts = [
        "TEMP 187.42",
        "LOAD 411.20",
        "a label that wraps at sixty pixels",
    ];
    let mut handles = [[None; 4]; 3];
    let before = allocations();
    for (i, &text) in texts.iter().enumerate() {
        handles[i][0] = Some(
            engine
                .shape_with_handle(text, plain, None, 1.0, None)
                .expect("known")
                .0,
        );
        handles[i][1] = Some(
            engine
                .shape_with_handle(text, plain, Some(400), 1.0, None)
                .expect("known")
                .0,
        );
        handles[i][2] = Some(
            engine
                .shape_with_handle(text, plain, Some(60), 1.0, None)
                .expect("known")
                .0,
        );
        handles[i][3] = Some(
            engine
                .shape_with_handle(text, label, Some(40), 1.0, None)
                .expect("known")
                .0,
        );
    }
    let misses = engine.shape_invocations();
    assert!(misses >= 9, "anchor: initial warm misses ({misses})");
    assert!(allocations() - before > 0, "anchor: misses allocate");

    let before = allocations();
    for _ in 0..1_000 {
        for (i, &text) in texts.iter().enumerate() {
            let (h0, s0) = engine
                .shape_with_handle(text, plain, None, 1.0, handles[i][0])
                .expect("known");
            black_box(s0.width());
            assert_eq!(Some(h0), handles[i][0]);
            let (h1, s1) = engine
                .shape_with_handle(text, plain, Some(400), 1.0, handles[i][1])
                .expect("known");
            black_box(s1.width());
            assert_eq!(Some(h1), handles[i][1]);
            let (h2, s2) = engine
                .shape_with_handle(text, plain, Some(60), 1.0, handles[i][2])
                .expect("known");
            black_box(s2.width());
            assert_eq!(Some(h2), handles[i][2]);
            let (h3, s3) = engine
                .shape_with_handle(text, label, Some(40), 1.0, handles[i][3])
                .expect("known");
            black_box(s3.width());
            assert_eq!(Some(h3), handles[i][3]);
        }
    }
    assert_eq!(
        engine.shape_invocations(),
        misses,
        "every handle lookup hits"
    );
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 1,000 frames of ShapeHandle hits"
    );
}

#[test]
fn place_allocates_nothing() {
    let face = otf::Face::A;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(face.data())
        .default_family(face.family())
        .build();
    let mut engine = TextEngine::new(&library);
    let style = TextStyle::default()
        .font_family(face.family())
        .font_size(13.0)
        .numeric()
        .max_lines(1);
    engine.prewarm(&[FontSpec::of(&style)]);
    let id = engine.style(&style);
    // Counted in 2 ms sleeps, not wall time, so a `SIGSTOP` quiet fence
    // never fails it (F-513). An integration test reads none of the
    // worker's probes (they need `counters`), so the budget is F-419's
    // backstop for a worker that has not started: about 10 minutes awake.
    const TABLE_TICKS: u32 = 300_000;
    let mut ticks = 0_u32;
    while engine.numeric(id).is_none() {
        engine.drain_numeric();
        ticks += 1;
        assert!(ticks < TABLE_TICKS, "no numeric table landed");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let prices: Vec<String> = (0..1_000)
        .map(|tick| format!("{:.2}", 187.0 + f64::from(tick) * 0.37))
        .collect();
    let mut out = [GlyphPlace::default(); 16];
    let frame = |engine: &mut TextEngine, out: &mut [GlyphPlace]| {
        let mut width = 0.0;
        engine.drain_numeric();
        for price in &prices {
            let table = engine.numeric(black_box(id)).expect("landed");
            width += table
                .place(black_box(price.as_bytes()), 13.0, out)
                .expect("every byte accepted");
            let line_y = table.baseline(13.0, 16.0);
            for glyph in &out[..price.len()] {
                black_box(table.locate(glyph, 13.0, 1.0, line_y));
            }
        }
        width
    };
    // Control: the counter sees this thread, and a changed price shaped
    // through the engine allocates.
    let before = allocations();
    black_box(engine.shape("187.42", id, None, 1.0));
    assert!(allocations() - before > 0, "a shape miss allocates");

    let shapes = engine.shape_invocations();
    let before = allocations();
    for _ in 0..10 {
        black_box(frame(&mut engine, &mut out));
    }
    assert_eq!(
        allocations() - before,
        0,
        "allocations in 10,000 changed prices read, placed and located"
    );
    assert_eq!(engine.shape_invocations(), shapes, "and no shape");
}

/// An icon's key and box are read from a table: no allocation at any size,
/// nor for an icon the library lacks.
#[test]
fn an_icon_lookup_allocates_nothing() {
    let before = allocations();
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .icon_sets(&[&PHOSPHOR])
        .build();
    assert!(allocations() - before > 0, "control: the build allocates");
    let before = allocations();
    let mut found = 0_usize;
    for em in 1..=64 {
        for index in 0..=PHOSPHOR.codes.len() as u16 {
            let id = IconId {
                set: PHOSPHOR.id,
                index,
            };
            let icon = library.icon(black_box(id), IconWeight::Bold, black_box(em));
            found += usize::from(black_box(icon).is_some());
        }
    }
    assert_eq!(allocations() - before, 0, "allocations in 16,448 lookups");
    assert_eq!(found, 64 * PHOSPHOR.codes.len(), "all but the one past it");
}

/// What a shape miss costs by kind, through an engine: allocations per
/// miss and the fastest round's wall time per miss. Each round shapes
/// texts no earlier round shaped, in a fresh engine, so every request
/// misses. Timing, so ignored: run it in release with
/// `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn miss_costs() {
    use kui_text::TextOverflow;
    use std::time::{Duration, Instant};

    const MISSES: usize = 200;
    const ROUNDS: usize = 9;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    let wrapping = TextStyle::default()
        .max_lines(2)
        .overflow(TextOverflow::Ellipsis);
    // Name, style, width, whether the ellipsis cuts, lines laid out, and
    // whether the texts are headlines (52 bytes) rather than readings (17).
    let kinds = [
        ("plain, no width", plain, None, false, 1, false),
        (
            "label that fits (400 px)",
            label,
            Some(400),
            false,
            1,
            false,
        ),
        (
            "2-line label that fits (80 px)",
            wrapping,
            Some(80),
            false,
            2,
            false,
        ),
        ("label cut (60 px)", label, Some(60), true, 1, false),
        ("headline cut (200 px)", label, Some(200), true, 1, true),
    ];
    let mut tick = 0_u32;
    for (name, style, width, cut, lines, headline) in kinds {
        let mut fastest = Duration::MAX;
        let mut per_miss = Vec::new();
        for _ in 0..ROUNDS {
            let texts: Vec<String> = (0..MISSES)
                .map(|_| {
                    tick += 1;
                    let value = format!("{}.{:02}", 100 + tick / 100, tick % 100);
                    if headline {
                        format!("Maple leaves dance at {value} after the moorland rain")
                    } else {
                        format!("TEMP {value} +1.3%")
                    }
                })
                .collect();
            let mut engine = TextEngine::new(&library);
            let id = engine.style(&style);
            // Builds the shape plans and the style's match outside the
            // rounds.
            black_box(engine.shape("TEMP 99.99 +1.3%", id, width, 1.0));
            let shapes = engine.shape_invocations();
            let before = allocations();
            let started = Instant::now();
            for text in &texts {
                black_box(engine.shape(text, id, width, 1.0).expect("a known id"));
            }
            let elapsed = started.elapsed();
            per_miss.push((allocations() - before) as f64 / MISSES as f64);
            fastest = fastest.min(elapsed);
            assert_eq!(
                engine.shape_invocations() - shapes,
                MISSES as u64,
                "{name}: every request misses"
            );
            // Anchor: a cut label's size is not the uncut shape's.
            let size = engine
                .shape(&texts[0], id, width, 1.0)
                .expect("a known id")
                .size();
            let uncut = style.overflow(TextOverflow::Visible);
            let whole = engine.shape_style(&texts[0], &uncut, width, 1.0).size();
            assert_eq!(size != whole, cut, "{name}: cut as the kind says");
            let line = engine.shape_style("A", &plain, None, 1.0).height();
            assert_eq!(
                size.height,
                lines as f32 * line,
                "{name}: laid out in {lines} lines"
            );
        }
        per_miss.sort_unstable_by(f64::total_cmp);
        println!(
            "{name}: {:.2} us per miss (fastest of {ROUNDS} rounds of {MISSES}), \
             {:.1} allocations per miss (median)",
            fastest.as_secs_f64() * 1e6 / MISSES as f64,
            per_miss[ROUNDS / 2],
        );
    }
}

/// A shape miss reuses its engine's buffer, and an ellipsis label that
/// fits keeps its search's first shape: the label's misses allocate what
/// the same texts with no ellipsis do, and a plain miss stays under what a
/// new buffer per miss cost (31 allocations a miss on these texts; 15 with
/// the buffer reused). A label that is cut reads its cut from the whole
/// text's shape, reuses cached ellipsis metrics (F-355 P1) and engine-owned
/// scratch buffers (F-355 P2), and stays strictly below the F-331 baseline
/// (52 allocations a miss before F-355; 36–37 with cached ellipsis metrics
/// and reused scratch on both `shape_style` and `shape(id)`).
#[test]
fn a_miss_reuses_the_engines_buffer() {
    use kui_text::TextOverflow;

    const MISSES: u64 = 50;
    const CUT_BOUND: u64 = 42;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let label = TextStyle::default().single_line();
    // Allocations over `MISSES` never-seen texts of one length, in a fresh
    // engine after one warm miss.
    let misses_style = |round: u64, style: &TextStyle, width: Option<u32>| {
        let texts: Vec<String> = (0..MISSES)
            .map(|tick| format!("TEMP {round}{tick:03}.42 +1.3%"))
            .collect();
        let mut engine = TextEngine::new(&library);
        black_box(engine.shape_style("TEMP 9999.42 +1.3%", style, width, 1.0));
        let shapes = engine.shape_invocations();
        let before = allocations();
        for text in &texts {
            black_box(engine.shape_style(text, style, width, 1.0));
        }
        let allocated = allocations() - before;
        assert_eq!(
            engine.shape_invocations() - shapes,
            MISSES,
            "every request misses"
        );
        allocated
    };
    let misses_id = |round: u64, style: &TextStyle, width: Option<u32>| {
        let texts: Vec<String> = (0..MISSES)
            .map(|tick| format!("TEMP {round}{tick:03}.42 +1.3%"))
            .collect();
        let mut engine = TextEngine::new(&library);
        let id = engine.style(style);
        black_box(engine.shape("TEMP 9999.42 +1.3%", id, width, 1.0));
        let shapes = engine.shape_invocations();
        let before = allocations();
        for text in &texts {
            black_box(engine.shape(text, id, width, 1.0).expect("known id"));
        }
        let allocated = allocations() - before;
        assert_eq!(
            engine.shape_invocations() - shapes,
            MISSES,
            "every request misses"
        );
        allocated
    };
    let fitting = misses_style(1, &label, Some(400));
    let unlabelled = misses_style(2, &label.overflow(TextOverflow::Visible), Some(400));
    assert!(fitting > 0, "anchor: the counter sees the misses");
    assert_eq!(fitting, unlabelled, "a fitting label shapes once");
    let plain = misses_style(3, &TextStyle::default(), None);
    assert!(
        plain <= 20 * MISSES,
        "{:.1} allocations per plain miss",
        plain as f64 / MISSES as f64
    );
    let cut_style = misses_style(4, &label, Some(60));
    assert!(
        cut_style <= CUT_BOUND * MISSES,
        "{:.1} allocations per shape_style cut label miss (bound {CUT_BOUND})",
        cut_style as f64 / MISSES as f64
    );
    let cut_id = misses_id(5, &label, Some(60));
    assert!(
        cut_id <= CUT_BOUND * MISSES,
        "{:.1} allocations per shape(id) cut label miss (bound {CUT_BOUND})",
        cut_id as f64 / MISSES as f64
    );
}

/// What a shape hit costs, per width lane, through an engine: the fastest
/// of 7 repeats of 400 rounds over 256 texts, in nanoseconds per hit. Each
/// lane runs in a fresh engine whose first entry is another text (as in
/// F-354's rows, so the numbers compare), and that holds the texts'
/// unbounded entries only where the lane says. Lanes: no
/// width; a width the text fits, served from the unbounded entry; a width
/// it wraps at, its own entry after a look at the unbounded one, and with
/// no unbounded entry to look at; an ellipsis label that fits, served from
/// the unbounded entry; one the ellipsis cuts, its own entry after a look
/// at the label's unbounded one. Every timed lookup hits and allocates
/// nothing. Timing, so ignored: run it in release with `--ignored
/// --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn hit_costs() {
    use std::time::Instant;

    const ROUNDS: usize = 400;
    const REPEATS: usize = 7;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    let texts: Vec<String> = (0..256)
        .map(|index| format!("PX {:.2}", 100.0 + f64::from(index) * 0.37))
        .collect();
    // Anchors: at 30 px the texts wrap, at 40 px the label is cut, at
    // 1,000 and 400 px both fit.
    let mut probe = TextEngine::new(&library);
    for text in &texts {
        let line = probe.shape_style(text, &plain, None, 1.0).size();
        let label_line = probe.shape_style(text, &label, None, 1.0).size();
        assert!(probe.shape_style(text, &plain, Some(30), 1.0).size().height > line.height);
        assert!(probe.shape_style(text, &label, Some(40), 1.0).size().width < label_line.width);
        assert_eq!(
            probe.shape_style(text, &plain, Some(1_000), 1.0).size(),
            line
        );
        assert_eq!(
            probe.shape_style(text, &label, Some(400), 1.0).size(),
            label_line
        );
    }
    // Name, style, width, whether the texts' unbounded entries are made
    // first, and whether the unbounded entry serves the width.
    for (lane, style, width, unbounded_first, shared) in [
        ("no width", plain, None, false, false),
        ("fits (1,000 px)", plain, Some(1_000), false, true),
        ("wraps (30 px)", plain, Some(30), true, false),
        ("wraps, no unbounded entry", plain, Some(30), false, false),
        ("label fits (400 px)", label, Some(400), false, true),
        ("label cut (40 px)", label, Some(40), true, false),
    ] {
        let mut engine = TextEngine::new(&library);
        black_box(engine.shape_style("another text", &style, None, 1.0));
        let warm = allocations();
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape_style(text, &style, None, 1.0));
            }
        }
        let shapes = engine.shape_invocations();
        for text in &texts {
            black_box(engine.shape_style(text, &style, width, 1.0));
        }
        assert!(allocations() > warm, "anchor: the counter sees the misses");
        assert_eq!(
            engine.shape_invocations() - shapes,
            texts.len() as u64,
            "anchor: {lane}: each text missed once"
        );
        let shapes = engine.shape_invocations();
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for text in &texts {
                    black_box(
                        engine
                            .shape_style(black_box(text), &style, width, 1.0)
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * texts.len()) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(
            engine.shape_invocations(),
            shapes,
            "{lane}: every lookup hits"
        );
        assert_eq!(allocations() - before, 0, "{lane}: a hit allocates nothing");
        if shared {
            // Served from the unbounded entry: a request with no width hits.
            black_box(engine.shape_style(&texts[0], &style, None, 1.0));
            assert_eq!(engine.shape_invocations(), shapes, "anchor: {lane}: shared");
        }
        println!("hit, {lane}: {best:.1} ns");
    }
}

/// Percentiles of `times` (sorted here): the median, the 99th, the 99.9th
/// and the largest, in nanoseconds.
fn spread(times: &mut [u32]) -> [u32; 4] {
    times.sort_unstable();
    let at = |permille: usize| times[(times.len() - 1) * permille / 1_000];
    [at(500), at(990), at(999), times[times.len() - 1]]
}

/// What a hit costs with the engine's cache full: 10,000 entries, read in
/// an order that strides across them, so each hit finds its entry, its
/// text and its shape out of the nearest caches, as a full frame's texts
/// do. Lanes: no width, one entry per text; a width the texts fit,
/// served from their unbounded entries; widths the texts wrap at and the
/// label is cut at, each text with its unbounded entry and its own (5,000
/// texts). Every timed lookup hits, marks its entry used (a write the
/// first time only) and allocates nothing. Timing, so ignored: run it in
/// release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_hit_costs() {
    use std::time::Instant;

    const REPEATS: usize = 7;
    const ROUNDS: usize = 20;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    // Name, style, width, texts, whether the texts' unbounded entries are
    // made first, and whether the unbounded entry serves the width.
    for (lane, style, width, count, unbounded_first, shared) in [
        ("no width", plain, None, 10_000, false, false),
        ("fits (1,000 px)", plain, Some(1_000), 10_000, false, true),
        ("wraps (30 px)", plain, Some(30), 5_000, true, false),
        ("label cut (40 px)", label, Some(40), 5_000, true, false),
    ] {
        let texts: Vec<String> = (0..count)
            .map(|index| format!("PX {:.2}", 100.0 + index as f64 * 0.37))
            .collect();
        // A stride prime to the count: each text once a round, its
        // neighbours far apart.
        let order: Vec<&String> = (0..count)
            .map(|index| &texts[(index * 7_919) % count])
            .collect();
        let mut engine = TextEngine::new(&library);
        let warm = allocations();
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape_style(text, &style, None, 1.0));
            }
        }
        for text in &texts {
            black_box(engine.shape_style(text, &style, width, 1.0));
        }
        assert!(
            allocations() > warm,
            "anchor: {lane}: the counter sees the misses allocate"
        );
        assert_eq!(
            engine.evictions(),
            0,
            "anchor: {lane}: the cache holds them all"
        );
        let made = engine.shape_invocations();
        let expected = count * (1 + usize::from(unbounded_first));
        assert_eq!(made, expected as u64, "anchor: {lane}: one shape per entry");
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for text in &order {
                    black_box(
                        engine
                            .shape_style(black_box(text), &style, width, 1.0)
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * count) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(
            engine.shape_invocations(),
            made,
            "{lane}: every lookup hits"
        );
        assert_eq!(allocations() - before, 0, "{lane}: a hit allocates nothing");
        if shared {
            for text in &texts {
                black_box(engine.shape_style(text, &style, None, 1.0));
            }
            assert_eq!(
                engine.shape_invocations(),
                made,
                "anchor: {lane}: the width was served from the unbounded entries"
            );
        }
        black_box(engine.shape_style("one more text", &style, width, 1.0));
        assert_eq!(engine.evictions(), 1, "anchor: {lane}: the cache was full");
        println!("full-cache hit, {lane}: {best:.1} ns ({count} texts)");
    }
}

/// Same lanes as [`full_cache_hit_costs`], calling `engine.begin_frame()`
/// every round (1 lookup per text per frame, dirtying every entry's frame
/// stamp) and every 2 rounds (Measure + Paint: dirtying on the first hit,
/// read-only on the second), plus periodic wrap remaps. Reports honest
/// per-frame hit cost alongside the apples-to-apples F-354 comparison.
/// Timing, so ignored: run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_hit_costs_per_frame() {
    use std::time::Instant;

    const REPEATS: usize = 7;
    const ROUNDS: usize = 20;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    for (mode, stride) in [
        ("every-round begin_frame", 1_usize),
        ("measure+paint begin_frame", 2),
    ] {
        for (lane, style, width, count, unbounded_first) in [
            ("no width", plain, None, 10_000, false),
            ("fits (1,000 px)", plain, Some(1_000), 10_000, false),
            ("wraps (30 px)", plain, Some(30), 5_000, true),
            ("label cut (40 px)", label, Some(40), 5_000, true),
        ] {
            let texts: Vec<String> = (0..count)
                .map(|index| format!("PX {:.2}", 100.0 + index as f64 * 0.37))
                .collect();
            let order: Vec<&String> = (0..count)
                .map(|index| &texts[(index * 7_919) % count])
                .collect();
            let mut engine = TextEngine::new(&library);
            if unbounded_first {
                for text in &texts {
                    black_box(engine.shape_style(text, &style, None, 1.0));
                }
            }
            for text in &texts {
                black_box(engine.shape_style(text, &style, width, 1.0));
            }
            let made = engine.shape_invocations();
            let before = allocations();
            let mut best = f64::MAX;
            for _ in 0..REPEATS {
                let started = Instant::now();
                for round in 0..ROUNDS {
                    if round.is_multiple_of(stride) {
                        engine.begin_frame();
                    }
                    for text in &order {
                        black_box(
                            engine
                                .shape_style(black_box(text), &style, width, 1.0)
                                .width(),
                        );
                    }
                }
                let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * count) as f64;
                best = best.min(per_hit);
            }
            assert_eq!(
                engine.shape_invocations(),
                made,
                "{lane}: every lookup hits"
            );
            assert_eq!(allocations() - before, 0, "{lane}: a hit allocates nothing");
            println!("full-cache hit ({mode}), {lane}: {best:.1} ns ({count} texts)");
        }
    }
}

/// What a miss costs with the engine's cache full, so each miss also
/// drops a shape the frame clock finds unused this frame: the median, 99th and 99.9th
/// percentile and the largest of 300,000 misses one by one, and the
/// misses over 20 and 50 µs. A miss is the shaping, the entry's text and
/// the table's insert. The engine's table never rehashes:
/// `shape_cache::tests::a_full_cache_never_rehashes` times its inserts
/// against the hashbrown table it replaced, which, with room for only the
/// capacity, rehashed about every 218,000 misses. Timing, so ignored: run
/// it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_miss_costs() {
    use std::fmt::Write as _;
    use std::time::Instant;

    const MISSES: usize = 300_000;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let mut engine = TextEngine::new(&library);
    let mut text = String::new();
    let mut tick = 0_u64;
    let mut next = |text: &mut String| {
        tick += 1;
        text.clear();
        write!(text, "TEMP {}.{:02} +1.3%", 100 + tick / 100, tick % 100).expect("a String");
    };
    // Fill the cache: misses until the first eviction.
    while engine.evictions() == 0 {
        next(&mut text);
        black_box(engine.shape_style(&text, &plain, None, 1.0));
    }
    let shapes = engine.shape_invocations();
    let mut times = Vec::with_capacity(MISSES);
    for _ in 0..MISSES {
        next(&mut text);
        let started = Instant::now();
        black_box(engine.shape_style(black_box(&text), &plain, None, 1.0));
        times.push(u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX));
    }
    assert_eq!(
        engine.shape_invocations() - shapes,
        MISSES as u64,
        "anchor: every request misses"
    );
    assert_eq!(
        engine.evictions(),
        MISSES as u64 + 1,
        "anchor: every miss evicts"
    );
    let over = |ns: u32| times.iter().filter(|&&time| time > ns).count();
    let (over_20, over_50) = (over(20_000), over(50_000));
    let [median, p99, p999, max] = spread(&mut times);
    println!(
        "full-cache miss, no width: median {median} ns, p99 {p99} ns, p99.9 {p999} ns, \
         max {max} ns; {over_20} over 20 us, {over_50} over 50 us ({MISSES} misses)"
    );
}

/// Multi-frame and high-occupancy stale-scan miss timings (F-353 R1):
/// - Arm 1 advances `engine.begin_frame()` every 10 misses across 300,000
///   misses (`crowded_frames() == 0`), exercising the stale-tier eviction path
///   instead of the single-frame crowded shortcut.
/// - Arm 2 hits 9,990 of 10,000 entries each frame and then misses 10 times
///   across 50 frames (500 timed misses, `crowded_frames() == 0`), forcing
///   long-distance SWAR stale scans on every eviction.
///
/// Timing, so ignored: run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_miss_costs_multi_frame() {
    use std::fmt::Write as _;
    use std::time::Instant;

    const MISSES: usize = 300_000;
    const FRAME_EVERY: usize = 10;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();

    // Arm 1: begin_frame() every 10 misses across 300,000 misses.
    let mut engine = TextEngine::new(&library);
    let mut text = String::new();
    let mut tick = 0_u64;
    let mut next = |text: &mut String| {
        tick += 1;
        text.clear();
        write!(text, "TEMP {}.{:02} +1.3%", 100 + tick / 100, tick % 100).expect("a String");
    };
    for idx in 0_usize..10_000 {
        if idx.is_multiple_of(FRAME_EVERY) {
            engine.begin_frame();
        }
        next(&mut text);
        black_box(engine.shape_style(&text, &plain, None, 1.0));
    }
    assert_eq!(engine.evictions(), 0, "anchor: cache exactly full");
    assert_eq!(engine.crowded_frames(), 0, "anchor: never crowded");
    let shapes = engine.shape_invocations();
    let mut times = Vec::with_capacity(MISSES);
    for miss in 0..MISSES {
        if miss.is_multiple_of(FRAME_EVERY) {
            engine.begin_frame();
        }
        next(&mut text);
        let started = Instant::now();
        black_box(engine.shape_style(black_box(&text), &plain, None, 1.0));
        times.push(u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX));
    }
    assert_eq!(engine.shape_invocations() - shapes, MISSES as u64);
    assert_eq!(engine.evictions(), MISSES as u64);
    assert_eq!(
        engine.crowded_frames(),
        0,
        "anchor: multi-frame arm never enters crowded mode"
    );
    let over = |ns: u32| times.iter().filter(|&&time| time > ns).count();
    let (over_20, over_50) = (over(20_000), over(50_000));
    let [median, p99, p999, max] = spread(&mut times);
    println!(
        "full-cache miss (begin_frame every {FRAME_EVERY}), no width: median {median} ns, \
         p99 {p99} ns, p99.9 {p999} ns, max {max} ns; {over_20} over 20 us, \
         {over_50} over 50 us ({MISSES} misses, crowded {})",
        engine.crowded_frames(),
    );

    // Arm 2: high-occupancy stale scan (9,990 hot hits + 10 misses per frame x 50 frames).
    let mut engine = TextEngine::new(&library);
    let hot: Vec<String> = (0..9_990).map(|i| format!("HOT {i:05}.00 +0.1%")).collect();
    for s in &hot {
        black_box(engine.shape_style(s, &plain, None, 1.0));
    }
    for i in 0..10 {
        let s = format!("SEED {i:04}");
        black_box(engine.shape_style(&s, &plain, None, 1.0));
    }
    // Age the 10 seed entries past prev_frame so every timed frame hits stale eviction.
    for _ in 0..2 {
        engine.begin_frame();
        for s in &hot {
            black_box(engine.shape_style(s, &plain, None, 1.0));
        }
    }
    let mut stale_times = Vec::with_capacity(500);
    let mut miss_id = 0_u64;
    for _ in 0..50 {
        engine.begin_frame();
        for s in &hot {
            black_box(engine.shape_style(s, &plain, None, 1.0));
        }
        for _ in 0..10 {
            miss_id += 1;
            let s = format!("MISS {miss_id:05}.42 +1.3%");
            let started = Instant::now();
            black_box(engine.shape_style(black_box(&s), &plain, None, 1.0));
            stale_times.push(u32::try_from(started.elapsed().as_nanos()).unwrap_or(u32::MAX));
        }
    }
    assert_eq!(engine.evictions(), 500);
    assert_eq!(
        engine.crowded_frames(),
        0,
        "anchor: high-occupancy stale arm never enters crowded mode"
    );
    let [s_med, s_p99, s_p999, s_max] = spread(&mut stale_times);
    println!(
        "full-cache miss (9990 hot + 10 misses/frame), no width: median {s_med} ns, \
         p99 {s_p99} ns, p99.9 {s_p999} ns, max {s_max} ns (500 misses, crowded {})",
        engine.crowded_frames(),
    );
}

/// Same lanes as [`hit_costs`], exercising [`TextEngine::shape`] (precomputed
/// `ResolvedStyle` key prefix, F-355 P3) instead of [`TextEngine::shape_style`].
/// Timing, so ignored: run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn hit_costs_by_id() {
    use std::time::Instant;

    const ROUNDS: usize = 400;
    const REPEATS: usize = 7;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    let texts: Vec<String> = (0..256)
        .map(|index| format!("PX {:.2}", 100.0 + f64::from(index) * 0.37))
        .collect();
    for (lane, style, width, unbounded_first) in [
        ("no width", plain, None, false),
        ("fits (1,000 px)", plain, Some(1_000), false),
        ("wraps (30 px)", plain, Some(30), true),
        ("wraps, no unbounded entry", plain, Some(30), false),
        ("label fits (400 px)", label, Some(400), false),
        ("label cut (40 px)", label, Some(40), true),
    ] {
        let mut engine = TextEngine::new(&library);
        let id = engine.style(&style);
        black_box(engine.shape("another text", id, None, 1.0));
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape(text, id, None, 1.0));
            }
        }
        let shapes = engine.shape_invocations();
        for text in &texts {
            black_box(engine.shape(text, id, width, 1.0));
        }
        assert_eq!(engine.shape_invocations() - shapes, texts.len() as u64);
        let shapes = engine.shape_invocations();
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for text in &texts {
                    black_box(
                        engine
                            .shape(black_box(text), id, width, 1.0)
                            .expect("known id")
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * texts.len()) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(engine.shape_invocations(), shapes);
        assert_eq!(allocations() - before, 0);
        println!("hit (shape id), {lane}: {best:.1} ns");
    }
}

/// Same lanes as [`full_cache_hit_costs`], exercising [`TextEngine::shape`]
/// (precomputed `ResolvedStyle` key prefix, F-355 P3). Timing, so ignored:
/// run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_hit_costs_by_id() {
    use std::time::Instant;

    const REPEATS: usize = 7;
    const ROUNDS: usize = 20;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    for (lane, style, width, count, unbounded_first) in [
        ("no width", plain, None, 10_000, false),
        ("fits (1,000 px)", plain, Some(1_000), 10_000, false),
        ("wraps (30 px)", plain, Some(30), 5_000, true),
        ("label cut (40 px)", label, Some(40), 5_000, true),
    ] {
        let texts: Vec<String> = (0..count)
            .map(|index| format!("PX {:.2}", 100.0 + index as f64 * 0.37))
            .collect();
        let order: Vec<&String> = (0..count)
            .map(|index| &texts[(index * 7_919) % count])
            .collect();
        let mut engine = TextEngine::new(&library);
        let id = engine.style(&style);
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape(text, id, None, 1.0));
            }
        }
        for text in &texts {
            black_box(engine.shape(text, id, width, 1.0));
        }
        let made = engine.shape_invocations();
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for text in &order {
                    black_box(
                        engine
                            .shape(black_box(text), id, width, 1.0)
                            .expect("known id")
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * count) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(engine.shape_invocations(), made);
        assert_eq!(allocations() - before, 0);
        println!("full-cache hit (shape id), {lane}: {best:.1} ns ({count} texts)");
    }
}

/// Same lanes as [`hit_costs_by_id`], retaining each text's [`kui_text::ShapeHandle`]
/// and calling [`TextEngine::shape_with_handle`] (F-381). Timing, so ignored:
/// run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn hit_costs_with_handle() {
    use std::time::Instant;

    const ROUNDS: usize = 400;
    const REPEATS: usize = 7;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    let texts: Vec<String> = (0..256)
        .map(|index| format!("PX {:.2}", 100.0 + f64::from(index) * 0.37))
        .collect();
    for (lane, style, width, unbounded_first) in [
        ("no width", plain, None, false),
        ("fits (1,000 px)", plain, Some(1_000), false),
        ("wraps (30 px)", plain, Some(30), true),
        ("wraps, no unbounded entry", plain, Some(30), false),
        ("label fits (400 px)", label, Some(400), false),
        ("label cut (40 px)", label, Some(40), true),
    ] {
        let mut engine = TextEngine::new(&library);
        let id = engine.style(&style);
        black_box(engine.shape("another text", id, None, 1.0));
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape(text, id, None, 1.0));
            }
        }
        let shapes = engine.shape_invocations();
        let handles: Vec<_> = texts
            .iter()
            .map(|text| {
                engine
                    .shape_with_handle(text, id, width, 1.0, None)
                    .expect("known id")
                    .0
            })
            .collect();
        assert_eq!(engine.shape_invocations() - shapes, texts.len() as u64);
        let shapes = engine.shape_invocations();
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for (text, &handle) in texts.iter().zip(&handles) {
                    black_box(
                        engine
                            .shape_with_handle(
                                black_box(text),
                                id,
                                width,
                                1.0,
                                Some(black_box(handle)),
                            )
                            .expect("known id")
                            .1
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * texts.len()) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(engine.shape_invocations(), shapes);
        assert_eq!(allocations() - before, 0);
        println!("hit (shape handle), {lane}: {best:.1} ns");
    }
}

/// Same lanes as [`full_cache_hit_costs_by_id`], retaining each text's
/// [`kui_text::ShapeHandle`] and calling [`TextEngine::shape_with_handle`]
/// (F-381). Timing, so ignored: run it in release with `--ignored --nocapture`.
#[test]
#[ignore = "timing: run in release with --ignored --nocapture"]
fn full_cache_hit_costs_with_handle() {
    use std::time::Instant;

    const REPEATS: usize = 7;
    const ROUNDS: usize = 20;
    let library = FontLibrary::builder()
        .system_fonts(SystemFonts::None)
        .font_data(TUFFY)
        .default_family("Tuffy")
        .build();
    let plain = TextStyle::default();
    let label = TextStyle::default().single_line();
    for (lane, style, width, count, unbounded_first) in [
        ("no width", plain, None, 10_000, false),
        ("fits (1,000 px)", plain, Some(1_000), 10_000, false),
        ("wraps (30 px)", plain, Some(30), 5_000, true),
        ("label cut (40 px)", label, Some(40), 5_000, true),
    ] {
        let texts: Vec<String> = (0..count)
            .map(|index| format!("PX {:.2}", 100.0 + index as f64 * 0.37))
            .collect();
        let mut engine = TextEngine::new(&library);
        let id = engine.style(&style);
        if unbounded_first {
            for text in &texts {
                black_box(engine.shape(text, id, None, 1.0));
            }
        }
        let handles: Vec<_> = texts
            .iter()
            .map(|text| {
                engine
                    .shape_with_handle(text, id, width, 1.0, None)
                    .expect("known id")
                    .0
            })
            .collect();
        let order: Vec<(&String, _)> = (0..count)
            .map(|index| {
                let at = (index * 7_919) % count;
                (&texts[at], handles[at])
            })
            .collect();
        let made = engine.shape_invocations();
        let before = allocations();
        let mut best = f64::MAX;
        for _ in 0..REPEATS {
            let started = Instant::now();
            for _ in 0..ROUNDS {
                for &(text, handle) in &order {
                    black_box(
                        engine
                            .shape_with_handle(
                                black_box(text),
                                id,
                                width,
                                1.0,
                                Some(black_box(handle)),
                            )
                            .expect("known id")
                            .1
                            .width(),
                    );
                }
            }
            let per_hit = started.elapsed().as_nanos() as f64 / (ROUNDS * count) as f64;
            best = best.min(per_hit);
        }
        assert_eq!(engine.shape_invocations(), made);
        assert_eq!(allocations() - before, 0);
        println!("full-cache hit (shape handle), {lane}: {best:.1} ns ({count} texts)");
    }
}
