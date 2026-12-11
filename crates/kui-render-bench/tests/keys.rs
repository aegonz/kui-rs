//! The key boards' layering (F-764 A1, A2): a press tick (a cut that moves
//! the pressed and the released key's runs to another row) carries the key
//! groups it keeps, keeps all but at most 100 of the board's groups whole
//! a frame, layers at most 200 offsets in any frame on the 1,000- and the
//! 10,000-key board alike, and layers no group whole; a hover tick carries
//! and keeps the key groups too. Needs the Metal adapter; never skipped.

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::acceptance::{Pacing, SceneRun};
use kui_render_bench::counters::{self, Counting};
use kui_render_bench::scenes::keys::{KeyScene, KeyStep, PATH};
use kui_render_bench::scenes::quads::Phase;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// Two laps of the pointer's path.
const FRAMES: u32 = 2 * PATH as u32;

#[test]
fn a_press_layers_under_200_offsets_a_frame_on_either_board_with_no_fallback() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let boards = [
        (KeyStep::Press, 1_000),
        (KeyStep::Press, 10_000),
        (KeyStep::Hover, 1_000),
    ];
    for (step, count) in boards {
        let mut run = SceneRun::with_grid(&shared, Box::new(KeyScene::new(step, count)), 0);
        // The keys draw what changed, as a window does (F-580).
        run.set_damaged(true);
        let report = run.phase(Phase::Tick, Pacing::BackToBack, FRAMES);
        eprintln!("{}", report.line());
        // F-764 A2's target: at most 100 groups layered a frame, of the
        // board's one a key and a few more (on average over the frames).
        assert!(
            report.entries_carried > 0
                && report.groups_kept >= u64::from(FRAMES) * (count as u64 - 100),
            "{}",
            report.line()
        );
        if step == KeyStep::Press {
            assert!(
                report.max_layer_writes <= 200 && report.layer_fallbacks == 0,
                "{}",
                report.line()
            );
        }
    }
}
