//! The harness on this machine's GPU, through the synthetic scenes.
//!
//! The tests share the GPU, so each takes [`GPU`] first. Without an adapter
//! they fail, unless `KUI_RENDER_NO_GPU_OK=1` says the machine has none.

use std::hint::black_box;
use std::sync::Mutex;

use kui_render_bench::gpu::OpenError;
use kui_render_bench::harness::{self, Mode, OpenCx, RunResult, RunSpec, Scene, TargetSpec};
use kui_render_bench::measure::clock::{ClockLabel, Probe};
use kui_render_bench::measure::pace::Pace;
use kui_render_bench::measure::timing::Placement;
use kui_render_bench::noadapter::{NO_GPU_OK, env_flag};
use kui_render_bench::region::Region;
use kui_render_bench::regions_alloc::{Counting, Snapshot};
use kui_render_bench::report::{self, Targets};
use kui_render_bench::scenes;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

static GPU: Mutex<()> = Mutex::new(());

const SIZE: (u32, u32) = (3024, 1964);
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8UnormSrgb;

fn open(name: &str) -> Option<Box<dyn Scene>> {
    let spec = TargetSpec {
        width: SIZE.0,
        height: SIZE.1,
        format: FORMAT,
    };
    let entry = scenes::find(name).expect("a registered scene");
    match (entry.open)(&OpenCx {
        retained: spec,
        drawable: spec,
    }) {
        Ok(scene) => Some(scene),
        Err(OpenError::NoAdapter(reason)) if env_flag(NO_GPU_OK) => {
            eprintln!("skipped: no adapter ({reason})");
            None
        }
        Err(err) => panic!("{name}: {err:?}"),
    }
}

const fn spec(pace: Pace, mode: Mode, frames: usize, placement: Placement) -> RunSpec {
    RunSpec {
        pace,
        mode,
        frames,
        warmup: 12,
        placement,
    }
}

fn degenerate(run: &RunResult) -> (u64, usize, usize) {
    let rendered = run.recs.iter().filter(|r| r.rendered).count();
    let timed = run
        .recs
        .iter()
        .filter_map(|r| r.gpu)
        .filter(|g| g.frame_ns.is_some())
        .count();
    let bad = run
        .recs
        .iter()
        .filter_map(|r| r.gpu)
        .map(|g| u64::from(g.degenerate))
        .sum();
    (bad, timed, rendered)
}

#[test]
fn resolve_after_completion_is_valid() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/fill") else {
        return;
    };
    for mode in [Mode::Wait, Mode::Free] {
        let run = harness::run(
            scene.as_mut(),
            &spec(Pace::BackToBack, mode, 600, Placement::AfterCompletion),
            None,
        );
        let (bad, timed, rendered) = degenerate(&run);
        assert_eq!((bad, timed, rendered), (0, 600, 600), "{mode:?}");
    }
    // The measured failure: a resolve in the frame's own submission reads a
    // stale end value.
    let run = harness::run(
        scene.as_mut(),
        &spec(Pace::BackToBack, Mode::Wait, 200, Placement::SameSubmit),
        None,
    );
    let (bad, _, rendered) = degenerate(&run);
    assert!(
        bad as usize * 2 > rendered,
        "a same-submit resolve should read stale ends on most frames: {bad} of {rendered}"
    );
}

#[test]
fn pacing_detects_overrun() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut slow) = open("synthetic/overrun") else {
        return;
    };
    let run = harness::run(
        slow.as_mut(),
        &spec(Pace::hz(120.0), Mode::Wait, 30, Placement::AfterCompletion),
        None,
    );
    assert!(
        !run.effective.valid && run.effective.hz < 100.0 && run.effective.missed > 0,
        "{:?}",
        run.effective
    );
    // Positive control: a light scene holds 120 Hz. The machine is shared,
    // so a loaded moment may cost a slot: one valid run of three is the bar.
    let mut light = open("synthetic/clear").expect("opened above");
    let runs: Vec<_> = (0..3)
        .map(|_| {
            harness::run(
                light.as_mut(),
                &spec(Pace::hz(120.0), Mode::Wait, 120, Placement::AfterCompletion),
                None,
            )
            .effective
        })
        .collect();
    assert!(runs.iter().any(|e| e.valid), "{runs:?}");
}

#[test]
fn clock_label_flips_with_load_mode() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/fill") else {
        return;
    };
    let mut probe = Probe::new(scene.device(), scene.queue()).expect("TIMESTAMP_QUERY");
    let targets = Targets {
        format: FORMAT,
        retained: [SIZE.0, SIZE.1],
        drawable: [SIZE.0, SIZE.1],
    };
    let mut reports = Vec::new();
    for pace in [Pace::hz(120.0), Pace::BackToBack] {
        let run = harness::run(
            scene.as_mut(),
            &spec(pace, Mode::Wait, 240, Placement::AfterCompletion),
            Some(&mut probe),
        );
        reports.push(report::summarize("synthetic/fill", &run, targets));
    }
    report::label_clocks(&mut reports);
    let (paced, b2b) = (reports[0].clock.label, reports[1].clock.label);
    eprintln!(
        "clock labels on this machine: paced {paced}, back to back {b2b} ({:?}, {:?})",
        reports[0].clock, reports[1].clock
    );
    // Inconclusive or mixed readings are allowed and reported; an inverted
    // pair is a bug.
    assert_ne!(
        paced,
        ClockLabel::High.as_str(),
        "the paced light phase read high"
    );
    assert_ne!(
        b2b,
        ClockLabel::Low.as_str(),
        "the back-to-back phase read low"
    );
}

#[test]
fn region_split_counts_wgpu_apart() {
    // The counters are process-wide: no other test may run meanwhile.
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let before = Snapshot::take();
    {
        let _own = Region::Own.enter();
        black_box(vec![1_u8; 24]);
        {
            let _wgpu = Region::Wgpu.enter();
            black_box(vec![2_u8; 40]);
        }
        black_box(vec![3_u8; 8]);
    }
    black_box(vec![4_u8; 8]);
    let delta = Snapshot::take().since(&before);
    let own = delta.region(Region::Own);
    let wgpu = delta.region(Region::Wgpu);
    assert_eq!((own.allocs, own.alloc_bytes), (2, 32));
    assert_eq!((wgpu.allocs, wgpu.alloc_bytes), (1, 40));
}

#[test]
fn harness_adds_nothing_to_the_own_region() {
    let _gpu = GPU
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut scene) = open("synthetic/clear") else {
        return;
    };
    for mode in [Mode::Wait, Mode::Free] {
        let run = harness::run(
            scene.as_mut(),
            &spec(Pace::BackToBack, mode, 200, Placement::AfterCompletion),
            None,
        );
        let own: u64 = run.recs.iter().map(|r| r.own.allocs).sum();
        let measure: u64 = run.recs.iter().map(|r| r.measure.allocs).sum();
        let wgpu: u64 = run.recs.iter().map(|r| r.wgpu.allocs).sum();
        assert_eq!(
            own, 0,
            "{mode:?}: the scene and the harness allocate nothing of their own"
        );
        // Positive controls: the counter is live in the other regions.
        assert!(
            measure > 0 && wgpu > 0,
            "{mode:?}: measure {measure}, wgpu {wgpu}"
        );
    }
}
