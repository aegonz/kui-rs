//! The sentinel against a raw-Metal stand-in frame's own GPU end (F-11).
//!
//! A frame drawn through wgpu has no command buffer KUI can read, so these
//! tests draw a stand-in frame by hand into wgpu's own command buffer
//! (`CommandEncoder::as_hal_mut`, which hands the raw Metal buffer out and
//! forbids wgpu-API encoding on that encoder): [`PASSES`] clear passes on a
//! 16 MiB target, about a millisecond and a fifth of GPU time on an M4 Pro.
//! The frame's own `GPUEndTime` is then the reference the sentinel's is
//! checked against, both on the GPU's clock, so CPU load cannot move
//! either: a sentinel is early when it ends before its frame does.
//!
//! Each test has a control that does overlap the frame, which shows that
//! the comparison sees an early end where there is one: an empty sentinel
//! on a second queue, and a copy on the frame's own queue of a buffer the
//! frame does not write. Measured headless on an M4 Pro, 40 frames a
//! run, over three runs:
//!
//! - the ring's empty sentinel ended 57 to 192 µs after its frame (median
//!   69 to 83 µs) and never before it. It runs no GPU work, so its end is
//!   not a GPU time: Metal stamps it when it retires the buffer after the
//!   frame's. Metal does not promise that order;
//! - with the sync word, the copy started 0.5 to 1.2 µs after its frame's
//!   end (two frames of 80 later, by 0.3 and 0.7 ms) and ended a median 7.6
//!   to 8.3 µs after it (at most 21 µs), never before;
//! - the copy of an unrelated buffer ran while the frame did on 39 of 40
//!   frames, ending a median 0.6 ms before it: the sync word's order comes
//!   from the word, not from the queue;
//! - on a second queue, the empty sentinel ended before its frame on 79 of
//!   80 frames, and the sync word's copy on all 80: Metal's hazard tracking
//!   does not order buffers across queues, so the ring commits on wgpu's.
//!
//! The sync word costs the frame thread a blit encoder per frame. On a
//! quiet machine (a headless timing probe, 12,000 frames a ring, release
//! build) the ring's part after the submit took 4.75 µs at the median and
//! 22.2 µs at the 99th percentile with the word, against 0.83 and 3.0 µs
//! for an empty sentinel; a loaded machine read about 22 µs at the
//! median. The tests print both rings' costs; the floor's `gpu-band` step
//! records them.
//!
//! Every reading must be a time: a buffer's `GPUEndTime` reads 0 before
//! its completion reaches the CPU, and a frame that read 0 would make any
//! sentinel look late. [`run`] refuses such a reading; a frame shorter than
//! [`MIN_FRAME_NS`] makes the run one to repeat (see [`ATTEMPTS`]).
//!
//! A control's overlap depends on the machine: beside other GPU work a
//! control has ended before its frame on only 1 or 2 of 40 frames, run
//! after run. A test none of whose runs a control vouched for proves
//! nothing then, so it passes with an `INCONCLUSIVE(kui-host stand_in):`
//! line, or fails with [`CONTROLS_ENV`] set to `strict` (see [`vouched`]).
//! The arm's own assertions fail the test on any run, vouched or not.

use std::io::Write as _;
use std::ptr::NonNull;
use std::time::Instant;

use kui_frame::vsync::macos::host_time::secs_to_host_ns;
use objc2_06::Message;
use objc2_06::rc::{Retained, autoreleasepool};
use objc2_06::runtime::ProtocolObject;
use objc2_foundation_03::NSString;
use objc2_metal_03::{
    MTLBlitCommandEncoder, MTLBuffer, MTLClearColor, MTLCommandBuffer, MTLCommandBufferStatus,
    MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLLibrary, MTLLoadAction, MTLOrigin,
    MTLPixelFormat, MTLPrimitiveType, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    MTLRenderPipelineDescriptor, MTLRenderPipelineState, MTLResourceOptions, MTLScissorRect,
    MTLSize, MTLStoreAction, MTLTexture,
};

use super::{GpuCompletion, GpuEndSource, METAL_DEVICE, PASSES, metal_device, skip_without_metal};
use crate::graphics::gpu_wait::{self, CONTROLS_ENV, strict_controls};

/// Frames per arm.
const FRAMES: usize = 40;

/// Frames on which a control must end before its frame: more than a
/// quarter, as the band test's edges ask (it measured 39 or 40 of 40).
pub(super) const CONTROL_EARLY: usize = FRAMES / 4 + 1;

/// Runs of an arm and its control before a test whose control cannot
/// show an overlap (or whose frame is too short to) is inconclusive. GPU
/// work in another process can take the overlap away for a while; the
/// arm's own assertions hold on every run, kept or not.
const ATTEMPTS: usize = 5;

/// The least median GPU span of the stand-in frame, ns: shorter, and the
/// controls' overlap and the sentinel's order prove little. The frame's
/// span follows the GPU's clock: about 1.2 ms on a quiet M4 Pro, 0.29 ms
/// with other GPU work keeping the clock high.
const MIN_FRAME_NS: u64 = 100_000;

/// The sync draw, as the frame's last pass would make it: a full-screen
/// triangle scissored to one pixel, whose fragment stores this frame's
/// value to the word.
const SYNC_MSL: &str = r"
#include <metal_stdlib>
using namespace metal;

vertex float4 sync_vs(uint id [[vertex_id]]) {
    float2 p = float2(float((id << 1) & 2), float(id & 2));
    return float4(p * 2.0 - 1.0, 0.0, 1.0);
}

fragment float4 sync_fs(device uint *word [[buffer(0)]], constant uint &value [[buffer(1)]]) {
    word[0] = value;
    return float4(0.0, 0.0, 0.0, 1.0);
}
";

pub(super) type Mtl<T> = Retained<ProtocolObject<T>>;

/// What follows each stand-in frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    /// The ring's empty sentinel, on wgpu's queue.
    Empty,
    /// The ring's sentinel with the sync word, on wgpu's queue; the frame's
    /// last pass writes the word.
    SyncWord,
    /// Control: an empty buffer on a second queue.
    EmptyElsewhere,
    /// Control: a copy, on wgpu's queue, of a buffer the frame does not
    /// write.
    UnrelatedCopy,
}

/// One frame's reading, host ns on the GPU's clock.
#[derive(Clone, Copy, Debug)]
struct Reading {
    /// The frame's command buffer: GPU start and end.
    frame: (u64, u64),
    /// The sentinel's (or the control's): GPU start and end.
    sentinel: (u64, u64),
    /// With the sync word: the frame's value and the one the copy carried.
    word: Option<(u32, u32)>,
    /// The frame thread's time to commit the sentinel, ns (the ring's poll
    /// included).
    commit_ns: u64,
}

impl Reading {
    /// How far the sentinel's end trails the frame's, ns; negative: early.
    const fn margin_ns(&self) -> i64 {
        self.sentinel.1 as i64 - self.frame.1 as i64
    }

    const fn early(&self) -> bool {
        self.sentinel.1 < self.frame.1
    }
}

/// The frame's sync draw and the word it writes.
pub(super) struct SyncDraw {
    pipeline: Mtl<dyn MTLRenderPipelineState>,
    pub(super) word: Mtl<dyn MTLBuffer>,
}

impl SyncDraw {
    pub(super) fn new(device: &ProtocolObject<dyn MTLDevice>, word: Mtl<dyn MTLBuffer>) -> Self {
        autoreleasepool(|_| {
            let library = device
                .newLibraryWithSource_options_error(&NSString::from_str(SYNC_MSL), None)
                .unwrap_or_else(|error| panic!("the sync draw compiles: {error:?}"));
            let vertex = library
                .newFunctionWithName(&NSString::from_str("sync_vs"))
                .expect("sync_vs");
            let fragment = library
                .newFunctionWithName(&NSString::from_str("sync_fs"))
                .expect("sync_fs");
            let descriptor = MTLRenderPipelineDescriptor::new();
            descriptor.setVertexFunction(Some(&vertex));
            descriptor.setFragmentFunction(Some(&fragment));
            // SAFETY: index 0 is within Metal's colour attachments.
            unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) }
                .setPixelFormat(MTLPixelFormat::BGRA8Unorm);
            let pipeline = device
                .newRenderPipelineStateWithDescriptor_error(&descriptor)
                .unwrap_or_else(|error| panic!("the sync pipeline builds: {error:?}"));
            Self { pipeline, word }
        })
    }

    fn encode(&self, encoder: &ProtocolObject<dyn MTLRenderCommandEncoder>, value: u32) {
        encoder.setRenderPipelineState(&self.pipeline);
        encoder.setScissorRect(MTLScissorRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        });
        // SAFETY: the word is 4 bytes and outlives the run; `value` is 4
        // bytes, which Metal copies when it encodes; the draw is 3 vertices
        // that the vertex function makes from their ids.
        unsafe {
            encoder.setFragmentBuffer_offset_atIndex(Some(&self.word), 0, 0);
            encoder.setFragmentBytes_length_atIndex(NonNull::from(&value).cast(), 4, 1);
            encoder.drawPrimitives_vertexStart_vertexCount(MTLPrimitiveType::Triangle, 0, 3);
        }
    }
}

/// A zeroed shared 4-byte buffer.
pub(super) fn shared_word(device: &ProtocolObject<dyn MTLDevice>) -> Mtl<dyn MTLBuffer> {
    let buffer = device
        .newBufferWithLength_options(4, MTLResourceOptions::StorageModeShared)
        .expect("a 4-byte buffer");
    write_word(&buffer, 0);
    buffer
}

pub(super) fn write_word(buffer: &ProtocolObject<dyn MTLBuffer>, value: u32) {
    // SAFETY: a shared 4-byte buffer that no GPU work uses now: each frame
    // writes it before its submit, after the last one completed.
    unsafe { buffer.contents().cast::<u32>().write_volatile(value) }
}

/// [`PASSES`] clear passes on `target`; with `sync`, the last one ends
/// with the sync draw.
pub(super) fn encode_frame(
    buffer: &ProtocolObject<dyn MTLCommandBuffer>,
    target: &ProtocolObject<dyn MTLTexture>,
    sync: Option<(&SyncDraw, u32)>,
) {
    autoreleasepool(|_| {
        for pass in 0..PASSES {
            let descriptor = MTLRenderPassDescriptor::new();
            // SAFETY: index 0 is within Metal's colour attachments.
            let attachment = unsafe { descriptor.colorAttachments().objectAtIndexedSubscript(0) };
            attachment.setTexture(Some(target));
            let shade = pass as f64 / PASSES as f64;
            attachment.setClearColor(MTLClearColor {
                red: shade,
                green: shade,
                blue: shade,
                alpha: 1.0,
            });
            attachment.setLoadAction(MTLLoadAction::Clear);
            attachment.setStoreAction(MTLStoreAction::Store);
            let encoder = buffer
                .renderCommandEncoderWithDescriptor(&descriptor)
                .expect("a render encoder");
            if pass == PASSES - 1
                && let Some((draw, value)) = sync
            {
                draw.encode(&encoder, value);
            }
            encoder.endEncoding();
        }
    });
}

/// Commit a 4-byte copy from `from` to `to` on `queue`.
pub(super) fn commit_copy(
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    from: &ProtocolObject<dyn MTLBuffer>,
    to: &ProtocolObject<dyn MTLBuffer>,
) -> Mtl<dyn MTLCommandBuffer> {
    autoreleasepool(|_| {
        let buffer = queue.commandBuffer().expect("a command buffer");
        let blit = buffer.blitCommandEncoder().expect("a blit encoder");
        // SAFETY: both buffers are 4 bytes and outlive the run.
        unsafe {
            blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(from, 0, to, 0, 4)
        };
        blit.endEncoding();
        buffer.commit();
        buffer
    })
}

/// Commit an empty buffer on `queue`.
fn commit_empty(queue: &ProtocolObject<dyn MTLCommandQueue>) -> Mtl<dyn MTLCommandBuffer> {
    autoreleasepool(|_| {
        let buffer = queue.commandBuffer().expect("a command buffer");
        buffer.commit();
        buffer
    })
}

/// A completed buffer's GPU start and end, host ns.
pub(super) fn times(buffer: &ProtocolObject<dyn MTLCommandBuffer>) -> (u64, u64) {
    (
        secs_to_host_ns(buffer.GPUStartTime()),
        secs_to_host_ns(buffer.GPUEndTime()),
    )
}

pub(super) fn wait_completed(buffer: &ProtocolObject<dyn MTLCommandBuffer>) {
    gpu_wait::until("the buffer completes", || {
        let status = buffer.status();
        assert_ne!(
            status,
            MTLCommandBufferStatus::Error,
            "the buffer errored {}",
            gpu_wait::buffer_error(buffer)
        );
        status == MTLCommandBufferStatus::Completed
    });
}

/// The frame's target: 2048 x 2048 Bgra8, 16 MiB.
pub(super) fn target(device: &wgpu::Device) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("gpu_completion_stand_in_target"),
        size: wgpu::Extent3d {
            width: 2048,
            height: 2048,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Bgra8Unorm,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

/// Run [`FRAMES`] stand-in frames, each followed by `arm`'s sentinel and
/// waited on before the next; `None` without a Metal device.
fn run(arm: Arm) -> Option<Vec<Reading>> {
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _gpu = gpu_wait::gpu_section();
    let (device, queue) = match metal_device() {
        Ok(pair) => pair,
        Err(reason) => {
            skip_without_metal(&reason);
            return None;
        }
    };
    // SAFETY: the raw device, queues and texture are only retained and used
    // to make buffers and a pipeline and to encode and commit work; none is
    // destroyed.
    let raw_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
        .map(|hal| hal.raw_device().clone())
        .expect("a Metal device");
    // SAFETY: as above.
    let raw_queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
        .map(|hal| hal.as_raw().retain())
        .expect("a Metal queue");
    let other = raw_device.newCommandQueue().expect("a second queue");
    let texture = target(&device);
    // SAFETY: as above.
    let raw_target = unsafe { texture.as_hal::<wgpu::hal::api::Metal>() }
        .map(|hal| hal.raw_handle().retain())
        .expect("a Metal texture");
    let mut ring = GpuCompletion::new(&queue);
    ring.set_source(GpuEndSource::Sentinel);
    let sync = (arm == Arm::SyncWord).then(|| {
        // The returned wgpu buffer is the one the frame would bind; the
        // stand-in writes the same Metal buffer through its raw draw.
        let _bound = ring
            .sync_word(&device)
            .expect("a Metal device makes a word");
        let word = ring.sync_word_raw().expect("the ring's word").retain();
        SyncDraw::new(&raw_device, word)
    });
    let unrelated = shared_word(&raw_device);
    let unrelated_copy = shared_word(&raw_device);
    let mut readings = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let value = u32::try_from(frame).expect("a few frames") + 1;
        if let Some(draw) = &sync {
            write_word(&draw.word, 0);
        }
        ring.clear_copied_word();
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_completion_stand_in_frame"),
        });
        // SAFETY: the raw encoder only records render passes on the target
        // this run owns, and a draw writing the ring's word; nothing is
        // destroyed, and nothing else encodes on this encoder.
        let frame_buffer = unsafe {
            encoder.as_hal_mut::<wgpu::hal::api::Metal, _, _>(|hal| {
                let buffer = hal
                    .and_then(|hal| hal.raw_command_buffer())
                    .expect("an open Metal encoder")
                    .retain();
                encode_frame(
                    &buffer,
                    &raw_target,
                    sync.as_ref().map(|draw| (draw, value)),
                );
                buffer
            })
        };
        queue.submit(std::iter::once(encoder.finish()));
        let submitted = GpuCompletion::submit_returned();
        let commit_start = Instant::now();
        let control = match arm {
            Arm::Empty | Arm::SyncWord => {
                let _ = ring.after_present(Some(frame as u64), submitted);
                None
            }
            Arm::EmptyElsewhere => Some(commit_empty(&other)),
            Arm::UnrelatedCopy => Some(commit_copy(&raw_queue, &unrelated, &unrelated_copy)),
        };
        let commit_ns = u64::try_from(commit_start.elapsed().as_nanos()).unwrap_or(u64::MAX);
        wait_completed(&frame_buffer);
        let sentinel = if let Some(buffer) = &control {
            wait_completed(buffer);
            times(buffer)
        } else {
            gpu_wait::until("the sentinel completes", || ring.settled());
            ring.assert_no_errors("the sentinel");
            // This frame's poll popped the last frame's sentinel: one left.
            ring.times_in_flight()[0].expect("the ring's sentinel completed")
        };
        readings.push(Reading {
            frame: times(&frame_buffer),
            sentinel,
            word: sync
                .as_ref()
                .map(|_| (value, ring.copied_word().expect("the ring copies its word"))),
            commit_ns,
        });
    }
    gpu_wait::device_idle(&device, "the frames complete");
    assert_times(arm, &readings);
    Some(readings)
}

/// Assert that every reading is a time: each frame started and ended (a
/// non-zero start, an end after it) and each sentinel ended.
fn assert_times(arm: Arm, readings: &[Reading]) {
    for (frame, reading) in readings.iter().enumerate() {
        assert!(
            reading.frame.0 > 0 && reading.frame.1 > reading.frame.0 && reading.sentinel.1 > 0,
            "{arm:?} frame {frame}: a GPU time read 0 or backwards: {reading:?}"
        );
    }
}

/// Why a run cannot show an overlap: its frame's median GPU span is under
/// [`MIN_FRAME_NS`]; `None` when it is long enough.
fn short_frame(arm: Arm, readings: &[Reading]) -> Option<String> {
    let mut spans: Vec<u64> = readings
        .iter()
        .map(|reading| reading.frame.1 - reading.frame.0)
        .collect();
    spans.sort_unstable();
    let median = spans[spans.len() / 2];
    (median < MIN_FRAME_NS).then(|| {
        format!(
            "{arm:?}: the stand-in frame's median GPU span is {median} ns, under {MIN_FRAME_NS}"
        )
    })
}

/// The arm's line, printed for the floor's record: early frames, the
/// margin's spread (µs) and the median commit (µs).
fn summary(arm: Arm, readings: &[Reading]) -> String {
    let mut margins: Vec<i64> = readings.iter().map(Reading::margin_ns).collect();
    margins.sort_unstable();
    let mut commits: Vec<u64> = readings.iter().map(|reading| reading.commit_ns).collect();
    commits.sort_unstable();
    let us = |ns: i64| ns as f64 / 1_000.0;
    format!(
        "{arm:?}: early {}/{}, sentinel end − frame end µs min {:.1} p50 {:.1} max {:.1}, \
         commit p50 {:.1} µs",
        readings.iter().filter(|reading| reading.early()).count(),
        readings.len(),
        us(margins[0]),
        us(margins[margins.len() / 2]),
        us(margins[margins.len() - 1]),
        commits[commits.len() / 2] as f64 / 1_000.0
    )
}

/// Why `control` cannot vouch for its arm: a frame too short, or it ended
/// before its frame on fewer than [`CONTROL_EARLY`] frames; `None` when the
/// comparison can see an overlap.
fn control_shortfall(control: Arm, readings: &[Reading]) -> Option<String> {
    let early = readings.iter().filter(|reading| reading.early()).count();
    short_frame(control, readings).or_else(|| {
        (early < CONTROL_EARLY).then(|| {
            format!(
                "the control {control:?} ended before its frame on only {early} of {} frames \
                 (it must on {CONTROL_EARLY}): nothing overlapped the stand-in frame",
                readings.len()
            )
        })
    })
}

/// Run `attempt` until a run's control vouches for it, at most
/// [`ATTEMPTS`] times, and return what the vouched run kept. Each attempt
/// checks the arm's own assertions (a failed one fails the test, whatever
/// the control showed) and returns `Ok` when its control vouched,
/// `Err(why)` when it could not, or `None` to skip the test (no Metal
/// device). When no run vouched, `None`, and the test passes with one line
/// on the process's stderr, written past the test harness's capture so
/// that every floor step records it, in the form
/// `INCONCLUSIVE(kui-host <tag>): <test>: no run of <n> could vouch: <why>`;
/// with [`CONTROLS_ENV`] set to `strict` the test fails instead.
pub(super) fn vouched<T>(
    tag: &str,
    test: &str,
    mut attempt: impl FnMut() -> Option<Result<T, String>>,
) -> Option<T> {
    let strict = strict_controls();
    let mut reason = String::new();
    for run in 1..=ATTEMPTS {
        match attempt()? {
            Ok(kept) => return Some(kept),
            Err(why) => {
                eprintln!("{tag} ({test}) run {run} of {ATTEMPTS} not kept: {why}");
                reason = why;
            }
        }
    }
    let line = format!("{test}: no run of {ATTEMPTS} could vouch: {reason}");
    assert!(!strict, "{line} ({CONTROLS_ENV}=strict)");
    // Past the capture: libtest captures `eprintln!`, not the handle.
    let _ = writeln!(
        std::io::stderr().lock(),
        "INCONCLUSIVE(kui-host {tag}): {line}"
    );
    None
}

/// Run `arm` and `control` until the control vouches for the arm (see
/// [`vouched`]), checking the arm's own assertions (`check`) on every run,
/// and print the kept pair's lines for the floor's record (`label`).
/// `None` when the test skips or is inconclusive.
fn vouched_pair(
    label: &str,
    test: &str,
    arm: Arm,
    control: Arm,
    check: impl Fn(&[Reading]),
) -> Option<(Vec<Reading>, Vec<Reading>)> {
    vouched("stand_in", test, || {
        let readings = run(arm)?;
        check(&readings);
        let controls = run(control)?;
        let Some(why) =
            short_frame(arm, &readings).or_else(|| control_shortfall(control, &controls))
        else {
            eprintln!(
                "gpu_completion stand-in ({label}): {}",
                summary(arm, &readings)
            );
            eprintln!(
                "gpu_completion stand-in ({label}): {}",
                summary(control, &controls)
            );
            return Some(Ok((readings, controls)));
        };
        Some(Err(format!("{arm:?}: {why}")))
    })
}

/// Headless: the ring's empty sentinel never ends before its frame's own
/// GPU end, while an empty buffer on a second queue does (the
/// control). The empty sentinel runs no GPU work: Metal stamps it when it
/// retires it, after the frame (see the module's measurements). Metal does
/// not promise that order, so this test is the alarm if it changes.
#[test]
fn the_empty_sentinel_ends_after_its_frames_own_gpu_end() {
    let never_early = |empty: &[Reading]| {
        let early: Vec<usize> = (0..empty.len())
            .filter(|&frame| empty[frame].early())
            .collect();
        assert!(
            early.is_empty(),
            "the empty sentinel ended before its frame on frames {early:?}: {:?}",
            early.iter().map(|&frame| empty[frame]).collect::<Vec<_>>()
        );
    };
    let _ = vouched_pair(
        "a",
        "the_empty_sentinel_ends_after_its_frames_own_gpu_end",
        Arm::Empty,
        Arm::EmptyElsewhere,
        never_early,
    );
}

/// Headless: with the sync word, the ring's sentinel copies
/// what the frame's last pass wrote on every frame, and never ends before
/// the frame; a copy on the same queue of a buffer the frame does not write
/// (the control) ends before it. So the order comes from the word: Metal's
/// hazard tracking holds the copy until the pass that writes the word is
/// done. Fails if the ring drops the copy (no word arrives), copies a
/// buffer the frame does not write, or commits on a queue of its own (the
/// copy then ends early: no tracking across queues).
#[test]
fn a_sync_word_sentinel_waits_for_its_frames_last_pass() {
    let copies_and_waits = |synced: &[Reading]| {
        let words: Vec<Option<(u32, u32)>> = synced.iter().map(|reading| reading.word).collect();
        assert!(
            words
                .iter()
                .all(|word| word.is_some_and(|(written, copied)| written == copied)),
            "each sentinel copies its own frame's word (written, copied): {words:?}"
        );
        let early: Vec<usize> = (0..synced.len())
            .filter(|&frame| synced[frame].early())
            .collect();
        assert!(
            early.is_empty(),
            "the sync word's sentinel ended before its frame on frames {early:?}: {:?}",
            early.iter().map(|&frame| synced[frame]).collect::<Vec<_>>()
        );
    };
    let _ = vouched_pair(
        "c",
        "a_sync_word_sentinel_waits_for_its_frames_last_pass",
        Arm::SyncWord,
        Arm::UnrelatedCopy,
        copies_and_waits,
    );
}

/// How long the stand-in frame runs on the GPU with nothing of this
/// process's beside it (F-1029: against the GPU's hang watchdog): its span
/// over [`SPAN_FRAMES`] frames committed one at a time, alone and then
/// followed by a copy of its 16 MiB target (as the wgpu frame's `Copy`
/// shape does), printed. Run alone: `--ignored --exact`.
#[test]
#[ignore = "probe: run alone"]
fn probe_the_stand_in_frame_s_gpu_span() {
    const SPAN_FRAMES: usize = 200;
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _gpu = gpu_wait::gpu_section();
    let (device, queue) = match metal_device() {
        Ok(pair) => pair,
        Err(reason) => {
            skip_without_metal(&reason);
            return;
        }
    };
    // SAFETY: the raw queue and textures are only retained and used to
    // encode and commit work; none is destroyed.
    let raw_queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
        .map(|hal| hal.as_raw().retain())
        .expect("a Metal queue");
    let (from, to) = (target(&device), target(&device));
    let raw = |texture: &wgpu::Texture| {
        // SAFETY: as above.
        unsafe { texture.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| hal.raw_handle().retain())
            .expect("a Metal texture")
    };
    let (raw_from, raw_to) = (raw(&from), raw(&to));
    for copy in [false, true] {
        let mut spans = Vec::with_capacity(SPAN_FRAMES);
        for _ in 0..SPAN_FRAMES {
            let buffer = autoreleasepool(|_| {
                let buffer = raw_queue.commandBuffer().expect("a command buffer");
                encode_frame(&buffer, &raw_from, None);
                if copy {
                    let blit = buffer.blitCommandEncoder().expect("a blit encoder");
                    let origin = MTLOrigin { x: 0, y: 0, z: 0 };
                    let size = MTLSize {
                        width: 2048,
                        height: 2048,
                        depth: 1,
                    };
                    // SAFETY: both textures are 2048 x 2048 Bgra8 with one
                    // slice and level, and outlive the run.
                    unsafe {
                        blit.copyFromTexture_sourceSlice_sourceLevel_sourceOrigin_sourceSize_toTexture_destinationSlice_destinationLevel_destinationOrigin(
                            &raw_from, 0, 0, origin, size, &raw_to, 0, 0, origin,
                        );
                    }
                    blit.endEncoding();
                }
                buffer.commit();
                buffer
            });
            wait_completed(&buffer);
            let (start, end) = times(&buffer);
            spans.push(end.saturating_sub(start));
        }
        spans.sort_unstable();
        let us = |ns: u64| ns as f64 / 1_000.0;
        eprintln!(
            "SPAN(kui-host stand_in): copy={copy} frames={SPAN_FRAMES} GPU span µs min {:.1} \
             p50 {:.1} p99 {:.1} max {:.1}",
            us(spans[0]),
            us(spans[SPAN_FRAMES / 2]),
            us(spans[SPAN_FRAMES * 99 / 100]),
            us(spans[SPAN_FRAMES - 1])
        );
    }
}
