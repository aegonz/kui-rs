//! The host's workloads (`kui-render-bench ab`'s `host/`).
//!
//! kui-host's window loop (`WindowLoop`) on the stub core, stepped one
//! 120 Hz refresh at a time by kui-host's headless driver
//! ([`HeadlessLoop`]): a manual clock, a fake link and a fake surface, no
//! window and no GPU. The driver gives the loop no display, so the loop
//! stays on the scheduler's slots: both workloads run the unpaced loop,
//! and neither runs the pacer. The paced path is judged in a window, by
//! the frame thread's wakes per second in first light.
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
//!
//! A refresh runs on this thread from the send to the park: in a window
//! the send is the main thread's. One measured interval covers every
//! measured refresh: an idle tick costs about 770 instructions and a
//! pointer frame about 6,380 (release, 2026-11-20, after F-117; an idle
//! tick read 1,199 while it still woke the loop), so the counters' own
//! system calls would be a large share of a per-refresh interval. The
//! driver's clock starts on a whole second, so the counts do not follow
//! when in its second a run started.

use std::time::Duration;

use kui_host::app::headless::HeadlessLoop;

use super::compare::WorkloadRun;
use super::measure::{Mark, Tally};

/// 120 Hz.
const PERIOD: Duration = Duration::from_nanos(8_333_333);
/// Unmeasured refreshes before the measured ones.
const WARMUP: u64 = 600;
/// Measured refreshes.
const FRAMES: u64 = 2_400;

/// The workloads, in report order.
pub const NAMES: [&str; 2] = ["host/idle_tick", "host/pointer_frame"];

/// Run the workload `name` (one of [`NAMES`]).
///
/// # Panics
///
/// For a name not in [`NAMES`].
pub fn run_one(name: &str, advisory: bool) -> WorkloadRun {
    let pointer = match name {
        "host/idle_tick" => false,
        "host/pointer_frame" => true,
        _ => panic!("no host workload is named {name}"),
    };
    let mut headless = HeadlessLoop::new(PERIOD);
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
    let mut tally = Tally::default();
    tally.add(before, after, FRAMES, published);
    tally.into_run(name.to_owned(), advisory)
}
