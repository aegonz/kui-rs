//! The key boards' layering (F-764 A1, A2): a press tick (a cut that moves
//! the pressed and the released key's runs to another row) carries the key
//! groups it keeps, keeps all but at most 100 of the board's groups whole
//! a frame, layers at most 200 offsets in any frame on the 1,000- and the
//! 10,000-key board alike, and layers no group whole; a hover tick carries
//! and keeps the key groups too; a frame drawn in its damaged rects builds
//! no draw lists and writes no order bytes, and the store splices a key's
//! changed run count into its painter list without a walk (F-771), and a
//! press patches the last cut in its key's window (F-771 step 4a); and a
//! board's frames allocate nothing past the first lap of the pointer's
//! path (F-813). Needs the Metal adapter; never skipped.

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
        (KeyStep::Hover, 10_000),
    ];
    for (step, count) in boards {
        let mut run = SceneRun::with_grid(&shared, Box::new(KeyScene::new(step, count)), 0);
        // The keys draw what changed, as a window does (F-580).
        run.set_damaged(true);
        let report = run.phase(Phase::Tick, Pacing::BackToBack, FRAMES);
        eprintln!("{}", report.line());
        // Every frame is drawn in its damaged rects, which never read the
        // full lists: they wait for a frame drawn whole (F-771).
        assert_eq!(
            (
                report.lists_built,
                report.order_bytes,
                report.order_mismatches
            ),
            (0, 0, 0),
            "{}",
            report.line()
        );
        // A fade's run starts and ends, and a press's runs moving to
        // another row, splice the painter list: it is never walked
        // (F-771).
        assert_eq!((report.sorts, report.rebuilds), (0, 0), "{}", report.line());
        #[cfg(feature = "metrics")]
        assert!(report.splices > 0, "{}", report.line());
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
            // Every press patches the last cut in the key's window, none
            // cuts the board again (F-771 step 4a).
            assert_eq!(report.cuts_patched, u64::from(FRAMES), "{}", report.line());
        }
    }
}

/// Laps of the path the warm-up test counts.
const LAPS: usize = 6;

/// A key board's frames allocate in their first lap only (F-813): the
/// renderer's own allocations and the untagged ones, each fenced frame
/// after the last completed, as `render_alloc` samples them, are 0 a lap
/// from the second on. Each hover or press re-cuts the layering's groups,
/// and a fade adds a group and later removes it, so the groups after it
/// change places; a group's bounds tree follows the group, not its place,
/// so after a lap every tree has seen its group's largest.
#[test]
fn a_key_board_allocates_nothing_past_its_first_lap() {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let boards = [
        (KeyStep::Hover, 1_000),
        (KeyStep::Hover, 10_000),
        (KeyStep::Press, 1_000),
        (KeyStep::Press, 10_000),
    ];
    let mut failed = Vec::new();
    for (step, count) in boards {
        let mut run = SceneRun::with_grid(&shared, Box::new(KeyScene::new(step, count)), 0);
        run.set_damaged(true);
        let laps: Vec<u64> = (0..LAPS)
            .map(|_| {
                let start = counters::Snapshot::now();
                for _ in 0..PATH {
                    run.wait();
                    run.frame(Phase::Tick);
                }
                let total = counters::Snapshot::now().since(start);
                counters::sum(
                    total.region(counters::Region::None),
                    total.region(counters::Region::Own),
                )
                .allocs
            })
            .collect();
        eprintln!("keys warm-up {step:?} {count}: allocations a lap {laps:?}");
        // The first lap allocates (the trees' first growth), or nothing
        // is counted and the rest proves nothing.
        if laps[0] == 0 || laps[1..].iter().any(|&allocs| allocs > 0) {
            failed.push(format!("{step:?} {count}: allocations a lap {laps:?}"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}
