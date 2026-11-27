//! The quad scenes' acceptance checks: allocations by region, upload bytes,
//! the degraded route and the no-adapter exit. Needs the Metal adapter;
//! never skipped.

use std::sync::{Arc, OnceLock};

use kui_records::{
    DeltaFlags, FrameDelta, Layer, Paint, PropId, QuadRec, RowIndex, RowKind, RowLocal,
    SegmentHeader, SegmentId,
};
use kui_render::{
    DeviceOptions, DeviceShared, RetainedTarget, UploadRoute, WindowConfig, WindowRenderer,
};
use kui_render_bench::acceptance::{Pacing, SceneRun};
use kui_render_bench::counters::{self, Counting};
use kui_render_bench::scenes::quads::{GridSize, Phase, QuadGrid, SCALE, TARGET};
use kui_types::Color;

#[global_allocator]
static ALLOC: Counting = counters::counting();

fn shared() -> Arc<DeviceShared> {
    static SHARED: OnceLock<Arc<DeviceShared>> = OnceLock::new();
    Arc::clone(SHARED.get_or_init(|| {
        DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
    }))
}

#[test]
fn steady_frames_allocate_nothing() {
    let mut run = SceneRun::new(&shared(), GridSize::K1, 0);
    for phase in [Phase::Static, Phase::Tick, Phase::Churn] {
        // Back to back: the staged route and its waits run too. Churn moves
        // blocks between size classes, which allocates nothing either.
        let report = run.phase(phase, Pacing::BackToBack, 5_000);
        eprintln!("{}", report.line());
        assert_eq!(report.own_allocs, 0, "{}", report.line());
        assert_eq!(report.route, "mapped");
        if phase == Phase::Static {
            // Nothing to write: no region of the staging ring, no wait.
            assert_eq!(
                (report.ring_waits, report.upload_waits),
                (0, 0),
                "{}",
                report.line()
            );
        }
        assert_eq!(report.moves > 0, phase == Phase::Churn, "{}", report.line());
    }
}

/// Segments of 1 to 130 quads taking new counts move blocks across many
/// size classes, and allocate nothing either; the peak of the bytes held
/// is read, and it bounds the live bytes.
#[test]
fn mixed_churn_allocates_nothing() {
    let mut run = SceneRun::with_grid(&shared(), Box::new(QuadGrid::mixed(GridSize::K1)), 0);
    let report = run.phase(Phase::ChurnMixed, Pacing::BackToBack, 2_000);
    eprintln!("{}", report.line());
    assert_eq!(report.own_allocs, 0, "{}", report.line());
    assert!(report.moves > 1_000, "{}", report.line());
    assert!(
        report.peak_held_bytes >= report.live_bytes && report.live_bytes > 48 * 1000,
        "{}",
        report.line()
    );
    let store = run.window().counters().store;
    assert_eq!((store.over_budget, store.not_drawn), (0, 0), "{store:?}");
}

/// The churn with a gradient held on one quad of the 145,000 at a time,
/// moved every `HOLD_FRAMES` frames: a patch cuts the slim draw around each
/// new one and its pieces follow the churn's grows on most frames (a frame
/// built again draws the gradient's run as a sub-list of its own until the
/// next move, with a spare slot for its grows); every frame draws three
/// times, one full, the lists build on the frames the plain churn's do,
/// and the frames allocate nothing of their own.
#[test]
fn a_held_gradient_follows_the_churn() {
    const FRAMES: u32 = 300;
    let mut run = SceneRun::new(&shared(), GridSize::K145, 0);
    let before = run.window().counters().encode;
    let mut churn = SceneRun::new(&shared(), GridSize::K145, 0);
    let (mut built, mut churn_built) = (Vec::new(), Vec::new());
    for frame in 0..FRAMES {
        let report = run.frame(Phase::ChurnHeld).report;
        if report.lists_built {
            built.push(frame);
        }
        assert!(
            (report.draws, report.full_draws) == (3, 1),
            "frame {frame}: {report:?}"
        );
        if churn.frame(Phase::Churn).report.lists_built {
            churn_built.push(frame);
        }
    }
    let encode = run.window().counters().encode;
    let follows = encode.piece_follows - before.piece_follows;
    eprintln!("held: {follows} of {FRAMES} frames followed, built at {built:?}");
    assert!(follows > u64::from(FRAMES * 3 / 4), "{follows} followed");
    assert!(built.len() > 1, "built at {built:?}");
    assert_eq!(built, churn_built, "built on the churn's frames");
    let report = run.phase(Phase::ChurnHeld, Pacing::BackToBack, 500);
    assert_eq!(report.own_allocs, 0, "{}", report.line());
}

/// Note each segment `delta` writes: the device pixels its quads cover and
/// its record count, by segment index.
fn note_cover(delta: &FrameDelta, covered: &mut [f64], records: &mut [usize]) {
    for write in delta.segments() {
        let index = write.id.index() as usize;
        let (mut area, mut count) = (0.0, 0);
        for run in delta.runs_of(write) {
            let quads = delta.run_records::<QuadRec>(run).expect("quad runs");
            for quad in quads {
                let [x0, y0, x1, y1] = quad.rect;
                area += f64::from((x1 - x0) * (y1 - y0) * SCALE * SCALE);
            }
            count += quads.len();
        }
        covered[index] = area;
        records[index] = count;
    }
}

/// The mixed churn scene measures the store, not the GPU's fill rate: what
/// a full redraw draws covers the target about once, at the FULL frame and
/// after every churn frame, while each segment keeps its 1 to 130 records
/// (the store's work). Drawn whole, the copies covered it about 62 times,
/// more than the GPU fills in a 120 Hz slot.
#[test]
fn mixed_scene_covers_the_target_about_once() {
    let mut grid = QuadGrid::mixed(GridSize::K1);
    let target = f64::from(TARGET.0) * f64::from(TARGET.1);
    let (mut covered, mut records) = (vec![0.0; grid.len()], vec![0; grid.len()]);
    note_cover(&grid.full(), &mut covered, &mut records);
    let mut delta = FrameDelta::new();
    for frame in 0..=1200 {
        if frame > 0 {
            grid.next(Phase::ChurnMixed, &mut delta);
            note_cover(&delta, &mut covered, &mut records);
        }
        let area: f64 = covered.iter().sum();
        assert!(
            area <= 1.05 * target,
            "frame {frame}: the scene covers {:.1} targets",
            area / target
        );
        let total: usize = records.iter().sum();
        assert!(
            total > 60_000 && records.iter().all(|&count| (1..=130).contains(&count)),
            "frame {frame}: {total} records; the store's work changed"
        );
    }
}

/// The mixed grid draws the flat grid's picture: every copy sits inside
/// its snapped, opaque quad. The comparison sees a change: the flat grid
/// after one tick of recoloured quads differs.
#[test]
fn mixed_grid_draws_the_flat_picture() {
    let shared = shared();
    let picture = |grid: &QuadGrid| {
        let mut window = WindowRenderer::new(&shared, grid.config());
        let target = RetainedTarget::new(&shared, TARGET.0, TARGET.1);
        window.apply(&grid.full());
        window.render_full(&target);
        target.read_pixels(&shared)
    };
    let differing = |a: &[u8], b: &[u8]| {
        assert_eq!(a.len(), b.len());
        a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| p != q).count()
    };
    let flat = QuadGrid::new(GridSize::K1);
    let base = picture(&flat);
    assert_eq!(
        differing(&base, &picture(&QuadGrid::mixed(GridSize::K1))),
        0
    );
    let mut ticked = flat.clone();
    ticked.next(Phase::Tick, &mut FrameDelta::new());
    assert!(differing(&base, &picture(&ticked)) > 0, "a tick recolours");
}

#[test]
fn wgpu_allocs_independent_of_scene_size() {
    // A device of its own: wgpu sizes its pooled usage trackers to the
    // device's resource count, so another test creating resources on a
    // shared device can add a reallocation to a measured frame.
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let reports = |size| {
        let mut run = SceneRun::new(&shared, size, 0);
        [Phase::Static, Phase::Tick].map(|phase| run.phase(phase, Pacing::Fenced, 200))
    };
    let (small, large) = (reports(GridSize::K1), reports(GridSize::K145));
    for (small, large) in small.iter().zip(&large) {
        eprintln!("{}\n{}", small.line(), large.line());
        assert_eq!((small.draws, large.draws), (1, 1), "each scene is one draw");
        assert_eq!((small.instances, large.instances), (1000, 145_000));
        assert_eq!(
            small.wgpu_allocs,
            large.wgpu_allocs,
            "wgpu allocations per frame depend on the scene size:\n{}\n{}",
            small.line(),
            large.line()
        );
        assert!(
            small.wgpu_allocs > 0,
            "the region guard counts wgpu's allocations"
        );
    }
}

#[test]
fn upload_bytes_equal_written_bytes() {
    let mut run = SceneRun::new(&shared(), GridSize::K1, 0);
    let (written, uploaded) = run.setup_bytes;
    assert_eq!(uploaded, written, "the FULL frame");
    for phase in [Phase::Static, Phase::Tick] {
        for pacing in [Pacing::Fenced, Pacing::BackToBack] {
            let report = run.phase(phase, pacing, 300);
            assert_eq!(
                report.uploaded_bytes,
                report.written_bytes,
                "{}",
                report.line()
            );
            assert_eq!(
                report.written_bytes == 0,
                phase == Phase::Static,
                "{}",
                report.line()
            );
        }
    }
}

#[test]
fn a_run_shorter_than_its_block_uploads_only_the_run() {
    let shared = shared();
    let mut window = WindowRenderer::new(
        &shared,
        WindowConfig {
            max_quads: 64,
            max_segments: 16,
            ..WindowConfig::default()
        },
    );
    let target = RetainedTarget::new(&shared, 32, 32);
    let quad = |x: f32| {
        QuadRec::new(
            [x, 0.0, x + 4.0, 4.0],
            Paint::Literal(Color::rgb(1, 2, 3)),
            RowIndex::ZERO,
        )
    };
    let header = SegmentHeader {
        id: SegmentId::new(0, 0).expect("index 0"),
        layer: Layer::Base,
        root_row: RowIndex::ZERO,
        order_key: 0,
        clip_group: 0,
    };
    let mut delta = FrameDelta::new();
    delta.flags.insert(DeltaFlags::FULL);
    let mut segment = delta.begin_segment(header);
    segment.push(&[quad(0.0), quad(8.0), quad(16.0)]);
    segment.finish();
    delta.write_row(
        PropId::new(0, 0).expect("row 0"),
        RowLocal::new(None, RowKind::Affine),
    );
    window.apply(&delta);
    window.render_full(&target);
    while !window.poll_completion() {
        std::thread::yield_now();
    }
    let before = window.counters().upload;
    let mut delta = FrameDelta::new();
    let mut segment = delta.begin_segment(header);
    segment.push(&[quad(24.0)]);
    segment.finish();
    let report = window.apply(&delta);
    let after = window.counters().upload;
    assert!(report.in_place);
    assert_eq!(
        report.record_bytes, 48,
        "one record of the three-record block"
    );
    assert_eq!(
        after.bytes_in_place - before.bytes_in_place,
        48,
        "only the run is uploaded"
    );
}

#[test]
fn noop_backend_reports_degraded_route() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::NOOP;
    descriptor.backend_options.noop = wgpu::NoopBackendOptions {
        enable: true,
        ..wgpu::NoopBackendOptions::default()
    };
    let instance = wgpu::Instance::new(descriptor);
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("the noop adapter");
    let shared =
        DeviceShared::from_adapter(&adapter, &DeviceOptions::default()).expect("a noop device");
    assert_eq!(
        shared.route(),
        UploadRoute::QueueWrite,
        "no Metal, no mapped route"
    );
    let mut run = SceneRun::new(&shared, GridSize::K1, 0);
    for phase in [Phase::Static, Phase::Tick] {
        let report = run.phase(phase, Pacing::Fenced, 100);
        assert!(
            report.line().contains(" route=queue_write "),
            "{}",
            report.line()
        );
        assert_eq!(report.own_allocs, 0, "{}", report.line());
        assert_eq!(
            report.uploaded_bytes,
            report.written_bytes,
            "{}",
            report.line()
        );
    }
}

#[test]
fn no_adapter_fails_loudly() {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_kui-render-bench"))
        .arg("acceptance")
        .env("KUI_RENDER_FORCE_NO_ADAPTER", "1")
        .output()
        .expect("run the bench binary");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("NO GPU ADAPTER"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "no rows: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
