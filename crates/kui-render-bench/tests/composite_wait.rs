//! The timing check's waits for the GPU. The composite row's wait panics on
//! a lost device, whether the device was lost before a frame's submit or
//! after it, so a timing run on a lost device (whose composites wgpu drops
//! without a panic) never reads as an improvement (F-333); each of those
//! tests destroys a device of its own. A scene run's wait rests between its
//! completion checks (F-498). Needs the Metal adapter; never skipped.

use std::sync::Arc;
use std::time::{Duration, Instant};

use kui_render::{DeviceOptions, DeviceShared, UploadRoute};
use kui_render_bench::acceptance::{SceneRun, WAIT_STEP};
use kui_render_bench::scenes::composite::CompositeOnly;
use kui_render_bench::scenes::quads::{GridSize, Phase};

fn device() -> Arc<DeviceShared> {
    DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
}

/// Lost before the submit: wgpu 31 submits nothing (`Queue::submit`
/// returns `None`; wgpu 30 handed back an index past the last one done, and
/// the wait's poll failed on it), and the frame panics at its submit.
#[test]
#[should_panic(expected = "wgpu submits nothing on a lost device")]
fn a_frame_submitted_on_a_lost_device_panics_at_its_submit() {
    let shared = device();
    let mut run = CompositeOnly::new(&shared);
    shared.device().destroy();
    let _ = shared.poll(wgpu::PollType::wait_indefinitely());
    assert!(shared.is_lost(), "destroying the device reports its loss");
    run.frame();
    run.wait();
}

/// Lost after the submit: the poll retires the frame and reports success;
/// the device-lost flag, set by then, panics.
#[test]
#[should_panic(expected = "a composite frame completed on a lost device")]
fn a_frame_whose_device_is_lost_after_its_submit_panics_in_the_wait() {
    let shared = device();
    let mut run = CompositeOnly::new(&shared);
    run.frame();
    shared.device().destroy();
    run.wait();
}

/// A scene run's wait rests between its completion checks, as the
/// composite's does (F-498): a spin keeps a core busy while the GPU
/// finishes, beside the threads the off-thread count reads. Over frames of
/// the 145,000-quad grid, each waited for from its submit, the checks number
/// at most one per 50 µs waited plus the last of each wait; a spin makes one
/// in under a microsecond. The waits must last 5 ms in all to tell the two
/// apart (an M-series GPU's took about 60 ms).
#[test]
fn a_scene_runs_wait_rests_between_its_completion_checks() {
    const FRAMES: u32 = 40;
    let shared = device();
    assert_eq!(
        shared.route(),
        UploadRoute::Mapped,
        "the queue-write route makes no completion check to count"
    );
    let mut run = SceneRun::new(&shared, GridSize::K145, 0);
    let (mut checks, mut waited) = (0u64, Duration::ZERO);
    for _ in 0..FRAMES {
        run.frame(Phase::Tick);
        let before = run.window().counters().upload.polls;
        let start = Instant::now();
        run.wait();
        waited += start.elapsed();
        checks += run.window().counters().upload.polls - before;
    }
    eprintln!("{checks} completion checks in {waited:?} of waits over {FRAMES} frames");
    assert!(
        waited >= Duration::from_millis(5),
        "the waits lasted {waited:?} in all: too short to tell a rest from a spin"
    );
    let rests = u64::try_from(waited.as_micros() / WAIT_STEP.as_micros()).expect("a short wait");
    assert!(
        checks <= u64::from(FRAMES) + rests,
        "{checks} completion checks in {waited:?} of waits over {FRAMES} frames: \
         more than one a rest of {WAIT_STEP:?}"
    );
}
