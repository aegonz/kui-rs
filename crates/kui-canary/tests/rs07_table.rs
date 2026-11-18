//! RS-07 `canary_table_100k`: its three T1 phases on a 20k-row table.
//!
//! The 1140 frames take seconds under the workspace's opt-level-1 test
//! profile (1.5 s measured on a quiet host, 9.4 s seen beside other
//! builds); the floor check's release T1 run covers the calibrated 100k rows.

use std::sync::Arc;

use kui::component::AnyElement;
use kui::composites::VirtualGridElement;
use kui_canary::census::find_first;
use kui_canary::fling::{FlingDirection, FlingScript};
use kui_canary::scene::{CanaryScene, FRAME_DT, FramePopulation, SceneConfig};
use kui_canary::scenes::rs07_table_100k::{
    DRAG_FRAMES, ROW_HEIGHT, T1_FRAMES, Table100kScene, UPSERT_START, WHEEL_FLINGS, WHEEL_START,
};
use kui_canary::weights::ReplicaWeights;
use kui_perf_harness::Scene;
use kui_test::Harness;
use kui_test::input::ScrollPhase;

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

/// Rows one T1 fling's deltas add up to, direct phase and tail together.
fn scripted_fling_rows() -> f64 {
    let script = FlingScript::new(FRAME_DT, FlingDirection::EarlierRows);
    let pixels: f64 = (0..script.samples())
        .filter_map(|sample| match script.phase(sample)? {
            ScrollPhase::Direct { dy, .. } => Some(f64::from(dy).abs()),
            ScrollPhase::Momentum { dy, .. } => Some(dy.abs()),
            ScrollPhase::DirectStart | ScrollPhase::DirectEnd => None,
        })
        .sum();
    pixels / ROW_HEIGHT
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
        .legacy_pump()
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
    let mut after_wheel = None;
    for frame in 0..T1_FRAMES {
        if frame == WHEEL_START {
            after_drag = Some(leading_row(&mut harness));
        }
        if frame == UPSERT_START {
            after_wheel = Some(leading_row(&mut harness));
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
    // A fling's direct phase carries under a tenth of its distance, so a
    // tail the container drops (another sequence id, or a start more than
    // 50 ms after the direct end) leaves the wheel phase far short of this.
    let after_wheel = after_wheel.expect("the wheel phase ended");
    let wheel_rows = after_drag.saturating_sub(after_wheel);
    let scripted_rows = WHEEL_FLINGS as f64 * scripted_fling_rows();
    assert!(
        wheel_rows as f64 >= scripted_rows / 2.0,
        "{WHEEL_FLINGS} flings moved {wheel_rows} rows of the {scripted_rows:.0} scripted"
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
    assert_eq!(scene.frame_class(0), FramePopulation::ThumbDrag);
}
