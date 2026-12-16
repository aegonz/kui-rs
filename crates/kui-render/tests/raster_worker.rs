//! The raster worker, each test on a device of its own with a gated fake
//! source: a first use lands within the apply that assigned it; a waiting
//! window is woken by its last raster; what the wait leaves lands one
//! frame late, the window's waker called once; prewarm runs behind first
//! uses, and a first use no slot wants any more behind the wanted ones;
//! a chunk of slow rasters stops at the worker's time budget, so a first
//! use queued meanwhile is the next raster (F-783); terminal failures draw
//! nothing and are counted by reason, and the worker outlives a source
//! that panics; every raster gains an empty texel
//! on each side, four bytes wide for an RGBA raster, which is placed,
//! shown and drawn in its own colour; a stop ends a window's wait, a stopped
//! worker returns and no window waits for it, nor for a worker dropped
//! unstopped, and a worker's stopper stops no later worker. Needs the
//! Metal adapter; never skipped.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use kui_records::{
    DeltaFlags, FrameDelta, GlyphKeyBits, GlyphRec, Layer, Paint, RowIndex, Run, SegmentHeader,
    SegmentId, SlotRef,
};
use kui_render::{
    ApplyReport, DeviceOptions, DeviceShared, Outcome, Raster, RasterOut, RasterSource, RasterStop,
    RetainedTarget, WindowConfig, WindowRenderer,
};
use kui_types::Color;

/// What the fake source makes of a key, by its first word.
const COVERAGE: u32 = 0;
const EMPTY: u32 = 1;
const COLOR: u32 = 2;
const UNKNOWN: u32 = 3;
const PANICS: u32 = 4;
const MALFORMED: u32 = 5;
const HUGE: u32 = 6;
const FLING_TILE: u32 = 7;
const RGBA: u32 = 8;
const RGBA_MALFORMED: u32 = 9;
/// A coverage raster that takes [`SLOW_RASTER`], as a hostile colour
/// face's PNG at kui-text's caps does (about 150 ms).
const SLOW: u32 = 10;

/// How long a [`SLOW`] raster takes: five of the worker's budgets.
const SLOW_RASTER: Duration = Duration::from_millis(20);

/// The fake source's coverage raster: 4 × 5 texels of 255, its top-left
/// 5 pixels above the glyph's whole pixel.
const SIZE: [u16; 2] = [4, 5];
const BEARING: [i16; 2] = [0, -5];

fn key(kind: u32, n: u32) -> GlyphKeyBits {
    GlyphKeyBits::from_words([kind, n, 0x7273_7472, 0])
}

/// Holds the worker inside its source while closed.
#[derive(Default)]
struct Gate {
    /// Open, and how many rasters it holds.
    state: Mutex<(bool, u32)>,
    changed: Condvar,
}

impl Gate {
    fn set(&self, open: bool) {
        self.state.lock().unwrap().0 = open;
        self.changed.notify_all();
    }

    fn pass(&self) {
        let mut state = self.state.lock().unwrap();
        state.1 += 1;
        while !state.0 {
            state = self.changed.wait(state).unwrap();
        }
        state.1 -= 1;
    }

    fn held(&self) -> u32 {
        self.state.lock().unwrap().1
    }
}

/// Rasters by the key's kind, once its gate is open, and logs each key.
struct Fake {
    gate: Arc<Gate>,
    log: Arc<Mutex<Vec<GlyphKeyBits>>>,
}

impl RasterSource for Fake {
    fn rasterize(&mut self, key: GlyphKeyBits, out: &mut RasterOut) -> Raster {
        self.gate.pass();
        self.log.lock().unwrap().push(key);
        let coverage = |out: &mut RasterOut, [w, h]: [u16; 2]| {
            out.pixels.resize(usize::from(w) * usize::from(h), 255);
        };
        match key.words()[0] {
            COVERAGE => {
                coverage(out, SIZE);
                Raster::Coverage {
                    size: SIZE,
                    bearing: BEARING,
                }
            }
            SLOW => {
                std::thread::sleep(SLOW_RASTER);
                coverage(out, SIZE);
                Raster::Coverage {
                    size: SIZE,
                    bearing: BEARING,
                }
            }
            EMPTY => Raster::Empty,
            COLOR => Raster::ColorFailed,
            UNKNOWN => Raster::UnknownFace,
            PANICS => panic!("the fake source fails on purpose"),
            MALFORMED => {
                coverage(out, [3, 3]);
                Raster::Coverage {
                    size: SIZE,
                    bearing: BEARING,
                }
            }
            HUGE => {
                coverage(out, [40, 40]);
                Raster::Coverage {
                    size: [40, 40],
                    bearing: [0, -40],
                }
            }
            FLING_TILE => {
                // 32 x 32 -> padded 34 x 34 = 1,156 B -> 1,168 B heap block.
                coverage(out, [32, 32]);
                Raster::Coverage {
                    size: [32, 32],
                    bearing: [0, -32],
                }
            }
            RGBA => {
                // The coverage raster's box in opaque orange texels.
                let texels = usize::from(SIZE[0]) * usize::from(SIZE[1]);
                out.pixels.extend([240, 120, 10, 255].repeat(texels));
                Raster::Rgba {
                    size: SIZE,
                    bearing: BEARING,
                }
            }
            RGBA_MALFORMED => {
                // One byte a texel: coverage's length, not RGBA's.
                coverage(out, SIZE);
                Raster::Rgba {
                    size: SIZE,
                    bearing: BEARING,
                }
            }
            kind => unreachable!("kind {kind}"),
        }
    }
}

/// A device with its worker running on a thread of its own, behind a gate
/// that starts `open`.
struct Rig {
    shared: Arc<DeviceShared>,
    gate: Arc<Gate>,
    log: Arc<Mutex<Vec<GlyphKeyBits>>>,
    stop: RasterStop,
    thread: Option<JoinHandle<()>>,
}

impl Rig {
    fn new(options: &DeviceOptions, open: bool) -> Self {
        let shared = common::device(options);
        let worker = shared.raster_worker().expect("the device's first worker");
        assert!(shared.raster_worker().is_none(), "one worker a device");
        let gate = Arc::new(Gate::default());
        gate.set(open);
        let log = Arc::new(Mutex::new(Vec::new()));
        let stop = worker.stopper();
        let source = Fake {
            gate: Arc::clone(&gate),
            log: Arc::clone(&log),
        };
        let thread = std::thread::Builder::new()
            .name("kui-raster".into())
            .spawn(move || worker.run(source))
            .expect("the worker's thread");
        Self {
            shared,
            gate,
            log,
            stop,
            thread: Some(thread),
        }
    }

    fn window(&self, first_use_wait: Duration) -> WindowRenderer {
        WindowRenderer::new(
            &self.shared,
            WindowConfig {
                first_use_wait,
                ..common::small_config()
            },
        )
    }

    /// Stop the worker and wait for its thread.
    fn stop(&mut self) {
        self.gate.set(true);
        self.stop.stop();
        if let Some(thread) = self.thread.take() {
            thread.join().expect("the worker returns");
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.stop();
    }
}

fn header(index: usize) -> SegmentHeader {
    SegmentHeader {
        id: SegmentId::new(index as u32, 0).expect("small index"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: index as u64,
        clip_group: 0,
    }
}

/// A delta drawing each glyph of `glyphs` (its slot's index, its key, its
/// whole origin) white, as a segment of its own at the slot's index, and
/// assigning its slot at generation 1; FULL with the root row when `full`.
/// A glyph of the RGBA fakes is pushed with no class (the colour
/// pipeline), every other one slim (the plain pipeline, as text).
fn draw(glyphs: &[(u32, GlyphKeyBits, [f32; 2])], full: bool) -> FrameDelta {
    let mut delta = FrameDelta::new();
    if full {
        delta.flags.insert(DeltaFlags::FULL);
        delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    }
    let white = Paint::Literal(Color::rgb(255, 255, 255));
    for &(index, key, origin) in glyphs {
        let slot = SlotRef::new(index, 1).expect("small index");
        let [x, y] = origin;
        let class = if [RGBA, RGBA_MALFORMED].contains(&key.words()[0]) {
            0
        } else {
            Run::SLIM
        };
        let mut segment = delta.begin_segment(header(index as usize));
        segment
            .push_with_bounds_flagged(
                &[GlyphRec::new(origin, slot, white, RowIndex::ZERO)],
                [x - 2.0, y - 8.0, x + 8.0, y + 2.0],
                1.0,
                class,
            )
            .expect("one row");
        segment.finish();
        delta.assign_slot(slot, key).expect("a glyph slot");
    }
    delta
}

/// The lit pixels of `pixels` (`width` wide) in `x0..x1` × `y0..y1`.
fn lit(pixels: &[u8], width: usize, [x0, y0, x1, y1]: [usize; 4]) -> Vec<(usize, usize)> {
    (y0..y1)
        .flat_map(|y| (x0..x1).map(move |x| (x, y)))
        .filter(|&(x, y)| pixels[(y * width + x) * 4 + 3] > 0)
        .collect()
}

/// The pixels the fake raster covers drawn at whole `origin`.
fn covered([x, y]: [usize; 2]) -> Vec<(usize, usize)> {
    (y - 5..y)
        .flat_map(|py| (x..x + 4).map(move |px| (px, py)))
        .collect()
}

/// The most one poll gap adds to counted time ([`Running`], [`Ticker`]):
/// a stop of the test run (a timing check's freeze stops it whole) counts
/// as one gap.
const GAP_MOST: Duration = Duration::from_millis(100);

/// How long a wait for something that must come may run, in counted time.
const MUST_COME: Duration = Duration::from_mins(1);

/// Time counted by its own polls: each adds the time since the one before,
/// at most [`GAP_MOST`].
struct Running {
    last: Instant,
    ran: Duration,
}

impl Running {
    fn new() -> Self {
        Self {
            last: Instant::now(),
            ran: Duration::ZERO,
        }
    }

    fn poll(&mut self) -> Duration {
        self.poll_at(Instant::now())
    }

    fn poll_at(&mut self, now: Instant) -> Duration {
        self.ran += now.saturating_duration_since(self.last).min(GAP_MOST);
        self.last = now;
        self.ran
    }
}

/// Counted time: short gaps count whole, and a ten-minute one (the run
/// stopped and resumed) counts as one [`GAP_MOST`].
#[test]
fn a_stop_counts_as_one_gap() {
    let mut running = Running::new();
    let start = running.last;
    let ms = Duration::from_millis;
    assert_eq!(running.poll_at(start + ms(5)), ms(5));
    let resumed = start + ms(5) + Duration::from_mins(10);
    assert_eq!(running.poll_at(resumed), ms(5) + GAP_MOST);
    assert_eq!(running.poll_at(resumed + ms(5)), ms(10) + GAP_MOST);
}

/// Wait up to [`MUST_COME`] of counted time for `done`.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let mut running = Running::new();
    while !done() {
        assert!(running.poll() < MUST_COME, "{what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Counts the time a call runs on a thread of its own, polling every
/// millisecond ([`Running`]) and once more after the stop, so a call that
/// ran `t` without being stopped counts at least `t`. The window's wait
/// for its first uses is wall-clock time, which a stop of the test run
/// cuts short; this tells such a wait from one that ran its bound.
struct Ticker {
    counted: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    thread: JoinHandle<()>,
}

impl Ticker {
    fn start() -> Self {
        let counted = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (count, stopped) = (Arc::clone(&counted), Arc::clone(&stop));
        // Counted from here, not from the thread's start.
        let mut running = Running::new();
        let thread = std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(1));
                let ran = running.poll().as_nanos();
                count.store(u64::try_from(ran).unwrap_or(u64::MAX), Ordering::Release);
                if stopped.load(Ordering::Acquire) {
                    break;
                }
            }
        });
        Self {
            counted,
            stop,
            thread,
        }
    }

    /// The counted time since the start.
    fn stop(self) -> Duration {
        self.stop.store(true, Ordering::Release);
        self.thread.join().expect("the ticker returns");
        Duration::from_nanos(self.counted.load(Ordering::Acquire))
    }
}

/// `window`'s apply of `delta`, and whether a wait in it was cut short: it
/// timed out within less counted time than `bound`, the window's first-use
/// wait, as only a stop of the test run (or a wall clock that jumped) can
/// make it. A try whose wait was cut says nothing.
fn uncut_apply(
    window: &mut WindowRenderer,
    delta: &FrameDelta,
    bound: Duration,
) -> (ApplyReport, bool) {
    let timed_out = window.counters().glyphs.timed_out;
    let ticker = Ticker::start();
    let applied = window.apply(delta);
    let counted = ticker.stop();
    let cut = window.counters().glyphs.timed_out > timed_out && counted < bound;
    (applied, cut)
}

/// Tries `attempt` until one returns `Some`, at most four times: a try
/// returns `None` when a wait in it was cut short ([`uncut_apply`]).
fn until_uncut(mut attempt: impl FnMut() -> Option<()>) {
    for tried in 1..=4 {
        if attempt().is_some() {
            return;
        }
        eprintln!("a first-use wait was cut short by a stop (try {tried} of 4)");
    }
    panic!("a first-use wait was cut short in all 4 tries");
}

/// The first-use wait of a window whose wait must end by a wake, long
/// before it runs out.
const WOKEN_WITHIN: Duration = Duration::from_secs(5);

#[test]
fn a_first_use_lands_within_the_apply_that_assigned_it() {
    until_uncut(a_first_use_lands_once);
}

/// One try of [`a_first_use_lands_within_the_apply_that_assigned_it`]: `None` when a wait was cut short by a stop.
fn a_first_use_lands_once() -> Option<()> {
    let mut rig = Rig::new(&DeviceOptions::default(), true);
    // A wait far past the worker's raster: it ends when the raster lands.
    let mut window = rig.window(WOKEN_WITHIN);
    let target = RetainedTarget::new(&rig.shared, 48, 32);
    let first = draw(&[(0, key(COVERAGE, 0), [10.0, 20.0])], true);
    let (applied, cut) = uncut_apply(&mut window, &first, WOKEN_WITHIN);
    if cut {
        return None;
    }
    assert_eq!(applied.slot_bytes, 16, "it landed in this apply");
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    // The worker may be done before the apply's end: then nothing is
    // waited for.
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (
            glyphs.requested,
            glyphs.timed_out,
            glyphs.overflow,
            glyphs.landed,
            glyphs.pending
        ),
        (1, 0, 0, 1, 0),
        "{glyphs:?}"
    );
    assert!(glyphs.waited <= 1, "{glyphs:?}");
    let pixels = target.read_pixels(&rig.shared);
    assert_eq!(
        lit(&pixels, 48, [0, 0, 48, 32]),
        covered([10, 20]),
        "the raster, texel for pixel; its border draws nothing"
    );
    // The raster gained a texel on each side: 6 × 7 bytes.
    let stats = rig.shared.glyph_atlas_stats();
    assert_eq!(
        (
            stats.first_use,
            stats.rastered,
            stats.rasters,
            stats.raster_bytes
        ),
        (1, 1, 1, 42),
        "{stats:?}"
    );
    assert!(window.set_glyph_waker(|| {}));
    assert!(!window.set_glyph_waker(|| {}), "one waker a window");
    // A new glyph whose raster lands within its apply damages its run
    // alone.
    let second = draw(&[(1, key(COVERAGE, 1), [30.0, 20.0])], false);
    let (applied, cut) = uncut_apply(&mut window, &second, WOKEN_WITHIN);
    if cut {
        return None;
    }
    assert_eq!(applied.slot_bytes, 16);
    assert!(
        matches!(window.render(&target).outcome, Outcome::Damaged(_)),
        "a landing within the apply"
    );
    let pixels = target.read_pixels(&rig.shared);
    assert_eq!(lit(&pixels, 48, [24, 0, 48, 32]), covered([30, 20]));
    // A stopped worker returns, and no window waits for its first uses.
    rig.stop();
    let waited = window.counters().glyphs.waited;
    window.apply(&draw(&[(2, key(COVERAGE, 2), [10.0, 30.0])], false));
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (glyphs.waited, glyphs.pending),
        (waited, 1),
        "no wait: {glyphs:?}"
    );
    assert_eq!(rig.shared.glyph_atlas_stats().queued, 1, "it stays queued");
    assert!(
        rig.shared.raster_worker().is_some(),
        "a stopped worker's device takes another"
    );
    Some(())
}

#[test]
fn a_stop_ends_a_window_s_wait_and_no_window_waits_after_it() {
    until_uncut(a_stop_ends_once);
}

/// One try of [`a_stop_ends_a_window_s_wait_and_no_window_waits_after_it`]: `None` when a wait was cut short by a stop.
fn a_stop_ends_once() -> Option<()> {
    // The worker is held inside its chunk while the window waits; the
    // stop wakes the window long before its 5 s, and the next first use
    // does not wait for the stopping worker.
    let mut rig = Rig::new(&DeviceOptions::default(), false);
    let mut window = rig.window(WOKEN_WITHIN);
    let shared = Arc::clone(&rig.shared);
    let stop = rig.stop.clone();
    let stopper = std::thread::spawn(move || {
        eventually("the window waits", || shared.glyph_windows_waiting() == 1);
        stop.stop();
    });
    let first = draw(&[(0, key(COVERAGE, 0), [10.0, 20.0])], true);
    let (_, cut) = uncut_apply(&mut window, &first, WOKEN_WITHIN);
    stopper.join().expect("the stop is asked for");
    if cut {
        return None;
    }
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (glyphs.waited, glyphs.timed_out, glyphs.overflow),
        (1, 0, 1),
        "woken by the stop: {glyphs:?}"
    );
    // The worker is still inside its chunk.
    window.apply(&draw(&[(1, key(COVERAGE, 1), [30.0, 20.0])], false));
    assert_eq!(window.counters().glyphs.waited, 1, "no wait");
    rig.stop();
    Some(())
}

#[test]
fn a_waiting_window_is_woken_when_its_last_raster_lands() {
    until_uncut(a_waiting_window_once);
}

/// One try of [`a_waiting_window_is_woken_when_its_last_raster_lands`]: `None` when a wait was cut short by a stop.
fn a_waiting_window_once() -> Option<()> {
    // The worker is held until the window is inside its wait; then both
    // rasters land within it, and the wait ends long before its 5 s.
    let rig = Rig::new(&DeviceOptions::default(), false);
    let mut window = rig.window(WOKEN_WITHIN);
    let gate = Arc::clone(&rig.gate);
    let shared = Arc::clone(&rig.shared);
    let opener = std::thread::spawn(move || {
        eventually("the window waits", || shared.glyph_windows_waiting() == 1);
        gate.set(true);
    });
    let both = draw(
        &[
            (0, key(COVERAGE, 0), [10.0, 20.0]),
            (1, key(COVERAGE, 1), [30.0, 20.0]),
        ],
        true,
    );
    let (applied, cut) = uncut_apply(&mut window, &both, WOKEN_WITHIN);
    opener.join().expect("the gate opens");
    if cut {
        return None;
    }
    assert_eq!(applied.slot_bytes, 32, "both landed in this apply");
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (
            glyphs.waited,
            glyphs.timed_out,
            glyphs.landed,
            glyphs.overflow,
            glyphs.pending
        ),
        (1, 0, 2, 0, 0),
        "{glyphs:?}"
    );
    Some(())
}

#[test]
fn what_the_wait_leaves_lands_one_frame_late_and_wakes_the_window_once() {
    let rig = Rig::new(&DeviceOptions::default(), false);
    let mut window = rig.window(Duration::from_millis(2));
    let woken = Arc::new(AtomicU32::new(0));
    let count = Arc::clone(&woken);
    assert!(window.set_glyph_waker(move || {
        count.fetch_add(1, Ordering::Relaxed);
    }));
    let target = RetainedTarget::new(&rig.shared, 64, 32);
    let glyphs: Vec<_> = (0..3)
        .map(|n| (n, key(COVERAGE, n), [4.0 + 20.0 * n as f32, 20.0]))
        .collect();
    // The worker is held: the wait times out, and every slot overflows.
    let applied = window.apply(&draw(&glyphs, true));
    assert_eq!(applied.slot_bytes, 0);
    window.render(&target);
    let counted = window.counters().glyphs;
    assert_eq!(
        (
            counted.waited,
            counted.timed_out,
            counted.overflow,
            counted.pending
        ),
        (1, 1, 3, 3),
        "{counted:?}"
    );
    assert!(!window.wants_glyph_landing());
    assert!(lit(&target.read_pixels(&rig.shared), 64, [0, 0, 64, 32]).is_empty());
    rig.gate.set(true);
    eventually("the waker is called", || woken.load(Ordering::Relaxed) > 0);
    eventually("every raster is done", || {
        rig.shared.glyph_atlas_stats().resident == 3
    });
    assert!(window.wants_glyph_landing());
    // The landing frame: an empty delta shows all three, whole.
    let applied = window.apply(&FrameDelta::new());
    assert_eq!(applied.slot_bytes, 48);
    assert_eq!(window.render(&target).outcome, Outcome::Full);
    let pixels = target.read_pixels(&rig.shared);
    let mut want: Vec<_> = (0..3).flat_map(|n| covered([4 + 20 * n, 20])).collect();
    want.sort_unstable();
    let mut drawn = lit(&pixels, 64, [0, 0, 64, 32]);
    drawn.sort_unstable();
    assert_eq!(drawn, want);
    let counted = window.counters().glyphs;
    assert_eq!(
        (counted.landed, counted.late_frames, counted.pending),
        (3, [3, 0, 0, 0, 0, 0], 0),
        "{counted:?}"
    );
    assert!(!window.wants_glyph_landing());
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(woken.load(Ordering::Relaxed), 1, "one call a registration");
}

#[test]
fn prewarm_runs_behind_first_uses_and_a_wanted_key_jumps_it() {
    // The worker is held before its first raster, with every key queued:
    // the window's two (a new key, and one prewarm queued last) come
    // first, then prewarm's in its order.
    let rig = Rig::new(&DeviceOptions::default(), false);
    let mut window = rig.window(Duration::ZERO);
    let warm: Vec<GlyphKeyBits> = (0..40).map(|n| key(COVERAGE, 100 + n)).collect();
    // The worker takes the first key prewarm queues and waits at the gate
    // with it; the rest wait in the queues.
    assert_eq!(rig.shared.prewarm_glyphs([warm[0]]), 1);
    eventually("the worker holds the first key", || rig.gate.held() == 1);
    assert_eq!(rig.shared.prewarm_glyphs(warm[1..].iter().copied()), 39);
    assert_eq!(
        rig.shared.prewarm_glyphs(warm.iter().copied()),
        0,
        "a key with an entry is left"
    );
    let first = key(COVERAGE, 7);
    window.apply(&draw(
        &[(0, first, [4.0, 20.0]), (1, warm[39], [24.0, 20.0])],
        true,
    ));
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (glyphs.requested, glyphs.waited, glyphs.pending),
        (2, 0, 2),
        "no wait: {glyphs:?}"
    );
    rig.gate.set(true);
    eventually("every raster is done", || {
        rig.shared.glyph_atlas_stats().resident == 41
    });
    let log = rig.log.lock().unwrap().clone();
    let mut want = vec![warm[0], first, warm[39]];
    want.extend_from_slice(&warm[1..39]);
    assert_eq!(log, want);
    let stats = rig.shared.glyph_atlas_stats();
    assert_eq!(
        (
            stats.prewarmed,
            stats.first_use,
            stats.rastered,
            stats.queued
        ),
        (40, 1, 41, 0),
        "{stats:?}"
    );
}

/// A hostile face cannot hold a legal glyph behind a chunk of its slow
/// rasters (F-783): the worker, held in the first of eight slow first
/// uses it took as one chunk, stops the chunk once it has run its time
/// budget; the first use a frame asked for meanwhile is the next raster,
/// and the slow ones follow in their order, each its own cut chunk. So
/// the legal glyph waits for the raster in progress, not for seven more.
#[test]
fn a_slow_chunk_stops_at_its_budget_and_a_first_use_since_goes_next() {
    assert!(SLOW_RASTER >= kui_render::RASTER_CHUNK_BUDGET * 5);
    let rig = Rig::new(&DeviceOptions::default(), false);
    let mut window = rig.window(Duration::ZERO);
    let slow: Vec<GlyphKeyBits> = (0..8).map(|n| key(SLOW, n)).collect();
    let row: Vec<_> = (0..8u32)
        .map(|n| (n, slow[n as usize], [4.0 + 10.0 * n as f32, 20.0]))
        .collect();
    window.apply(&draw(&row, true));
    eventually("the worker holds the first slow key", || {
        rig.gate.held() == 1
    });
    // Another window asks for a legal glyph meanwhile; its waker notes how
    // many rasters the worker had begun when it was called.
    let mut other = rig.window(Duration::ZERO);
    let woke_at = Arc::new(Mutex::new(Vec::new()));
    let (log, notes) = (Arc::clone(&rig.log), Arc::clone(&woke_at));
    assert!(other.set_glyph_waker(move || {
        notes.lock().unwrap().push(log.lock().unwrap().len());
    }));
    let legal = key(COVERAGE, 50);
    other.apply(&draw(&[(0, legal, [4.0, 40.0])], true));
    rig.gate.set(true);
    eventually("every raster is done", || {
        rig.shared.glyph_atlas_stats().resident == 9
    });
    let log = rig.log.lock().unwrap().clone();
    let mut want = vec![slow[0], legal];
    want.extend_from_slice(&slow[1..]);
    assert_eq!(
        log, want,
        "the legal first use right after the raster in progress"
    );
    assert_eq!(
        *woke_at.lock().unwrap(),
        [2],
        "its window woken once, before the next slow raster began"
    );
    let stats = rig.shared.glyph_atlas_stats();
    // Each slow raster runs past the budget with keys left after it, but
    // the last: seven cuts (eight if the legal raster ran past it too).
    assert!(
        (7..=8).contains(&stats.budget_cuts),
        "every slow raster but the last cut its chunk: {stats:?}"
    );
    assert_eq!((stats.rastered, stats.queued), (9, 0), "{stats:?}");
}

/// Slot 0's glyph drawn white at generation `generation`, and slots 0..
/// assigned `keys` at it; FULL with the root row when `full`.
fn assign(keys: &[GlyphKeyBits], generation: u8, full: bool) -> FrameDelta {
    let mut delta = FrameDelta::new();
    if full {
        delta.flags.insert(DeltaFlags::FULL);
        delta.write_row(common::root_prop(), common::root_row(1.0, 0.0, 0.0));
    }
    let white = Paint::Literal(Color::rgb(255, 255, 255));
    let first = SlotRef::new(0, generation).expect("small index");
    let mut segment = delta.begin_segment(header(0));
    segment
        .push_with_bounds_flagged(
            &[GlyphRec::new([4.0, 20.0], first, white, RowIndex::ZERO)],
            [2.0, 12.0, 12.0, 22.0],
            1.0,
            Run::SLIM,
        )
        .expect("one row");
    segment.finish();
    for (index, &key) in keys.iter().enumerate() {
        let slot = SlotRef::new(index as u32, generation).expect("a glyph slot");
        delta.assign_slot(slot, key).expect("a glyph slot");
    }
    delta
}

#[test]
fn first_uses_no_slot_wants_go_behind_the_wanted_ones_and_no_window_waits_on_them() {
    until_uncut(first_uses_no_slot_wants_once);
}

/// One try of
/// [`first_uses_no_slot_wants_go_behind_the_wanted_ones_and_no_window_waits_on_them`]:
/// `None` when a wait was cut short by a stop.
fn first_uses_no_slot_wants_once() -> Option<()> {
    // The worker is held on a prewarm key while 300 slots are assigned
    // new keys, and then, before the worker reaches them, all one other
    // key: more abandoned first uses than one look under the lock takes.
    // The window waits 1 s: the first apply's wait runs out (its keys are
    // behind the held one), and the second's ends when the wanted key
    // lands, which a loaded machine may delay well past a few
    // milliseconds.
    let rig = Rig::new(&DeviceOptions::default(), false);
    let wait = Duration::from_secs(1);
    let mut window = rig.window(wait);
    let held = key(COVERAGE, 200);
    let gone: Vec<_> = (0..300).map(|n| key(COVERAGE, 300 + n)).collect();
    let wanted = key(COVERAGE, 201);
    assert_eq!(rig.shared.prewarm_glyphs([held]), 1);
    eventually("the worker holds the prewarm key", || rig.gate.held() == 1);
    let (_, cut) = uncut_apply(&mut window, &assign(&gone, 1, true), wait);
    if cut {
        return None;
    }
    let counted = window.counters().glyphs;
    assert_eq!(
        (counted.timed_out, counted.pending),
        (1, 300),
        "{counted:?}"
    );
    // The slots are reassigned; the gate opens once the window waits again.
    let gate = Arc::clone(&rig.gate);
    let shared = Arc::clone(&rig.shared);
    let opener = std::thread::spawn(move || {
        eventually("the window waits", || shared.glyph_windows_waiting() == 1);
        gate.set(true);
    });
    let (_, cut) = uncut_apply(&mut window, &assign(&[wanted; 300], 2, false), wait);
    opener.join().expect("the gate opens");
    if cut {
        return None;
    }
    let counted = window.counters().glyphs;
    assert_eq!(
        (
            counted.waited,
            counted.timed_out,
            counted.landed,
            counted.pending
        ),
        (2, 1, 300, 0),
        "woken by the wanted key, within this apply: {counted:?}"
    );
    eventually("every raster is done", || {
        rig.shared.glyph_atlas_stats().resident == 302
    });
    let log = rig.log.lock().unwrap().clone();
    assert_eq!(log[..2], [held, wanted], "the wanted key first");
    assert_eq!(log[2..], gone, "the abandoned ones last, as prewarm");
    assert_eq!(rig.shared.glyph_atlas_stats().abandoned, 300);
    Some(())
}

#[test]
fn terminal_failures_draw_nothing_and_are_counted_by_reason() {
    let rig = Rig::new(
        &DeviceOptions {
            glyph_heap_bytes: 1024,
            ..DeviceOptions::default()
        },
        true,
    );
    let mut window = rig.window(Duration::from_secs(5));
    let target = RetainedTarget::new(&rig.shared, 160, 64);
    let kinds = [EMPTY, COLOR, UNKNOWN, PANICS, MALFORMED, HUGE];
    let glyphs: Vec<_> = kinds
        .iter()
        .enumerate()
        .map(|(n, &kind)| (n as u32, key(kind, 0), [4.0 + 20.0 * n as f32, 50.0]))
        .collect();
    window.apply(&draw(&glyphs, true));
    window.render(&target);
    let counted = window.counters().glyphs;
    assert_eq!(
        (
            counted.pending,
            counted.landed,
            counted.unplaced,
            counted.timed_out
        ),
        (0, 1, 5, 0),
        "the empty raster lands; the rest leave the wait: {counted:?}"
    );
    let stats = rig.shared.glyph_atlas_stats();
    assert_eq!(
        (
            stats.color_failed,
            stats.unknown_face,
            stats.raster_failed,
            stats.malformed,
            stats.too_large
        ),
        (1, 1, 1, 1, 1),
        "{stats:?}"
    );
    assert_eq!((stats.resident, stats.heap_used), (1, 0), "{stats:?}");
    assert!(lit(&target.read_pixels(&rig.shared), 160, [0, 0, 160, 64]).is_empty());
    // The worker outlived the source's panic.
    let applied = window.apply(&draw(&[(9, key(COVERAGE, 0), [10.0, 20.0])], false));
    assert_eq!(applied.slot_bytes, 16);
    window.render(&target);
    let pixels = target.read_pixels(&rig.shared);
    assert_eq!(lit(&pixels, 160, [0, 0, 160, 64]), covered([10, 20]));
}

#[test]
fn an_rgba_raster_is_padded_by_whole_texels_placed_and_drawn_in_its_own_colour() {
    let rig = Rig::new(&DeviceOptions::default(), true);
    let mut window = rig.window(Duration::from_secs(5));
    let target = RetainedTarget::new(&rig.shared, 64, 32);
    let glyphs = [
        (0, key(COVERAGE, 0), [10.0, 20.0]),
        (1, key(RGBA, 0), [30.0, 20.0]),
        (2, key(RGBA_MALFORMED, 0), [50.0, 20.0]),
    ];
    window.apply(&draw(&glyphs, true));
    window.render(&target);
    let counted = window.counters().glyphs;
    assert_eq!(
        (counted.landed, counted.unplaced, counted.pending),
        (2, 1, 0),
        "{counted:?}"
    );
    // Each raster gained a texel on each side: 6 × 7 coverage bytes (a
    // 48-byte block) and 6 × 7 × 4 RGBA bytes (a 176-byte block).
    let stats = rig.shared.glyph_atlas_stats();
    assert_eq!(
        (
            stats.rasters,
            stats.raster_bytes,
            stats.heap_used,
            stats.malformed
        ),
        (2, 42 + 168, 48 + 176, 1),
        "{stats:?}"
    );
    assert_eq!(
        (stats.color_resident, stats.color_bytes),
        (1, 176),
        "{stats:?}"
    );
    // The colour pipeline draws the RGBA raster exactly over its box (its
    // border texels are clear), in its own orange under a white paint; the
    // plain one draws the coverage raster; the malformed one draws nothing.
    let pixels = target.read_pixels(&rig.shared);
    let mut both = [covered([10, 20]), covered([30, 20])].concat();
    both.sort_by_key(|&(x, y)| (y, x));
    assert_eq!(
        lit(&pixels, 64, [0, 0, 64, 32]),
        both,
        "the coverage and the RGBA raster draw"
    );
    let rgba = common::to_rgba(pixels);
    let at = |x: usize, y: usize| &rgba[(y * 64 + x) * 4..(y * 64 + x) * 4 + 4];
    assert_eq!(at(31, 17), [240, 120, 10, 255], "the raster's own colour");
}

#[test]
fn a_worker_dropped_unstopped_detaches_and_its_stopper_stops_no_later_one() {
    until_uncut(a_worker_dropped_once);
}

/// One try of
/// [`a_worker_dropped_unstopped_detaches_and_its_stopper_stops_no_later_one`]:
/// `None` when a wait was cut short by a stop.
fn a_worker_dropped_once() -> Option<()> {
    let shared = common::device(&DeviceOptions::default());
    let first = shared.raster_worker().expect("the device's first worker");
    assert!(shared.raster_worker().is_none(), "one worker a device");
    let stale = first.stopper();
    let mut window = WindowRenderer::new(
        &shared,
        WindowConfig {
            first_use_wait: WOKEN_WITHIN,
            ..common::small_config()
        },
    );
    // Its thread never runs it, as when the spawn fails: it is dropped
    // while the window waits for it, which ends the wait.
    let probe = Arc::clone(&shared);
    let dropper = std::thread::spawn(move || {
        eventually("the window waits", || probe.glyph_windows_waiting() == 1);
        drop(first);
    });
    let first = draw(&[(0, key(COVERAGE, 0), [10.0, 20.0])], true);
    let (_, cut) = uncut_apply(&mut window, &first, WOKEN_WITHIN);
    dropper.join().expect("the worker is dropped");
    if cut {
        return None;
    }
    let glyphs = window.counters().glyphs;
    assert_eq!(
        (glyphs.waited, glyphs.timed_out, glyphs.pending),
        (1, 0, 1),
        "the drop ended the wait: {glyphs:?}"
    );
    // With no worker no window waits.
    window.apply(&draw(&[(1, key(COVERAGE, 1), [30.0, 20.0])], false));
    assert_eq!(window.counters().glyphs.waited, 1);
    // Another worker attaches, and the first one's stopper leaves it: it
    // rasters the queued keys and a new one within the next apply's wait.
    let second = shared.raster_worker().expect("another worker can attach");
    let stop = second.stopper();
    let gate = Arc::new(Gate::default());
    gate.set(true);
    let source = Fake {
        gate,
        log: Arc::new(Mutex::new(Vec::new())),
    };
    let thread = std::thread::spawn(move || second.run(source));
    stale.stop();
    let third = draw(&[(2, key(COVERAGE, 2), [10.0, 30.0])], false);
    let (applied, cut) = uncut_apply(&mut window, &third, WOKEN_WITHIN);
    stop.stop();
    thread.join().expect("the worker returns");
    if cut {
        return None;
    }
    assert_eq!(applied.slot_bytes, 48, "all three landed in that apply");
    assert_eq!(window.counters().glyphs.pending, 0);
    Some(())
}

#[test]
fn long_fling_past_4mb_never_bricks_glyph_heap_and_visible_text_renders() {
    // Regression test for Batch 23 Should-Fix #3 + F-415 CLOCK eviction:
    // Default 4 MB glyph heap. Phase 1 flings through > 5 MB of rendered
    // transient glyphs (4,500 x 1,168 B blocks > 4 MB), unpinning each page
    // as the next arrives. Phase 2 abandons 1,500 more transient glyphs while
    // the worker is gated. Phase 3 settles on 16 brand-new visible glyphs and
    // asserts every visible glyph lands, places cleanly, and draws exact pixels.
    let mut rig = Rig::new(&DeviceOptions::default(), true);
    assert_eq!(
        rig.shared.glyph_atlas_stats().heap_bytes,
        kui_render::DEFAULT_GLYPH_HEAP_BYTES
    );
    let mut window = rig.window(Duration::from_millis(50));
    let target = RetainedTarget::new(&rig.shared, 192, 48);

    // Phase 1: fling through 4,500 unique 32x32 glyphs (5.25 MB > 4 MB).
    const PAGE: u32 = 250;
    const PAGES: u32 = 18;
    let mut next_id = 1u32;
    for page in 0..PAGES {
        let keys: Vec<_> = (0..PAGE)
            .map(|_| {
                let id = next_id;
                next_id += 1;
                key(FLING_TILE, id)
            })
            .collect();
        let generation = 1 + (page % 255) as u8;
        window.apply(&assign(&keys, generation, page == 0));
        // Wait for this page's rasters to land so they genuinely occupy the
        // 4 MB heap before the next page overwrites and unpins their slots.
        eventually("fling page rasters settle", || {
            let stats = rig.shared.glyph_atlas_stats();
            stats.queued == 0 && stats.rastered >= u64::from((page + 1) * PAGE)
        });
        // Collect landed slots on the window so `gpu_visible` is exercised too.
        window.apply(&FrameDelta::new());
    }

    // Phase 2: rapid abandoned fling while worker is gated (1,500 keys dropped
    // past the abandoned prewarm budget instead of filling idle heap).
    rig.gate.set(false);
    let anchor = key(COVERAGE, 900_000);
    assert_eq!(rig.shared.prewarm_glyphs([anchor]), 1);
    eventually("worker holds anchor", || rig.gate.held() == 1);
    for burst in 0..6u32 {
        let keys: Vec<_> = (0..PAGE)
            .map(|_| {
                let id = next_id;
                next_id += 1;
                key(FLING_TILE, id)
            })
            .collect();
        let generation = 1 + ((PAGES + burst) % 255) as u8;
        window.apply(&assign(&keys, generation, false));
    }

    // Phase 3: fling stops on 16 brand-new visible glyphs (slots 0..16, after
    // SLOTS_RESET so all previous transient slots are cleanly unpinned).
    let visible: Vec<_> = (0..16u32)
        .map(|slot| {
            let x = 4.0 + 11.0 * slot as f32;
            (slot, key(COVERAGE, 950_000 + slot), [x, 28.0])
        })
        .collect();
    let mut final_delta = draw(&visible, true);
    final_delta.flags.insert(DeltaFlags::SLOTS_RESET);
    rig.gate.set(true);
    window.apply(&final_delta);
    eventually("all visible glyphs land", || {
        let stats = rig.shared.glyph_atlas_stats();
        stats.queued == 0 && window.counters().glyphs.pending == 0 || window.wants_glyph_landing()
    });
    // Collect any remaining late landings until pending reaches 0.
    let mut running = Running::new();
    while window.counters().glyphs.pending > 0 {
        assert!(running.poll() < MUST_COME, "visible glyphs timed out");
        if window.wants_glyph_landing() {
            window.apply(&FrameDelta::new());
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    window.render(&target);
    let pixels = target.read_pixels(&rig.shared);
    let mut expected: Vec<_> = (0..16usize)
        .flat_map(|slot| covered([4 + 11 * slot, 28]))
        .collect();
    expected.sort_unstable();
    let mut drawn = lit(&pixels, 192, [0, 0, 192, 48]);
    drawn.sort_unstable();
    assert_eq!(
        drawn, expected,
        "every visible glyph after >4 MB fling draws exact pixels"
    );

    let glyphs = window.counters().glyphs;
    assert_eq!((glyphs.pending, glyphs.unplaced), (0, 0), "{glyphs:?}");
    let stats = rig.shared.glyph_atlas_stats();
    assert_eq!(stats.atlas_full, 0, "4 MB heap must never brick: {stats:?}");
    assert!(
        stats.evicted > 0,
        "CLOCK eviction must have reclaimed transient blocks: {stats:?}"
    );
    assert!(
        stats.abandoned_dropped > 0,
        "abandoned fling budget must have dropped excess idle requests: {stats:?}"
    );
    assert!(
        stats.heap_used <= stats.heap_bytes,
        "heap usage within 4 MB: {stats:?}"
    );
    rig.stop();
}
