//! What one `Queue::submit` allocates on the vendored wgpu-core, which
//! change 4 (`vendor/wgpu-core/KUI-PATCH.md`) trims: a one-buffer submit
//! keeps its baked commands inline, and reserves the in-flight list once, for
//! its command buffer and the pending writes' encoder. Needs the Metal
//! adapter; never skipped.
//!
//! The bounds are wgpu-core 31.0.1's with change 4, measured in steady
//! submits (each after the last has completed). Each way of losing change 4
//! breaks one: a heap list of baked commands is one more allocation of
//! 928 bytes a submit; an in-flight list grown by its first push is four
//! slots of 920 bytes, not two; a list reserved for the command buffer alone
//! grows again for the pending writes' encoder; one reserved for an empty
//! submit is an allocation the submit never uses. A wgpu move re-measures
//! them with the patch re-applied.

use std::sync::Arc;

use kui_render::{DeviceOptions, DeviceShared};
use kui_render_bench::counters::{self, Counting, Region, Snapshot};
use kui_render_bench::gpu_wait;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// Unmeasured submits before the measured ones.
const WARMUP: u64 = 8;
/// Measured submits of each shape.
const SUBMITS: u64 = 64;

/// A one-buffer submit with no pending writes: at most this many
/// allocations and bytes (measured: exactly these, every submit). Without
/// change 4: 12 and 3,112 (the heap list), or 11 and 4,024 (four slots).
const ONE_BUFFER: (u64, u64) = (11, 2_184);
/// The same submit after a `write_buffer`, whose pending writes' encoder
/// the submit inserts in front of the command buffer's (measured: exactly
/// these). A list reserved for one slot grows to four for that insert.
const ONE_BUFFER_AFTER_A_WRITE: (u64, u64) = (20, 3_293);
/// A submit of no command buffer and no pending writes (measured: exactly
/// these). A list reserved anyway is one more allocation of 920 bytes.
const EMPTY: (u64, u64) = (3, 80);
/// A two-buffer submit with no pending writes (measured: exactly these):
/// its baked list spills to the heap in one exact allocation, as
/// upstream's does, and its in-flight list is reserved once at three slots.
/// Without the reserve: four slots, 920 bytes more.
const TWO_BUFFERS: (u64, u64) = (15, 5_208);

/// A device of its own, so no other test's resources reach its pools, and
/// a small texture its passes clear.
fn device() -> (Arc<DeviceShared>, wgpu::TextureView, wgpu::Buffer) {
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let texture = shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("submit_alloc target"),
        size: wgpu::Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let buffer = shared.device().create_buffer(&wgpu::BufferDescriptor {
        label: Some("submit_alloc written"),
        size: 256,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::UNIFORM,
        mapped_at_creation: false,
    });
    (shared, view, buffer)
}

/// One command buffer: a pass that clears `view`.
fn commands(shared: &DeviceShared, view: &wgpu::TextureView) -> wgpu::CommandBuffer {
    let mut encoder = shared
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("submit_alloc"),
        });
    drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("submit_alloc clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    }));
    encoder.finish()
}

/// The allocations and bytes of [`SUBMITS`] steady submits that `submit`
/// makes, counted over the submit call alone: `prepare` runs first,
/// uncounted, and each submit's work completes before the next starts.
fn per_submit<T>(
    shared: &DeviceShared,
    mut prepare: impl FnMut() -> T,
    mut submit: impl FnMut(T) -> wgpu::SubmissionIndex,
) -> (u64, u64) {
    let mut counted = Snapshot::default();
    for round in 0..WARMUP + SUBMITS {
        let commands = prepare();
        let before = Snapshot::now();
        let index = submit(commands);
        if round >= WARMUP {
            counted.add(Snapshot::now().since(before));
        }
        gpu_wait::submission(shared, &index, "the submit completes");
    }
    let total = REGIONS
        .iter()
        .fold(counters::Totals::default(), |sum, &region| {
            counters::sum(sum, counted.region(region))
        });
    (total.allocs, total.alloc_bytes)
}

/// Every region, so the count is the submit's whole, whichever region its
/// caller tagged.
const REGIONS: [Region; Region::COUNT] = [Region::None, Region::Own, Region::Wgpu, Region::Measure];

/// Assert that `measured` over [`SUBMITS`] stays within `bound` a submit.
fn assert_within(what: &str, measured: (u64, u64), bound: (u64, u64)) {
    let (allocs, bytes) = measured;
    eprintln!(
        "{what}: {allocs} allocations, {bytes} bytes over {SUBMITS} submits \
         ({} and {} a submit)",
        allocs as f64 / SUBMITS as f64,
        bytes as f64 / SUBMITS as f64,
    );
    assert!(
        allocs <= bound.0 * SUBMITS && bytes <= bound.1 * SUBMITS,
        "{what}: {allocs} allocations and {bytes} bytes over {SUBMITS} submits, \
         above {} and {} a submit: change 4 is lost or wgpu moved",
        bound.0,
        bound.1,
    );
}

/// A one-buffer submit allocates no baked list and reserves the in-flight
/// list once, at two slots.
#[test]
fn a_one_buffer_submit_keeps_its_baked_commands_inline() {
    let (shared, view, _buffer) = device();
    let measured = per_submit(
        &shared,
        || Some(commands(&shared, &view)),
        |commands| {
            shared
                .submit(commands.expect("a command buffer"))
                .expect("a live device submits")
        },
    );
    assert_within("one buffer", measured, ONE_BUFFER);
}

/// After a `write_buffer`, the pending writes' encoder takes the reserved
/// second slot: the in-flight list does not grow again.
#[test]
fn a_one_buffer_submit_after_a_write_grows_no_list() {
    let (shared, view, buffer) = device();
    let measured = per_submit(
        &shared,
        || {
            shared.queue().write_buffer(&buffer, 0, &[7; 16]);
            Some(commands(&shared, &view))
        },
        |commands| {
            shared
                .submit(commands.expect("a command buffer"))
                .expect("a live device submits")
        },
    );
    assert_within(
        "one buffer after a write",
        measured,
        ONE_BUFFER_AFTER_A_WRITE,
    );
}

/// A two-buffer submit's baked list spills to the heap once, and its
/// in-flight list is reserved once.
#[test]
fn a_two_buffer_submit_spills_its_baked_commands_once() {
    let (shared, view, _buffer) = device();
    let measured = per_submit(
        &shared,
        || [commands(&shared, &view), commands(&shared, &view)],
        |commands| {
            shared
                .queue()
                .submit(commands)
                .expect("a live device submits")
        },
    );
    assert_within("two buffers", measured, TWO_BUFFERS);
}

/// A submit of no command buffer reserves nothing.
#[test]
fn an_empty_submit_reserves_no_list() {
    let (shared, _view, _buffer) = device();
    let measured = per_submit(
        &shared,
        || (),
        |()| {
            shared
                .queue()
                .submit(std::iter::empty())
                .expect("a live device submits")
        },
    );
    assert_within("empty", measured, EMPTY);
}
