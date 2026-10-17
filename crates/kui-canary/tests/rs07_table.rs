//! RS-07 `canary_table_100k`: its three T1 phases on a 20k-row table.
//!
//! The 1140 frames take about 1-3 minutes in a debug build (estimate); the
//! floor check's release T1 run covers the calibrated 100k rows.

use std::sync::Arc;

use kui::component::AnyElement;
use kui::composites::VirtualGridElement;
use kui_canary::census::find_first;
use kui_canary::scene::{CanaryScene, FRAME_DT, FrameClass, SceneConfig};
use kui_canary::scenes::rs07_table_100k::{DRAG_FRAMES, T1_FRAMES, Table100kScene, WHEEL_START};
use kui_canary::weights::ReplicaWeights;
use kui_perf_harness::Scene;
use kui_test::Harness;

const ROWS: u64 = 20_000;

fn leading_row(harness: &mut Harness) -> u64 {
    let root = harness
        .container_mut()
        .reconciler()
        .root()
        .expect("a mounted root");
    let element: &dyn AnyElement =
        find_first::<VirtualGridElement>(root).expect("RS-07 mounts a VirtualGrid");
    element
        .as_any()
        .downcast_ref::<VirtualGridElement>()
        .expect("the grid")
        .position()
        .rows
        .leading()
        .get()
}

#[test]
fn rs07_drags_flings_and_upserts_in_one_t1_run() {
    let weights = ReplicaWeights {
        table_rows: ROWS,
        ..ReplicaWeights::default()
    };
    let scene = Arc::new(Table100kScene::new(SceneConfig::t1(weights)));
    let factory = Arc::clone(&scene);
    let (width, height) = scene.size();
    let mut harness = Harness::builder()
        .size(width, height)
        .scale_factor(scene.scale_factor())
        .build(move || factory.root_blueprint());
    harness.pump_until_idle();
    scene.after_warmup(&mut harness);
    harness.pump_until_idle();
    let grid = scene.pointer_region().expect("the table region");
    let track = scene.drag_track().expect("the scrollbar track");
    assert!(grid.contains_rect(&track), "{track:?} outside {grid:?}");

    let mut after_drag = None;
    for frame in 0..T1_FRAMES {
        if frame == WHEEL_START {
            after_drag = Some(leading_row(&mut harness));
        }
        scene.drive_input(&mut harness, frame);
        scene.tick(frame);
        harness.advance_time(FRAME_DT);
        harness.pump();
    }
    let after_drag = after_drag.expect("the drag ended");
    assert!(
        after_drag > ROWS * 9 / 10,
        "the thumb drag reached row {after_drag} of {ROWS}"
    );
    let at_end = leading_row(&mut harness);
    assert!(
        at_end < after_drag,
        "flings toward row 0 left the table at row {at_end} (after the drag: {after_drag})"
    );

    let readings = scene.readings();
    let table = readings.table.measured().expect("RS-07 measures its table");
    assert_eq!((table.upserts, table.upserts_failed), (80, 0));
    assert_eq!((table.sort_intents, table.sort_intents_rejected), (2, 0));
    let built = table
        .drag_cells_built
        .measured()
        .expect("the drag frames' cell work");
    assert_eq!(built.samples, DRAG_FRAMES);
    let realized = table
        .drag_realized_cells
        .measured()
        .expect("the drag frames' realized cells");
    assert!(realized.max > 0, "{realized:?}");
    assert_eq!(scene.frame_class(0), FrameClass::ThumbDrag);
}
