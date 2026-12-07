//! The host's workloads (`kui-render-bench ab`'s `host/`).
//!
//! kui-host's window loop (`WindowLoop`) on the stub core, stepped one
//! 120 Hz refresh at a time by kui-host's headless driver
//! ([`HeadlessLoop`]): a manual clock, a fake link and a fake surface, no
//! window and no GPU. The first two workloads give the loop no display,
//! so it stays on the scheduler's slots and never runs the pacer. The
//! `paced_` two give it an adaptive-rate display (the built-in panel's
//! kind), so the pacer times every frame, and a fake surface whose frames
//! each take 1 ms on the GPU ([`HeadlessLoop::paced`]): each present's call
//! is held to the pacer's instant, and finds the frame before it done.
//! What they cannot see, the frame thread's real sleeps and wakes, is
//! judged in a window, by first light.
//!
//! - `host/idle_tick`: a link tick reaches a loop with nothing to draw. The
//!   loop stopped its link during the warm-up, so this is the stray tick a
//!   stopping link may still send. Since F-117 such a tick wakes nothing:
//!   the wake slot stores and counts it, and a window's frame thread
//!   sleeps through it. The driver still runs one iteration where that
//!   thread would wait; it finds no wake, steps the scheduler, produces
//!   nothing and parks. So the workload times the tick's store, one empty
//!   iteration and the driver's own stepping, not a wake.
//! - `host/pointer_frame`: one pointer move a refresh, each one frame: the
//!   move's send and the tick; the drain and its coalescing; the scheduler;
//!   the stub core's build, the acquire, encode and present on the fake
//!   surface; the frame's stage costs; and the previous frame's presented
//!   reading, joined to its frame and fed to the display depth and the
//!   learned latch reserve.
//! - `host/paced_idle`: `host/idle_tick` on the paced loop. Its pacer has
//!   no frame to time, so it arms nothing, and the tick wakes nothing.
//! - `host/paced_frame`: `host/pointer_frame` on the paced loop. The
//!   move's send wakes the loop (the tick does not); its drain demands a
//!   frame, the pacer decides its start and arms it, and the driver
//!   delivers that deadline before the next vsync, as the link thread
//!   would. Then the frame as above, and the pacer's own work: its present
//!   call at the pacer's instant (the stub's frame takes no time, so it
//!   starts at its call and the hold waits for nothing: no sleep is
//!   priced), the G-time of the frame before it, and the previous frame's
//!   reading, read by the pacer (the floor, the lead, the reserve). The
//!   pacer's startup probes run in the warm-up: each measured move is one
//!   frame.
//! - `host/pointer_frame_deferring` and `host/paced_frame_deferring`: the
//!   two frame rows with the UI thread's held wakes on (F-497,
//!   `kui_types::wake_defer`), as every app with a kui-tokio outbox runs:
//!   each frame's iteration opens a scope and drops it, and the frame's
//!   present call returns into a flush. The stub sends nothing, so nothing
//!   is held: these price the scope itself. The paced stub starts at its
//!   call, so the headless hold, and its check for held wakes, is skipped
//!   whole; a real paced frame pays that check in `PaceWait::until` (one
//!   relaxed load and one thread-local access), which these rows do not
//!   price. The bar, registered before their first run: each at most 1 %
//!   over its plain row in the same run. The plain rows run first, with
//!   the deferral off, and each deferring row switches it off again when
//!   it ends (the switch is process-wide).
//!
//! A refresh runs on this thread from the send to the park: in a window
//! the send is the main thread's. One measured interval covers every
//! measured refresh: an idle tick costs about 760 instructions, a pointer
//! frame about 6,720, a paced idle tick about 760 and a paced frame about
//! 20,030 (release, 2026-11-24; an idle tick read 1,199 while it still
//! woke the loop, before F-117), so the counters' own system calls would
//! be a large share of a per-refresh interval. The driver's clock starts
//! on a whole second, so the counts do not follow when in its second a run
//! started.

use std::time::Duration;

use kui_host::app::headless::HeadlessLoop;
use kui_types::wake_defer;

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// 120 Hz.
const PERIOD: Duration = Duration::from_nanos(8_333_333);
/// Each frame's GPU time on the paced workloads.
const GPU: Duration = Duration::from_millis(1);
/// Unmeasured refreshes before the measured ones.
const WARMUP: u64 = 600;
/// Measured refreshes.
const FRAMES: u64 = 2_400;

/// The workloads, in report order: a slice, as [`super::cells::NAMES`]
/// explains.
pub const NAMES: &[&str] = &[
    "host/idle_tick",
    "host/pointer_frame",
    "host/paced_idle",
    "host/paced_frame",
    "host/pointer_frame_deferring",
    "host/paced_frame_deferring",
];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    let (pointer, paced) = match name {
        "host/idle_tick" => (false, false),
        "host/pointer_frame" | "host/pointer_frame_deferring" => (true, false),
        "host/paced_idle" => (false, true),
        "host/paced_frame" | "host/paced_frame_deferring" => (true, true),
        _ => panic!("no host workload is named {name}"),
    };
    let deferring = name.ends_with("_deferring");
    if deferring {
        wake_defer::enable();
        wake_defer::set_off(false);
    }
    let scopes = wake_defer::counts().scopes;
    let mut headless = if paced {
        HeadlessLoop::paced(PERIOD, GPU)
    } else {
        HeadlessLoop::new(PERIOD)
    };
    let mut x = 0_u16;
    let mut refresh = |headless: &mut HeadlessLoop| {
        headless.next_refresh();
        if pointer {
            x = (x + 1) % 512;
            headless.pointer_move(f32::from(x), 0.0);
        }
        headless.run_refresh()
    };
    for _ in 0..WARMUP {
        refresh(&mut headless);
    }
    let mut published = 0;
    let before = Mark::start();
    for _ in 0..FRAMES {
        published += refresh(&mut headless);
    }
    let after = Mark::end();
    // Outside the measured span, and from the name rather than the
    // tuple: a paced row that ran unpaced would read as a large gain and
    // pass.
    assert_eq!(
        headless.core().last_pace().is_some(),
        name.starts_with("host/paced_"),
        "{name} runs the pacer only when it is named paced"
    );
    // A deferring row that opened no scope would read as no cost and pass;
    // a plain one that opened any would price the deferral twice.
    let opened = wake_defer::counts().scopes - scopes;
    if deferring {
        wake_defer::set_off(true);
        assert!(
            opened >= WARMUP + FRAMES,
            "{name}: {opened} scopes in {} refreshes",
            WARMUP + FRAMES
        );
    } else {
        assert_eq!(opened, 0, "{name} runs with the deferral off");
    }
    let mut tally = Tally::default();
    tally.add(before, after, FRAMES, published);
    tally.into_run(name.to_owned(), advisory)
}
