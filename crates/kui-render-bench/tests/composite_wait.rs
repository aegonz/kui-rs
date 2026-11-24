//! The composite row's wait panics on a lost device, whether the device
//! was lost before a frame's submit or after it, so a timing run on a lost
//! device (whose composites wgpu drops without a panic) never reads as an
//! improvement (F-333). Each test destroys a device of its own. Needs the
//! Metal adapter; never skipped.

use std::sync::Arc;

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::scenes::composite::CompositeOnly;

fn device() -> Arc<DeviceShared> {
    DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"))
}

/// Lost before the submit: wgpu hands back an index past the last one
/// done, and the wait's poll fails on it.
#[test]
#[should_panic(expected = "a composite frame did not complete")]
fn a_frame_submitted_on_a_lost_device_panics_in_the_wait() {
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
