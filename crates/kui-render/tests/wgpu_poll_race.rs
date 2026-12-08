//! wgpu-core's poll race, with no lock of ours: two threads submit to and
//! poll one device with zero-timeout waits. Published wgpu-core 30.0.2
//! panicked here, on the `QueueEmpty` assert in `Device::maintain`
//! (`device/resource.rs:948`); wgpu-core 31 carries upstream's fix
//! (gfx-rs/wgpu PR 9958), and this test keeps it in place.
//!
//! Ignored by default: it is 200,000 submits and polls on the GPU and takes
//! seconds. Needs the Metal adapter. Run it with
//! `cargo test -p kui-render --test wgpu_poll_race -- --ignored`.

use std::thread;
use std::time::Duration;

const THREADS: usize = 2;
const ITERATIONS: u32 = 100_000;

/// How one thread's polls ended.
#[derive(Default)]
struct Outcomes {
    done: u32,
    timed_out: u32,
}

#[test]
#[ignore = "heavy GPU work, seconds: run with --ignored"]
fn two_threads_zero_timeout_wait_without_a_lock() {
    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
    descriptor.backends = wgpu::Backends::METAL;
    let instance = wgpu::Instance::new(descriptor);
    let adapter =
        pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
            .expect("a Metal adapter");
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .expect("a device");

    let threads: Vec<_> = (0..THREADS)
        .map(|n| {
            let (device, queue) = (device.clone(), queue.clone());
            thread::Builder::new()
                .name(format!("poller {n}"))
                .spawn(move || {
                    let mut outcomes = Outcomes::default();
                    for _ in 0..ITERATIONS {
                        let encoder = device
                            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                        let index = queue
                            .submit([encoder.finish()])
                            .expect("a live device submits");
                        match device.poll(wgpu::PollType::Wait {
                            submission_index: Some(index),
                            timeout: Some(Duration::ZERO),
                        }) {
                            Ok(_) => outcomes.done += 1,
                            Err(wgpu::PollError::Timeout) => outcomes.timed_out += 1,
                            Err(error) => panic!("the poll failed: {error}"),
                        }
                    }
                    outcomes
                })
                .expect("spawn a poller")
        })
        .collect();

    let (mut done, mut timed_out) = (0, 0);
    for thread in threads {
        // A poller's panic (wgpu-core's assert) fails the test with its own message.
        let outcomes = thread
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        done += outcomes.done;
        timed_out += outcomes.timed_out;
    }
    println!("polls: {done} done, {timed_out} timed out");
    assert_eq!(done + timed_out, THREADS as u32 * ITERATIONS);
    // The race needs a wait that timed out; with none, a pass would prove nothing.
    assert!(timed_out > 0, "no zero-timeout wait timed out");
}
