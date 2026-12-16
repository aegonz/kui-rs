//! Each [`GpuEndSource`] against the stand-in frames' own GPU ends, and the
//! probe that times them (F-249).
//!
//! The raw stand-in frame ([`super::stand_in`]: [`PASSES`] clear passes on
//! a 16 MiB target, encoded by hand into wgpu's own command buffer) gives
//! the truth: that buffer's `GPUEndTime`. The tests here check, headless and
//! on the GPU's clock only, so that CPU load cannot break them:
//!
//! - a pre-encoded sentinel, encoded before its frame's buffer exists and
//!   committed after its submit, still copies the word the frame wrote last
//!   and never ends first, also when held for half a second; a pre-encoded
//!   copy of a buffer the frame does not write runs while the frame does,
//!   and one enqueued when it is encoded copies the word before the frame
//!   writes it (the controls);
//! - a sync-word sentinel whose frame skips the word, or writes another
//!   value, gives no sample;
//! - the frame end that KUI's wgpu-core patch hands over is every buffer the
//!   frame recorded and none other: the raw frame's own buffer; for a frame
//!   drawn through the wgpu API, each pass's and each run of commands
//!   outside a pass, a trailing one after the last pass included (printed:
//!   it can end before the passes), but not a pass's "Pre Pass" buffer nor
//!   the submit's transit or present buffers; the buffers of every command
//!   buffer and every submit since the arm, an empty one adding none; and
//!   nothing, so no sample, for a frame whose submit ran elsewhere, recorded
//!   nothing or did not happen. Its latest end is bounded by a sync-word copy
//!   committed after the submit: never after that copy's end, and, on most
//!   frames, within 20 µs before its start, as close as a raw frame's copy;
//! - no source allocates on KUI's side in a steady frame.
//!
//! What a test needs from the machine to prove anything (a control's
//! overlap: an unrelated copy's, a light command buffer's; copies committed
//! before their frame ended; or a GPU that runs a queued copy right behind a
//! raw frame) is run again until it holds; a test for which it never does
//! passes with an `INCONCLUSIVE(kui-host gpu_end):` line, or fails with
//! `KUI_GPU_CONTROLS` set to `strict` ([`vouched`]).
//!
//! [`probe_gpu_end_arms`] times each source's part of a paced frame (an
//! ignored test, run quiet; see its docs).

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use objc2_06::Message;
use objc2_06::rc::autoreleasepool;
use objc2_06::runtime::ProtocolObject;
use objc2_metal_03::{
    MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandEncoder,
    MTLCommandQueue, MTLDevice, MTLTexture,
};

#[cfg(feature = "wgpu-frame-end")]
use super::super::metal::BufferTimes;
use super::super::metal::LegacySplit;
#[cfg(feature = "wgpu-frame-end")]
use super::PASSES;
use super::stand_in::{
    CONTROL_EARLY, Mtl, SyncDraw, encode_frame, shared_word, target, times, vouched,
    wait_completed, write_word,
};
use super::{GpuCompletion, GpuEndSource, IN_FLIGHT, METAL_DEVICE, metal_device};

/// Frames per arm in the tests.
const FRAMES: usize = 40;

/// Gate 1's frames with the sentinel held half a second each (10 s).
const HELD_FRAMES: usize = 20;

/// One headless run's device, queue, their raw Metal parts, the stand-in's
/// target, the ring and (with a sync word) the raw draw that writes it.
struct Rig {
    device: wgpu::Device,
    queue: wgpu::Queue,
    raw_device: Mtl<dyn MTLDevice>,
    raw_queue: Mtl<dyn MTLCommandQueue>,
    _texture: wgpu::Texture,
    raw_target: Mtl<dyn MTLTexture>,
    ring: GpuCompletion,
    /// The ring's word as wgpu sees it, for a wgpu-API frame to write.
    #[cfg_attr(not(feature = "wgpu-frame-end"), allow(dead_code))]
    word: Option<wgpu::Buffer>,
    /// The raw frame's draw that writes the ring's word.
    draw: Option<SyncDraw>,
    /// The machine's GPU section, for the run's GPU work (F-1029): let go
    /// only while none of the run's work is on the GPU
    /// ([`Self::sleep_without_the_gpu`]). Last, so it ends after the ring
    /// and the device it drops.
    _gpu: Option<kui_test_support::gpu_lock::GpuSection>,
}

impl Rig {
    /// A ring reading `source`, with a sync word when `sync`; `None`
    /// without a Metal device.
    fn new(source: GpuEndSource, sync: bool) -> Option<Self> {
        let gpu = crate::graphics::gpu_wait::gpu_section();
        let (device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                eprintln!("gpu_completion F-249 test skipped: {reason}");
                return None;
            }
        };
        // SAFETY: the raw device, queue and texture are only retained and
        // used to make buffers and a pipeline and to encode and commit
        // work; none is destroyed.
        let raw_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| hal.raw_device().clone())
            .expect("a Metal device");
        // SAFETY: as above.
        let raw_queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| hal.as_raw().retain())
            .expect("a Metal queue");
        let texture = target(&device);
        // SAFETY: as above.
        let raw_target = unsafe { texture.as_hal::<wgpu::hal::api::Metal>() }
            .map(|hal| hal.raw_handle().retain())
            .expect("a Metal texture");
        let mut ring = GpuCompletion::new(&queue);
        let (word, draw) = if sync {
            let word = ring
                .sync_word(&device)
                .expect("a Metal device makes a word");
            let raw = ring.sync_word_raw().expect("the ring's word").retain();
            (Some(word), Some(SyncDraw::new(&raw_device, raw)))
        } else {
            (None, None)
        };
        ring.set_source(source);
        Some(Self {
            device,
            queue,
            raw_device,
            raw_queue,
            _texture: texture,
            raw_target,
            ring,
            word,
            draw,
            _gpu: Some(gpu),
        })
    }

    /// Sleep `idle` without the machine's GPU section, and take it again
    /// (F-1029): a held sentinel's half second is a sleep, with every
    /// buffer of the run settled and the held one not yet enqueued, so
    /// another process's GPU test may run meanwhile. A zero `idle` keeps
    /// the section.
    fn sleep_without_the_gpu(&mut self, idle: Duration) {
        if idle.is_zero() {
            return;
        }
        assert!(
            self.ring.settled(),
            "the run's buffers are settled before the section goes"
        );
        self._gpu = None;
        std::thread::sleep(idle);
        self._gpu = Some(crate::graphics::gpu_wait::gpu_section());
    }

    /// Zero the word and the ring's copy of it, with nothing in flight.
    fn reset_word(&self) {
        if let Some(draw) = &self.draw {
            write_word(&draw.word, 0);
        }
        self.ring.clear_copied_word();
    }

    /// One raw stand-in frame in a wgpu encoder: its command buffer for the
    /// submit, and the raw Metal buffer it encodes into. With a sync word
    /// and `writes`, the last pass writes `value` to it.
    fn frame(&self, value: u32, writes: bool) -> (wgpu::CommandBuffer, Mtl<dyn MTLCommandBuffer>) {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("gpu_end_stand_in_frame"),
            });
        // SAFETY: the raw encoder only records render passes on the target
        // this rig owns, and a draw writing the ring's word; nothing is
        // destroyed, and nothing else encodes on this encoder.
        let buffer = unsafe {
            encoder.as_hal_mut::<wgpu::hal::api::Metal, _, _>(|hal| {
                let buffer = hal
                    .and_then(|hal| hal.raw_command_buffer())
                    .expect("an open Metal encoder")
                    .retain();
                encode_frame(
                    &buffer,
                    &self.raw_target,
                    self.draw
                        .as_ref()
                        .filter(|_| writes)
                        .map(|draw| (draw, value)),
                );
                buffer
            })
        };
        (encoder.finish(), buffer)
    }

    /// Wait until every buffer the ring holds in flight has finished.
    fn settle(&self) {
        crate::graphics::gpu_wait::until("the ring's buffers complete", || self.ring.settled());
        self.ring.assert_no_errors("the ring's buffers");
    }

    /// The newest in-flight buffer's GPU start and end, once settled.
    fn newest_times(&self) -> (u64, u64) {
        self.ring
            .times_in_flight()
            .last()
            .copied()
            .flatten()
            .expect("this frame's end is in flight and completed")
    }

    fn finish(&self) {
        crate::graphics::gpu_wait::device_idle(&self.device, "the frames complete");
    }
}

/// Encode a 4-byte copy from `from` to `to` on `queue`, uncommitted; with
/// `enqueue`, enqueued at once (the control that must fail).
fn encode_copy(
    queue: &ProtocolObject<dyn MTLCommandQueue>,
    from: &ProtocolObject<dyn MTLBuffer>,
    to: &ProtocolObject<dyn MTLBuffer>,
    enqueue: bool,
) -> Mtl<dyn MTLCommandBuffer> {
    autoreleasepool(|_| {
        let buffer = queue.commandBuffer().expect("a command buffer");
        let blit = buffer.blitCommandEncoder().expect("a blit encoder");
        // SAFETY: both buffers are 4 bytes and outlive the run.
        unsafe {
            blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(from, 0, to, 0, 4);
        }
        blit.endEncoding();
        if enqueue {
            buffer.enqueue();
        }
        buffer
    })
}

fn read_word(buffer: &ProtocolObject<dyn MTLBuffer>) -> u32 {
    // SAFETY: a shared 4-byte buffer, read after the GPU work that used it
    // completed.
    unsafe { buffer.contents().cast::<u32>().read_volatile() }
}

/// Gate 1's reading of one pre-encoded frame.
#[derive(Clone, Copy, Debug)]
struct PreEncoded {
    /// The held sentinel's status just before the frame's submit.
    held_before_submit: Option<MTLCommandBufferStatus>,
    /// After the commit (taken from the slot) and after the present-call
    /// half (the next one encoded).
    held_after_commit: Option<MTLCommandBufferStatus>,
    held_after_call: Option<MTLCommandBufferStatus>,
    /// Buffers in flight after the present-call half.
    in_flight_after_call: usize,
    /// The frame's value and the one the sentinel copied.
    word: (u32, u32),
    /// Sentinel end minus frame end, and sentinel start minus frame end, ns.
    margin_ns: i64,
    start_after_ns: i64,
    /// The commit, ns.
    commit_ns: u64,
}

/// [`GpuEndSource::PreEncodedSentinel`] with the sync word over `frames`
/// raw frames, each sentinel held at least `held_for` before its commit.
fn pre_encoded_run(frames: usize, held_for: Duration) -> Option<Vec<PreEncoded>> {
    let mut rig = Rig::new(GpuEndSource::PreEncodedSentinel, true)?;
    let mut readings = Vec::with_capacity(frames);
    for frame in 0..frames {
        let value = u32::try_from(frame).expect("a few frames") + 1;
        // The held sentinel was encoded at the last frame's present call (or
        // when the source was set): before this frame's buffer and before
        // the word is zeroed.
        rig.sleep_without_the_gpu(held_for);
        rig.reset_word();
        let (commands, frame_buffer) = rig.frame(value, true);
        let held_before_submit = rig.ring.held_status();
        rig.queue.submit(std::iter::once(commands));
        let submitted = GpuCompletion::submit_returned();
        let commit_at = Instant::now();
        rig.ring.commit_after_submit(Some(frame as u64), submitted);
        let commit_ns = commit_at.elapsed().as_nanos() as u64;
        let held_after_commit = rig.ring.held_status();
        let _ = rig.ring.after_present_call();
        let held_after_call = rig.ring.held_status();
        let in_flight_after_call = rig.ring.in_flight();
        wait_completed(&frame_buffer);
        rig.settle();
        let truth = times(&frame_buffer);
        let sentinel = rig.newest_times();
        readings.push(PreEncoded {
            held_before_submit,
            held_after_commit,
            held_after_call,
            in_flight_after_call,
            word: (
                value,
                rig.ring.copied_word().expect("the ring copies its word"),
            ),
            margin_ns: sentinel.1 as i64 - truth.1 as i64,
            start_after_ns: sentinel.0 as i64 - truth.1 as i64,
            commit_ns,
        });
    }
    // A ring that enqueued its held sentinel would otherwise block the
    // queue's teardown, and this test would hang instead of failing.
    rig.ring.commit_enqueued_held();
    rig.finish();
    Some(readings)
}

/// Gate 1's controls, each a test-made copy encoded where the held
/// sentinel is (before the frame's buffer exists) and committed after the
/// frame's submit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Control {
    /// A copy of a buffer the frame does not write: it must run while the
    /// frame does.
    UnrelatedCopy,
    /// A copy of the word, enqueued when it is encoded: it then runs before
    /// the frame and must carry the zeroed word.
    EnqueuedEarly,
}

/// Per frame: whether the control ended before the frame, and (the frame's
/// value, the word the control copied).
fn control_run(control: Control) -> Option<Vec<(bool, (u32, u32))>> {
    let rig = Rig::new(GpuEndSource::Sentinel, true)?;
    let unrelated = shared_word(&rig.raw_device);
    let to = shared_word(&rig.raw_device);
    let word = rig.ring.sync_word_raw().expect("the ring's word").retain();
    let (from, enqueue) = match control {
        Control::UnrelatedCopy => (unrelated, false),
        Control::EnqueuedEarly => (word, true),
    };
    let mut next = Some(encode_copy(&rig.raw_queue, &from, &to, enqueue));
    let mut readings = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let value = u32::try_from(frame).expect("a few frames") + 1;
        rig.reset_word();
        write_word(&to, 0);
        let (commands, frame_buffer) = rig.frame(value, true);
        rig.queue.submit(std::iter::once(commands));
        let copy = next.take().expect("built at the last frame's end");
        autoreleasepool(|_| copy.commit());
        wait_completed(&frame_buffer);
        wait_completed(&copy);
        readings.push((
            times(&copy).1 < times(&frame_buffer).1,
            (value, read_word(&to)),
        ));
        // The next frame's, built now; none after the last frame, so that no
        // enqueued buffer is left uncommitted on the queue.
        if frame + 1 < FRAMES {
            next = Some(encode_copy(&rig.raw_queue, &from, &to, enqueue));
        }
    }
    rig.finish();
    Some(readings)
}

/// F-249 Gate 1, headless: a sync-word sentinel encoded before its frame's
/// buffer exists and committed after the frame's submit, never enqueued
/// first, still waits for the frame's write. Metal runs a queue's buffers
/// in the order they are enqueued, which `commit` does, and resolves the
/// word's tracked hazard in that order, whenever a buffer was made. On
/// every frame the held sentinel is `NotEnqueued` up to the submit, the
/// commit takes it from the slot, the present-call half encodes the next
/// one, and the copy carries the frame's own value (the word is zeroed
/// before each frame) and never ends before the frame; so also for a
/// sentinel held half a second, on each of [`HELD_FRAMES`] frames. Two
/// controls show the check can fail: a
/// pre-encoded copy of a buffer the frame does not write ends before the
/// frame, and a pre-encoded copy of the word enqueued when it is encoded
/// copies it before the frame writes it, on every frame. The first
/// control's overlap depends on the machine: the pre-encoded run and the
/// controls are repeated until it shows, and the test is inconclusive
/// when it never does ([`vouched`]); the second's order is the queue's.
#[test]
fn a_pre_encoded_sync_word_sentinel_waits_for_its_frames_last_pass() {
    const HELD_FOR: Duration = Duration::from_millis(500);

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(held) = pre_encoded_run(HELD_FRAMES, HELD_FOR) else {
        return;
    };
    assert_pre_encoded("held 500 ms", &held);
    let _ = vouched(
        "gpu_end",
        "a_pre_encoded_sync_word_sentinel_waits_for_its_frames_last_pass",
        || {
            let pre = pre_encoded_run(FRAMES, Duration::ZERO)?;
            assert_pre_encoded("pre-encoded", &pre);
            let unrelated = control_run(Control::UnrelatedCopy)?;
            let enqueued = control_run(Control::EnqueuedEarly)?;
            let unrelated_early = unrelated.iter().filter(|(early, _)| *early).count();
            eprintln!(
                "gpu_completion F-249 gate 1 controls: unrelated copy early \
                 {unrelated_early}/{FRAMES}; enqueued-early words {:?}",
                enqueued.iter().map(|(_, word)| *word).collect::<Vec<_>>()
            );
            // Queue order, not overlap: this control holds on any machine.
            let right = enqueued
                .iter()
                .filter(|(_, (written, copied))| written == copied)
                .count();
            assert_eq!(
                right, 0,
                "a copy enqueued when it is encoded must run before its frame and copy the \
                 zeroed word, on every frame; {right} of {FRAMES} carried the frame's word"
            );
            Some(if unrelated_early >= CONTROL_EARLY {
                Ok(())
            } else {
                Err(format!(
                    "the pre-encoded unrelated copy ended before its frame on only \
                     {unrelated_early} of {FRAMES} frames (it must on {CONTROL_EARLY}): the \
                     stand-in frame is too short to show an overlap"
                ))
            })
        },
    );
}

/// Gate 1's own assertions on a pre-encoded run (`name`): the held
/// sentinel's statuses, the copied words, and no sentinel ending before
/// its frame; with the run's line for the floor's record.
fn assert_pre_encoded(name: &str, run: &[PreEncoded]) {
    let mut starts: Vec<i64> = run.iter().map(|reading| reading.start_after_ns).collect();
    starts.sort_unstable();
    let mut commits: Vec<u64> = run.iter().map(|reading| reading.commit_ns).collect();
    commits.sort_unstable();
    let wrong_words = run
        .iter()
        .filter(|reading| reading.word.0 != reading.word.1)
        .count();
    eprintln!(
        "gpu_completion F-249 gate 1 {name}: sentinel start − frame end ns min {} p50 {} \
         max {}; commit ns p50 {} p95 {} max {}; wrong words {wrong_words}/{}",
        starts[0],
        starts[starts.len() / 2],
        starts[starts.len() - 1],
        commits[commits.len() / 2],
        commits[(commits.len() * 95).div_ceil(100) - 1],
        commits[commits.len() - 1],
        run.len(),
    );
    for (frame, reading) in run.iter().enumerate() {
        assert_eq!(
            reading.held_before_submit,
            Some(MTLCommandBufferStatus::NotEnqueued),
            "{name} frame {frame}: the held sentinel is never enqueued before the commit"
        );
        assert_eq!(
            reading.held_after_commit, None,
            "{name} frame {frame}: the commit takes the held sentinel"
        );
        assert_eq!(
            reading.held_after_call,
            Some(MTLCommandBufferStatus::NotEnqueued),
            "{name} frame {frame}: the present-call half holds the next one, unenqueued"
        );
        assert_eq!(
            reading.in_flight_after_call, 1,
            "{name} frame {frame}: the last frame's sentinel was read, this frame's is in flight"
        );
    }
    let words: Vec<(u32, u32)> = run.iter().map(|reading| reading.word).collect();
    assert!(
        words.iter().all(|(written, copied)| written == copied),
        "{name}: each sentinel copies its own frame's word (written, copied): {words:?}"
    );
    let early: Vec<usize> = (0..run.len())
        .filter(|&frame| run[frame].margin_ns < 0)
        .collect();
    assert!(
        early.is_empty(),
        "{name}: the sentinel ended before its frame on frames {early:?}: {run:?}"
    );
}

/// F-249 (A7 of the adversarial check), headless: a sync-word sentinel,
/// encoded per frame or pre-encoded, whose frame skips the word or writes
/// another value than its own ([`GpuCompletion::sync_value`]) gives no
/// sample, and is counted: its copy did not wait for the frame, and such a
/// copy ended a median 0.5 ms before its frame when the frame skipped it
/// (the planted break M5). A frame that writes its own value is measured.
#[test]
fn a_sync_word_sentinel_whose_frame_skips_its_value_gives_no_sample() {
    /// What each frame writes, in turn.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Writes {
        Own,
        Nothing,
        Other,
    }
    const TURNS: [Writes; 3] = [Writes::Own, Writes::Nothing, Writes::Other];
    const ROUNDS: usize = 4;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    for source in [GpuEndSource::Sentinel, GpuEndSource::PreEncodedSentinel] {
        let Some(mut rig) = Rig::new(source, true) else {
            return;
        };
        let mut last = None;
        for frame in 0..=TURNS.len() * ROUNDS {
            // One frame more than the turns, writing its own value, so
            // that the last turn is read too.
            let writes = if frame < TURNS.len() * ROUNDS {
                TURNS[frame % TURNS.len()]
            } else {
                Writes::Own
            };
            let own = GpuCompletion::sync_value(frame as u64);
            rig.reset_word();
            let (commands, frame_buffer) = match writes {
                Writes::Own => rig.frame(own, true),
                Writes::Nothing => rig.frame(own, false),
                Writes::Other => rig.frame(own.wrapping_add(7), true),
            };
            rig.ring.before_submit();
            rig.queue.submit(std::iter::once(commands));
            rig.ring
                .commit_after_submit(Some(frame as u64), GpuCompletion::submit_returned());
            let _ = rig.ring.after_present_call();
            // The last frame's entry was read just now.
            let read = rig.ring.newest_tagged().map(|cost| cost.frame_id);
            if let Some((last_frame, last_writes)) = last {
                assert_eq!(
                    read,
                    (last_writes == Writes::Own).then_some(last_frame),
                    "{source:?}: frame {last_frame}, which wrote {last_writes:?}"
                );
            }
            last = Some((frame as u64, writes));
            wait_completed(&frame_buffer);
            rig.settle();
        }
        assert_eq!(
            rig.ring.wrong_words(),
            (2 * ROUNDS) as u64,
            "{source:?}: each frame that skipped its value is counted"
        );
        rig.ring.commit_enqueued_held();
        rig.finish();
    }
}

/// F-249, headless: the frame end KUI's wgpu-core patch hands over is the
/// raw stand-in frame's own command buffer (the same object), and only it,
/// so its end is the frame's by construction (identity, not a measurement:
/// the wgpu-API tests below bound the capture against independent work);
/// and the ring reports it as a fresh cost from the next frame on.
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn the_frame_end_is_the_raw_frames_own_command_buffer() {
    use super::GpuCostSample;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut rig) = Rig::new(GpuEndSource::FrameEnd, false) else {
        return;
    };
    let mut same = Vec::with_capacity(FRAMES);
    let mut margins = Vec::with_capacity(FRAMES);
    let mut costs = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let (commands, frame_buffer) = rig.frame(0, false);
        rig.ring.before_submit();
        rig.queue.submit(std::iter::once(commands));
        rig.ring
            .commit_after_submit(Some(frame as u64), GpuCompletion::submit_returned());
        costs.push(rig.ring.after_present_call());
        same.push(rig.ring.newest_holds(&frame_buffer) && rig.ring.newest_buffers().len() == 1);
        wait_completed(&frame_buffer);
        rig.settle();
        margins.push(rig.newest_times().1 as i64 - times(&frame_buffer).1 as i64);
    }
    rig.finish();
    let other: Vec<usize> = (0..FRAMES).filter(|&frame| !same[frame]).collect();
    assert!(
        other.is_empty(),
        "the ring's end is not the frame's own command buffer alone on frames {other:?}"
    );
    assert!(
        margins.iter().all(|margin| *margin == 0),
        "end − frame end ns: {margins:?}"
    );
    assert_eq!(costs[0], GpuCostSample::Unmeasured);
    assert!(
        costs[1..]
            .iter()
            .all(|cost| matches!(cost, GpuCostSample::Fresh(_))),
        "each later frame reports the last one's cost: {costs:?}"
    );
    assert_eq!(rig.ring.frame_end_misses(), 0, "no frame missed");
}

/// F-841 D6, headless: with kui-host's `metrics` feature, a frame-end
/// frame's cost carries its late start, its own buffer's `GPUStartTime`
/// less the submit's return (0 when the GPU started first), and the ring
/// counts it, over [`super::LATE_START_OVER`] or not; without the feature
/// none is read, so a frame pays no extra `GPUStartTime` read.
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn a_frame_end_cost_carries_its_late_start_with_metrics_only() {
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut rig) = Rig::new(GpuEndSource::FrameEnd, false) else {
        return;
    };
    // Each frame's expected late start, by frame id.
    let mut expected = Vec::with_capacity(FRAMES);
    let mut read = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        let (commands, frame_buffer) = rig.frame(0, false);
        rig.ring.before_submit();
        rig.queue.submit(std::iter::once(commands));
        let submitted = GpuCompletion::submit_returned();
        rig.ring.commit_after_submit(Some(frame as u64), submitted);
        let _ = rig.ring.after_present_call();
        read.extend(rig.ring.done().costs().iter().copied());
        wait_completed(&frame_buffer);
        expected.push(Duration::from_nanos(
            times(&frame_buffer).0.saturating_sub(submitted),
        ));
    }
    rig.finish();
    assert!(
        read.len() >= FRAMES - 1,
        "{} costs read of {FRAMES}",
        read.len()
    );
    let late_starts = rig.ring.late_starts();
    if cfg!(feature = "metrics") {
        let wrong: Vec<_> = read
            .iter()
            .filter(|cost| cost.late_start != Some(expected[cost.frame_id as usize]))
            .map(|cost| {
                (
                    cost.frame_id,
                    cost.late_start,
                    expected[cost.frame_id as usize],
                )
            })
            .collect();
        assert!(
            wrong.is_empty(),
            "(frame, read, its buffer's start - submit): {wrong:?}"
        );
        assert!(
            read.iter()
                .all(|cost| cost.late_start.is_some_and(|late| late <= cost.cost))
        );
        let over = read
            .iter()
            .filter(|cost| {
                cost.late_start
                    .is_some_and(|late| late > super::LATE_START_OVER)
            })
            .count() as u64;
        assert_eq!(
            late_starts,
            super::GpuLateStarts {
                read: read.len() as u64,
                over
            }
        );
    } else {
        assert!(
            read.iter().all(|cost| cost.late_start.is_none()),
            "{read:?}"
        );
        assert_eq!(late_starts, super::GpuLateStarts::default());
    }
}

/// Without the patched wgpu-core (feature `wgpu-frame-end` off), a
/// [`GpuEndSource::FrameEnd`] ring measures nothing: no sentinel, no
/// sample, and each frame counted as a miss.
#[cfg(not(feature = "wgpu-frame-end"))]
#[test]
fn without_the_patch_a_frame_end_ring_measures_nothing() {
    use super::GpuCostSample;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut rig) = Rig::new(GpuEndSource::FrameEnd, false) else {
        return;
    };
    for frame in 0..3 {
        let (commands, frame_buffer) = rig.frame(0, false);
        rig.ring.before_submit();
        rig.queue.submit(std::iter::once(commands));
        rig.ring
            .commit_after_submit(Some(frame), GpuCompletion::submit_returned());
        assert_eq!(rig.ring.in_flight(), 0, "no sentinel");
        assert_eq!(rig.ring.after_present_call(), GpuCostSample::Unmeasured);
        wait_completed(&frame_buffer);
    }
    assert_eq!(rig.ring.frame_end_misses(), 3, "each frame a miss");
    rig.finish();
}

/// What a wgpu-API test frame records after its [`PASSES`] clear passes on
/// a 16 MiB target.
#[cfg(feature = "wgpu-frame-end")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// As a surface frame ends: a copy onto a second texture (the
    /// drawable's stand-in) and right after it, in the same encoder, a
    /// 4-byte copy of the frame's value into the ring's word.
    Copy,
    /// A clear of a small buffer the passes do not touch, after the last
    /// pass: its own buffer, last, independent of the passes.
    TrailingClear,
    /// A debug group around the passes: its push opens a buffer before
    /// them, and its pop an empty one after the last pass.
    TrailingPop,
}

#[cfg(feature = "wgpu-frame-end")]
impl Shape {
    /// The frame encoder's buffers (runs of commands outside a pass).
    const fn loose_buffers(self) -> usize {
        match self {
            Self::Copy | Self::TrailingClear => 1,
            Self::TrailingPop => 2,
        }
    }
}

/// A frame drawn through the wgpu API: [`PASSES`] clear passes, then what
/// its [`Shape`] says.
#[cfg(feature = "wgpu-frame-end")]
struct WgpuFrame {
    heavy: wgpu::Texture,
    heavy_view: wgpu::TextureView,
    drawable: wgpu::Texture,
    value: wgpu::Buffer,
    unrelated: wgpu::Buffer,
}

#[cfg(feature = "wgpu-frame-end")]
impl WgpuFrame {
    /// The frame encoder's label: its buffers outside the passes.
    const LABEL: &str = "gpu_end_wgpu_frame";
    /// Each pass's label.
    const PASS: &str = "gpu_end_pass";
    /// The label wgpu-core gives each pass's transitions buffer, which the
    /// patch does not hand over.
    const PRE_PASS: &str = "(wgpu internal) Pre Pass";

    fn new(device: &wgpu::Device) -> Self {
        let texture = |label, usage| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: 2048,
                    height: 2048,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Bgra8Unorm,
                usage,
                view_formats: &[],
                texture_binding_view_dimension: None,
            })
        };
        let heavy = texture(
            "gpu_end_heavy",
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let heavy_view = heavy.create_view(&wgpu::TextureViewDescriptor::default());
        let drawable = texture("gpu_end_drawable", wgpu::TextureUsages::COPY_DST);
        let small = |label| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: 4,
                usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        Self {
            heavy,
            heavy_view,
            drawable,
            value: small("gpu_end_value"),
            unrelated: small("gpu_end_unrelated"),
        }
    }

    /// The frame in `shape` (writing `word` for [`Shape::Copy`]), and an
    /// empty command buffer submitted after it (as wgpu-core adds its
    /// "(wgpu internal) Finalize" buffer, empty on Metal, after a
    /// drawable's frame).
    fn encode(
        &self,
        device: &wgpu::Device,
        shape: Shape,
        word: &wgpu::Buffer,
    ) -> [wgpu::CommandBuffer; 2] {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some(Self::LABEL),
        });
        if shape == Shape::TrailingPop {
            encoder.push_debug_group("gpu_end_group");
        }
        for pass in 0..PASSES {
            let grey = pass as f64 / PASSES as f64;
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(Self::PASS),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.heavy_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: grey,
                            g: grey,
                            b: grey,
                            a: 1.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            }));
        }
        match shape {
            Shape::Copy => {
                encoder.copy_texture_to_texture(
                    self.heavy.as_image_copy(),
                    self.drawable.as_image_copy(),
                    self.heavy.size(),
                );
                encoder.copy_buffer_to_buffer(&self.value, 0, word, 0, 4);
            }
            Shape::TrailingClear => encoder.clear_buffer(&self.unrelated, 0, None),
            Shape::TrailingPop => encoder.pop_debug_group(),
        }
        let empty = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_end_empty"),
        });
        [encoder.finish(), empty.finish()]
    }
}

/// One wgpu-API frame's reading: the entry's buffers, (host ns) when the
/// sync-word copy committed after the submit was committed, and for
/// [`Shape::Copy`] the control frame run after it ([`control_lead`]).
#[cfg(feature = "wgpu-frame-end")]
struct WgpuReading {
    buffers: Vec<BufferTimes>,
    copy: (u64, u64),
    copy_committed_ns: u64,
    control: Option<i64>,
}

#[cfg(feature = "wgpu-frame-end")]
impl WgpuReading {
    /// The frame end the ring reads: its buffers' latest end.
    fn end(&self) -> u64 {
        self.buffers
            .iter()
            .map(|buffer| buffer.times.expect("settled").1)
            .max()
            .expect("the frame recorded a buffer")
    }

    /// The latest end among the buffers labelled `label`.
    fn end_of(&self, label: &str) -> Option<u64> {
        self.buffers
            .iter()
            .filter(|buffer| buffer.label.as_deref() == Some(label))
            .map(|buffer| buffer.times.expect("settled").1)
            .max()
    }

    /// The last buffer handed over: what a capture of the frame's last
    /// recorded buffer alone would read.
    fn last_end(&self) -> u64 {
        self.buffers
            .last()
            .and_then(|buffer| buffer.times)
            .expect("settled")
            .1
    }

    /// How many buffers carry `label`.
    fn count(&self, label: &str) -> usize {
        self.buffers
            .iter()
            .filter(|buffer| buffer.label.as_deref() == Some(label))
            .count()
    }
}

/// [`FRAMES`] wgpu-API frames in `shape` on a [`GpuEndSource::FrameEnd`]
/// ring, each followed by a sync-word copy committed after the submit (the
/// frame copies its value into the word for [`Shape::Copy`]; the other
/// shapes do not write it, and their copy only marks the time). `None`
/// without a Metal device.
#[cfg(feature = "wgpu-frame-end")]
fn wgpu_frame_run(shape: Shape) -> Option<Vec<WgpuReading>> {
    use kui_frame::vsync::macos::host_time::host_now_ns;

    let mut rig = Rig::new(GpuEndSource::FrameEnd, true)?;
    let frame = WgpuFrame::new(&rig.device);
    let word = rig.word.clone().expect("the ring's word");
    let raw_word = rig.ring.sync_word_raw().expect("the ring's word").retain();
    let to = shared_word(&rig.raw_device);
    let mut readings = Vec::with_capacity(FRAMES);
    for index in 0..FRAMES {
        let value = GpuCompletion::sync_value(index as u64);
        rig.reset_word();
        write_word(&to, 0);
        rig.queue
            .write_buffer(&frame.value, 0, &value.to_le_bytes());
        let commands = frame.encode(&rig.device, shape, &word);
        rig.ring.before_submit();
        rig.queue.submit(commands);
        rig.ring
            .commit_after_submit(Some(index as u64), GpuCompletion::submit_returned());
        let copy = encode_copy(&rig.raw_queue, &raw_word, &to, false);
        autoreleasepool(|_| copy.commit());
        let copy_committed_ns = host_now_ns();
        let _ = rig.ring.after_present_call();
        wait_completed(&copy);
        rig.finish();
        rig.settle();
        if shape == Shape::Copy {
            assert_eq!(
                read_word(&to),
                value,
                "frame {index}: the sync-word copy carries the frame's value"
            );
        }
        let buffers = rig.ring.newest_buffers();
        let control = if shape == Shape::Copy {
            control_lead(&mut rig, (FRAMES + index) as u64, &raw_word, &to)
        } else {
            None
        };
        readings.push(WgpuReading {
            buffers,
            copy: times(&copy),
            copy_committed_ns,
            control,
        });
    }
    assert_eq!(rig.ring.frame_end_misses(), 0, "{shape:?}: no frame missed");
    rig.finish();
    Some(readings)
}

/// The control for a wgpu frame's lower bound: a raw stand-in frame, whose
/// end is its own command buffer's by construction
/// ([`the_frame_end_is_the_raw_frames_own_command_buffer`]), submitted with
/// an empty buffer after it and followed by the same sync-word copy as a
/// wgpu frame. Its last pass writes the word, so the copy waits for it, as
/// a wgpu frame's does (a copy of a word the frame leaves alone runs while
/// the frame does). Its copy's start − that end (signed ns), when the copy
/// was committed before the frame ended: how long the GPU left a copy
/// queued behind a finished frame, which another process's GPU work
/// stretches.
#[cfg(feature = "wgpu-frame-end")]
fn control_lead(
    rig: &mut Rig,
    id: u64,
    from: &ProtocolObject<dyn MTLBuffer>,
    to: &ProtocolObject<dyn MTLBuffer>,
) -> Option<i64> {
    use kui_frame::vsync::macos::host_time::host_now_ns;

    let (commands, frame) = rig.frame(GpuCompletion::sync_value(id), true);
    let empty = rig
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_end_empty"),
        });
    rig.ring.before_submit();
    rig.queue.submit([commands, empty.finish()]);
    rig.ring
        .commit_after_submit(Some(id), GpuCompletion::submit_returned());
    let copy = encode_copy(&rig.raw_queue, from, to, false);
    autoreleasepool(|_| copy.commit());
    let committed_ns = host_now_ns();
    let _ = rig.ring.after_present_call();
    wait_completed(&copy);
    rig.finish();
    rig.settle();
    let end = times(&frame).1;
    (committed_ns < end).then(|| after(times(&copy).0, end))
}

/// Every buffer a [`WgpuFrame`] in `shape` records, and none other: each
/// pass's and the frame encoder's own; not a pass's "Pre Pass" buffer (an
/// empty one is stamped when Metal retires it, often after the frame), the
/// submit's transit buffer, its "(wgpu internal) Finalize" buffer
/// (relabelled "(wgpu internal) Signal" when it comes last), or anything of
/// the empty command buffer submitted after the frame.
#[cfg(feature = "wgpu-frame-end")]
fn assert_every_buffer(shape: Shape, readings: &[WgpuReading]) {
    for (index, reading) in readings.iter().enumerate() {
        let labels: Vec<&str> = reading
            .buffers
            .iter()
            .map(|buffer| buffer.label.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(
            (
                reading.buffers.len(),
                reading.count(WgpuFrame::PASS),
                reading.count(WgpuFrame::PRE_PASS),
                reading.count(WgpuFrame::LABEL),
            ),
            (
                PASSES + shape.loose_buffers(),
                PASSES,
                0,
                shape.loose_buffers()
            ),
            "{shape:?} frame {index}: every buffer the frame recorded and no other: {labels:?}"
        );
    }
}

/// Signed ns, as `later − earlier`.
#[cfg(feature = "wgpu-frame-end")]
fn after(later: u64, earlier: u64) -> i64 {
    later as i64 - earlier as i64
}

/// F-249, headless: for a frame drawn through the wgpu API that ends with
/// a copy (as a surface frame does), the frame end KUI's wgpu-core patch
/// hands over is every buffer the frame recorded ([`assert_every_buffer`]),
/// and its latest end is bounded on both sides by a sync-word copy
/// committed after the submit, which carries the value the frame copied
/// into the word right after its drawable copy (Metal orders the word's
/// write before the copy's read): never after that copy's end, and before
/// its start by at most 20 µs on the frames whose copy was committed before
/// the frame ended. A capture that missed the drawable copy's buffer reads
/// about a millisecond early on every frame, and one that took the present
/// barrier tens of µs late.
///
/// Another process's GPU work also starts a copy late, on every frame under
/// enough of it (2 to 3 ms with eight compute loads), so the lower bound is
/// read against a control run after each frame ([`control_lead`]). A run is
/// kept when its control started all but an eighth of its copies within
/// 20 µs (a GPU that ran a queued copy right behind its frame), and the
/// wgpu frames' late copies are no more than the control's plus an eighth.
/// On such a run, half the frames' copies late is the early end's signature
/// and fails the test. The lower bound needs half the copies, the frames'
/// and the control's, committed before their frame ended; a machine on
/// which no run is kept leaves it inconclusive ([`vouched`]).
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn the_frame_end_is_every_buffer_a_wgpu_frame_recorded() {
    const LEAD_NS: i64 = 20_000;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _ = vouched(
        "gpu_end",
        "the_frame_end_is_every_buffer_a_wgpu_frame_recorded",
        || {
            let readings = wgpu_frame_run(Shape::Copy)?;
            assert_every_buffer(Shape::Copy, &readings);
            let past_copy: Vec<i64> = readings
                .iter()
                .map(|reading| after(reading.end(), reading.copy.1))
                .collect();
            let lead: Vec<i64> = readings
                .iter()
                .filter(|reading| reading.copy_committed_ns < reading.end())
                .map(|reading| after(reading.copy.0, reading.end()))
                .collect();
            let past_loose: Vec<i64> = readings
                .iter()
                .map(|reading| {
                    after(
                        reading.end(),
                        reading
                            .end_of(WgpuFrame::LABEL)
                            .expect("the copies' buffer"),
                    )
                })
                .collect();
            let control: Vec<i64> = readings
                .iter()
                .filter_map(|reading| reading.control)
                .collect();
            eprintln!(
                "gpu_completion F-249 wgpu frame: frame end − copy end ns {past_copy:?}; copy \
                 start − frame end ns (copy committed before the frame ended) {lead:?}; frame \
                 end − the copies' buffer end ns {past_loose:?}; control copy start − raw frame \
                 end ns {control:?}"
            );
            let late: Vec<usize> = (0..FRAMES).filter(|&index| past_copy[index] > 0).collect();
            assert!(
                late.is_empty(),
                "the frame end came after the dependent copy's end on frames {late:?}: \
                 {past_copy:?}"
            );
            if lead.len().min(control.len()) < FRAMES / 2 {
                return Some(Err(format!(
                    "only {} of {FRAMES} copies and {} of the control's were committed before \
                     their frame ended (it must be half): too few to bound the frame end from \
                     below",
                    lead.len(),
                    control.len()
                )));
            }
            let far = lead.iter().filter(|&&lead| lead > LEAD_NS).count();
            let control_far = control.iter().filter(|&&lead| lead > LEAD_NS).count();
            if control_far > control.len() / 8 {
                return Some(Err(format!(
                    "the control's copy started more than {LEAD_NS} ns after its frame on \
                     {control_far} of {}: other GPU work ran between them",
                    control.len()
                )));
            }
            assert!(
                far * 2 < lead.len(),
                "the dependent copy started more than {LEAD_NS} ns after the frame end on {far} \
                 of {} frames, the control's on {control_far} of {}: the frame end reads \
                 early: {lead:?}",
                lead.len(),
                control.len()
            );
            if far > control_far + lead.len() / 8 {
                return Some(Err(format!(
                    "the dependent copy started more than {LEAD_NS} ns after the frame end on \
                     {far} of {} frames, the control's on {control_far} of {}: more than the \
                     control's spread, short of the early end's signature",
                    lead.len(),
                    control.len()
                )));
            }
            Some(Ok(()))
        },
    );
}

/// F-249 (attack A1 of the adversarial check), headless: a command outside
/// a pass after the frame's last pass gets its own buffer, last. The frame
/// end still holds every buffer the frame recorded ([`assert_every_buffer`]),
/// so it is never before the passes' end, even when the trailing buffer
/// ends first: a clear of an unrelated buffer (real, independent work) did
/// on 39 of 40 frames in one run and on 10 in another, as the GPU happened
/// to overlap it (printed, not asserted: the hazard's control is
/// [`the_frame_end_covers_every_command_buffer_and_submit`]'s). The empty
/// buffer a debug group's pop opens is stamped when Metal retires it, tens
/// of µs after the passes (printed).
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn the_frame_end_covers_a_command_after_the_last_pass() {
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (Some(clear), Some(pop)) = (
        wgpu_frame_run(Shape::TrailingClear),
        wgpu_frame_run(Shape::TrailingPop),
    ) else {
        return;
    };
    for (shape, readings) in [(Shape::TrailingClear, &clear), (Shape::TrailingPop, &pop)] {
        assert_every_buffer(shape, readings);
        let last: Vec<i64> = readings
            .iter()
            .map(|reading| {
                after(
                    reading.last_end(),
                    reading.end_of(WgpuFrame::PASS).expect("the passes"),
                )
            })
            .collect();
        let early = last.iter().filter(|&&last| last < 0).count();
        eprintln!(
            "gpu_completion F-249 {shape:?}: the last buffer ended before the passes on {early} \
             of {FRAMES} frames; last buffer end − passes' end ns {last:?}; frame end − passes' \
             end ns {:?}",
            readings
                .iter()
                .map(|reading| after(
                    reading.end(),
                    reading.end_of(WgpuFrame::PASS).expect("the passes")
                ))
                .collect::<Vec<_>>()
        );
    }
}

/// How a [`the_frame_end_covers_every_command_buffer_and_submit`] frame
/// submits the raw heavy frame and the light one.
#[cfg(feature = "wgpu-frame-end")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Submits {
    /// One submit of both command buffers, the heavy one first.
    Together,
    /// Two submits after one arm, the heavy one first.
    Apart,
    /// The heavy one, then a submit of an empty command buffer.
    ThenEmpty,
}

/// F-249 (A3, and C3's untested rules), headless: the frame end holds the
/// buffers of every command buffer of a submit, and of every submit on the
/// thread since the arm, so a heavy raw frame submitted before a light,
/// independent wgpu-API command buffer (one clear) is in it, in one submit
/// or two; and a later submit that records nothing adds nothing and clears
/// nothing. The light buffer ends before the heavy one on at least
/// [`CONTROL_EARLY`] frames: a capture of the newest command buffer alone
/// would read early (the control). That overlap depends on the machine: the
/// frames are run again until each submit shape has shown it, and the test
/// is inconclusive when one never does ([`vouched`]).
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn the_frame_end_covers_every_command_buffer_and_submit() {
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // Whether a run has shown the hazard, for Together and for Apart.
    let mut shown = [false; 2];
    let _ = vouched(
        "gpu_end",
        "the_frame_end_covers_every_command_buffer_and_submit",
        || {
            let light_early = every_submit_run()?;
            let mut short = Vec::new();
            for (submits, shown) in [Submits::Together, Submits::Apart]
                .into_iter()
                .zip(&mut shown)
            {
                let early = light_early
                    .iter()
                    .filter(|(each, early)| *each == submits && *early)
                    .count();
                eprintln!("gpu_completion F-249 {submits:?}: light buffer early {early}/{FRAMES}");
                *shown |= early >= CONTROL_EARLY;
                if !*shown {
                    short.push(format!(
                        "{submits:?}: the light command buffer ended before the heavy one on \
                         only {early} of {FRAMES} frames (it must on {CONTROL_EARLY})"
                    ));
                }
            }
            Some(if short.is_empty() {
                Ok(())
            } else {
                Err(format!(
                    "{}: the frame does not show the hazard",
                    short.join("; ")
                ))
            })
        },
    );
}

/// One run of [`the_frame_end_covers_every_command_buffer_and_submit`]'s
/// frames, checking each one's frame end; per frame of the two submits
/// with a light buffer, whether it ended before the heavy one. `None`
/// without a Metal device.
#[cfg(feature = "wgpu-frame-end")]
fn every_submit_run() -> Option<Vec<(Submits, bool)>> {
    let mut rig = Rig::new(GpuEndSource::FrameEnd, false)?;
    let unrelated = rig.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gpu_end_unrelated"),
        size: 4,
        usage: wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut light_early = Vec::new();
    for (submits, frames) in [
        (Submits::Together, FRAMES),
        (Submits::Apart, FRAMES),
        (Submits::ThenEmpty, 10),
    ] {
        for frame in 0..frames {
            let (heavy, heavy_buffer) = rig.frame(0, false);
            let mut light = rig
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("gpu_end_light"),
                });
            if submits != Submits::ThenEmpty {
                light.clear_buffer(&unrelated, 0, None);
            }
            let light = light.finish();
            rig.ring.before_submit();
            if submits == Submits::Together {
                rig.queue.submit([heavy, light]);
            } else {
                rig.queue.submit(std::iter::once(heavy));
                rig.queue.submit(std::iter::once(light));
            }
            rig.ring
                .commit_after_submit(Some(frame as u64), GpuCompletion::submit_returned());
            let _ = rig.ring.after_present_call();
            wait_completed(&heavy_buffer);
            rig.finish();
            rig.settle();
            let buffers = rig.ring.newest_buffers();
            assert!(
                rig.ring.newest_holds(&heavy_buffer),
                "{submits:?} frame {frame}: the heavy command buffer's own buffer is in the \
                 frame end"
            );
            let heavy_end = times(&heavy_buffer).1;
            assert!(
                rig.newest_times().1 >= heavy_end,
                "{submits:?} frame {frame}: the frame end is no earlier than the heavy buffer's"
            );
            if submits == Submits::ThenEmpty {
                assert_eq!(
                    buffers.len(),
                    1,
                    "{submits:?} frame {frame}: an empty submit adds nothing"
                );
            } else {
                // Not by label: wgpu-hal relabels a submit's last buffer
                // "(wgpu internal) Signal", which here is the light one.
                let heavy_ptr =
                    std::ptr::from_ref::<ProtocolObject<dyn MTLCommandBuffer>>(&heavy_buffer);
                let light: Vec<&BufferTimes> = buffers
                    .iter()
                    .filter(|buffer| buffer.ptr != heavy_ptr)
                    .collect();
                assert_eq!(
                    (buffers.len(), light.len()),
                    (2, 1),
                    "{submits:?} frame {frame}: the heavy and the light buffer: {buffers:?}"
                );
                light_early.push((submits, light[0].times.expect("settled").1 < heavy_end));
            }
        }
    }
    rig.finish();
    assert_eq!(rig.ring.frame_end_misses(), 0, "no frame missed");
    Some(light_early)
}

/// F-249 (A4), headless: a frame-end frame that hands nothing over gives no
/// sample and no sentinel, and counts a miss: its submit ran on another
/// thread, its submit recorded nothing, or it did not submit. A frame that
/// hands its buffer over afterwards is measured as usual.
#[cfg(feature = "wgpu-frame-end")]
#[test]
fn a_frame_end_frame_that_hands_nothing_over_gives_no_sample() {
    use super::GpuCostSample;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(mut rig) = Rig::new(GpuEndSource::FrameEnd, false) else {
        return;
    };
    for (frame, case) in ["another thread", "nothing recorded", "no submit"]
        .into_iter()
        .enumerate()
    {
        rig.ring.before_submit();
        let frame_buffer = match case {
            "another thread" => {
                let (commands, frame_buffer) = rig.frame(0, false);
                let queue = &rig.queue;
                std::thread::scope(|scope| {
                    scope.spawn(move || queue.submit(std::iter::once(commands)));
                });
                Some(frame_buffer)
            }
            "nothing recorded" => {
                let empty = rig
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
                rig.queue.submit(std::iter::once(empty.finish()));
                None
            }
            _ => None,
        };
        rig.ring
            .commit_after_submit(Some(frame as u64), GpuCompletion::submit_returned());
        assert_eq!(rig.ring.in_flight(), 0, "{case}: no sentinel, no entry");
        assert_eq!(
            rig.ring.after_present_call(),
            GpuCostSample::Unmeasured,
            "{case}: no sample"
        );
        assert_eq!(
            rig.ring.frame_end_misses(),
            frame as u64 + 1,
            "{case}: a miss"
        );
        if let Some(frame_buffer) = frame_buffer {
            wait_completed(&frame_buffer);
        }
        rig.finish();
    }
    let (commands, frame_buffer) = rig.frame(0, false);
    rig.ring.before_submit();
    rig.queue.submit(std::iter::once(commands));
    rig.ring
        .commit_after_submit(Some(3), GpuCompletion::submit_returned());
    let _ = rig.ring.after_present_call();
    assert!(rig.ring.newest_holds(&frame_buffer), "measured again");
    wait_completed(&frame_buffer);
    rig.settle();
    rig.ring.before_submit();
    rig.ring
        .commit_after_submit(Some(4), GpuCompletion::submit_returned());
    assert!(
        matches!(rig.ring.after_present_call(), GpuCostSample::Fresh(_)),
        "the next read reports it"
    );
    rig.finish();
}

/// F-249: no source allocates on KUI's side in a steady frame: the ring's
/// calls around the submit (`before_submit`, `commit_after_submit`,
/// `after_present_call`) leave the frame thread's allocation counts
/// unchanged after the first frames, also for a frame end of many buffers
/// (a wgpu-API frame of [`PASSES`] passes), whose vectors circulate between
/// the ring and wgpu-core's capture. Metal's own allocations are not
/// Rust's and are not counted. wgpu's own submit allocates; the count it
/// makes with the frame end armed is printed beside the others.
#[test]
fn the_ring_allocates_nothing_per_frame_for_any_source() {
    const WARM: usize = 8;
    const MEASURED: usize = 16;

    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut report = String::new();
    for (source, sync, wgpu_frame) in [
        (GpuEndSource::Sentinel, false, false),
        (GpuEndSource::Sentinel, true, false),
        (GpuEndSource::PreEncodedSentinel, true, false),
        (GpuEndSource::FrameEnd, false, false),
        (GpuEndSource::FrameEnd, false, true),
    ] {
        if wgpu_frame && !cfg!(feature = "wgpu-frame-end") {
            continue;
        }
        let Some(mut rig) = Rig::new(source, sync) else {
            return;
        };
        let alloc_frame = alloc_frame(&rig, wgpu_frame);
        let mut submits = Vec::with_capacity(MEASURED);
        for frame in 0..WARM + MEASURED {
            let value = GpuCompletion::sync_value(frame as u64);
            rig.reset_word();
            let commands = alloc_commands(&rig, &alloc_frame, value);
            let before = crate::alloc_counter::thread_snapshot();
            rig.ring.before_submit();
            let armed = crate::alloc_counter::thread_snapshot();
            rig.queue.submit(commands);
            let submitted = crate::alloc_counter::thread_snapshot();
            rig.ring
                .commit_after_submit(Some(frame as u64), GpuCompletion::submit_returned());
            let _ = rig.ring.after_present_call();
            let after = crate::alloc_counter::thread_snapshot();
            if frame >= WARM {
                let ring_allocs =
                    armed.delta_since(before).allocs + after.delta_since(submitted).allocs;
                let ring_frees =
                    armed.delta_since(before).deallocs + after.delta_since(submitted).deallocs;
                assert_eq!(
                    (ring_allocs, ring_frees),
                    (0, 0),
                    "{source:?} (sync word {sync}) frame {frame}: the ring allocated or freed"
                );
                submits.push(submitted.delta_since(armed).allocs);
            }
            rig.finish();
            rig.settle();
        }
        rig.finish();
        submits.sort_unstable();
        let _ = write!(
            report,
            " {source:?}{}{}: wgpu submit allocs median {} max {};",
            if sync { "+word" } else { "" },
            if wgpu_frame { " (wgpu frame)" } else { "" },
            submits[MEASURED / 2],
            submits[MEASURED - 1]
        );
    }
    eprintln!("gpu_completion F-249 allocations:{report}");
}

/// The allocation test's wgpu-API frame and the buffer its word copy
/// writes (that test's frames need not write the ring's word).
#[cfg(feature = "wgpu-frame-end")]
type AllocFrame = Option<(WgpuFrame, wgpu::Buffer)>;
#[cfg(not(feature = "wgpu-frame-end"))]
type AllocFrame = Option<std::convert::Infallible>;

#[cfg(feature = "wgpu-frame-end")]
fn alloc_frame(rig: &Rig, wgpu_frame: bool) -> AllocFrame {
    wgpu_frame.then(|| {
        let word = rig.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gpu_end_alloc_word"),
            size: 4,
            usage: wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        (WgpuFrame::new(&rig.device), word)
    })
}

#[cfg(not(feature = "wgpu-frame-end"))]
const fn alloc_frame(_rig: &Rig, _wgpu_frame: bool) -> AllocFrame {
    None
}

/// One allocation-test frame's command buffers: the raw stand-in frame
/// writing `value`, or the wgpu-API frame.
fn alloc_commands(rig: &Rig, frame: &AllocFrame, value: u32) -> Vec<wgpu::CommandBuffer> {
    #[cfg(feature = "wgpu-frame-end")]
    if let Some((wgpu_frame, word)) = frame {
        return wgpu_frame.encode(&rig.device, Shape::Copy, word).into();
    }
    let _ = frame;
    vec![rig.frame(value, true).0]
}

/// A pre-encoded ring holds one sentinel, encoded and never enqueued: from
/// the moment the source is set, after every frame, and while the ring is
/// full (the GPU behind), when the frame commits nothing and the held
/// sentinel waits. Another source holds none. Once the GPU catches up, the
/// next frame reads the full ring, commits the held sentinel and holds the
/// next.
#[test]
fn a_pre_encoded_ring_holds_one_unenqueued_sentinel_and_keeps_it_when_full() {
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _gpu = crate::graphics::gpu_wait::gpu_section();
    let (_device, queue) = match metal_device() {
        Ok(pair) => pair,
        Err(reason) => {
            eprintln!("gpu_completion Metal test skipped: {reason}");
            return;
        }
    };
    let mut ring = GpuCompletion::new(&queue);
    assert_eq!(ring.held_status(), None, "a new ring holds none");
    ring.set_source(GpuEndSource::PreEncodedSentinel);
    assert_eq!(
        ring.held_status(),
        Some(MTLCommandBufferStatus::NotEnqueued)
    );
    let hold = ring.hold_queue().expect("the queue is Metal");
    for frame in 0..2 * IN_FLIGHT {
        let _ = ring.after_present(Some(frame as u64), GpuCompletion::submit_returned());
        assert_eq!(
            ring.in_flight(),
            (frame + 1).min(IN_FLIGHT),
            "frame {frame}"
        );
        assert_eq!(
            ring.held_status(),
            Some(MTLCommandBufferStatus::NotEnqueued),
            "frame {frame}: one held, never enqueued, also while the ring is full"
        );
    }
    ring.set_source(GpuEndSource::Sentinel);
    assert_eq!(ring.held_status(), None, "another source drops it");
    ring.set_source(GpuEndSource::PreEncodedSentinel);
    drop(hold);
    crate::graphics::gpu_wait::until("the sentinels complete", || ring.settled());
    ring.assert_no_errors("the sentinels");
    ring.commit_after_submit(Some(99), GpuCompletion::submit_returned());
    assert_eq!(ring.held_status(), None, "the held sentinel is committed");
    assert_eq!(ring.in_flight(), 1, "the full ring was read first");
    let _ = ring.after_present_call();
    assert_eq!(
        ring.held_status(),
        Some(MTLCommandBufferStatus::NotEnqueued),
        "and the next is held"
    );
}

/// The probe's arms (F-249).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProbeArm {
    /// Empty sentinel, encoded and committed after the submit.
    E,
    /// Sync-word sentinel, encoded and committed after the submit.
    S,
    /// Sync-word sentinel, pre-encoded after the present call, committed.
    P,
    /// Every Metal command buffer the frame's submit recorded (KUI's
    /// wgpu-core patch): for the raw stand-in frame, its own one.
    F,
    /// Today's (pre-F-249) paced path, empty: read and release, then
    /// encode and commit, all before the hold (Gate 0).
    E0,
    /// The same with the sync word (Gate 0).
    S0,
}

impl ProbeArm {
    const ALL: [Self; 6] = [Self::E, Self::S, Self::P, Self::F, Self::E0, Self::S0];

    fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|arm| arm.name() == name)
    }

    const fn name(self) -> &'static str {
        match self {
            Self::E => "E",
            Self::S => "S",
            Self::P => "P",
            Self::F => "F",
            Self::E0 => "E0",
            Self::S0 => "S0",
        }
    }

    const fn source(self) -> GpuEndSource {
        match self {
            Self::P => GpuEndSource::PreEncodedSentinel,
            Self::F => GpuEndSource::FrameEnd,
            Self::E | Self::S | Self::E0 | Self::S0 => GpuEndSource::Sentinel,
        }
    }

    const fn sync(self) -> bool {
        matches!(self, Self::S | Self::P | Self::S0)
    }

    const fn legacy(self) -> bool {
        matches!(self, Self::E0 | Self::S0)
    }
}

/// One timed frame of the probe.
#[derive(Clone, Copy, Debug, Default)]
struct Timed {
    /// The ring's `before_submit` and the submit call (wgpu's; with F
    /// armed, the capture inside it).
    submit_ns: u64,
    /// The frame thread from the submit's return to where the hold would
    /// start: what a paced frame's work estimate includes.
    crit_ns: u64,
    /// After the present call: the reads, releases and (P) the next
    /// encode; 0 for the legacy arms, which do all of it on the path.
    off_ns: u64,
    /// The frame's own command buffer, GPU start and end (host ns).
    truth: (u64, u64),
    /// The arm's end buffer, GPU start and end (host ns).
    end: (u64, u64),
    /// The copied word matched (true where no word applies).
    word_ok: bool,
    /// The arm's end holds the frame's own buffer (F: its only one, so
    /// F's `err_ns` is 0 by construction, not a measurement).
    same_buffer: bool,
    /// The legacy arms' parts.
    split: LegacySplit,
}

impl Timed {
    const fn err_ns(&self) -> i64 {
        self.end.1 as i64 - self.truth.1 as i64
    }
}

/// `frames` timed frames of `arm` after `warmup` untimed ones.
fn probe_run(arm: ProbeArm, frames: usize, warmup: usize) -> Option<Vec<Timed>> {
    let mut rig = Rig::new(arm.source(), arm.sync())?;
    let mut timed = Vec::with_capacity(frames);
    for frame in 0..warmup + frames {
        let value = u32::try_from(frame).expect("frames fit u32") + 1;
        rig.reset_word();
        let (commands, frame_buffer) = rig.frame(value, true);
        // Inside the submit's timing: F's arming is its own cost before the
        // submit, which the product pays on the frame's path too.
        let submit_at = Instant::now();
        rig.ring.before_submit();
        rig.queue.submit(std::iter::once(commands));
        let returned = Instant::now();
        let submitted_ns = GpuCompletion::submit_returned();
        let split = if arm.legacy() {
            rig.ring
                .legacy_after_present_timed(Some(frame as u64), submitted_ns)
        } else {
            rig.ring
                .commit_after_submit(Some(frame as u64), submitted_ns);
            LegacySplit::default()
        };
        let ready = Instant::now();
        let off = if arm.legacy() {
            Duration::ZERO
        } else {
            let call_returned = Instant::now();
            let _ = rig.ring.after_present_call();
            call_returned.elapsed()
        };
        // Untimed from here.
        let same_buffer = rig.ring.newest_holds(&frame_buffer);
        wait_completed(&frame_buffer);
        rig.settle();
        if frame >= warmup {
            timed.push(Timed {
                submit_ns: (returned - submit_at).as_nanos() as u64,
                crit_ns: (ready - returned).as_nanos() as u64,
                off_ns: off.as_nanos() as u64,
                truth: times(&frame_buffer),
                end: rig.newest_times(),
                word_ok: !arm.sync() || rig.ring.copied_word() == Some(value),
                same_buffer,
                split,
            });
        }
    }
    rig.finish();
    Some(timed)
}

/// The `q`-th quantile (0..=1) of sorted `values`, nearest rank.
fn quantile<T: Copy>(sorted: &[T], q: f64) -> T {
    let rank = ((sorted.len() as f64 * q).ceil() as usize).clamp(1, sorted.len());
    sorted[rank - 1]
}

/// p50, p90, p95, p99, max and min of `values`, as `key_p50=.. key_p90=..
/// ..`.
fn spread<T: Copy + Ord + std::fmt::Display>(key: &str, mut values: Vec<T>) -> String {
    values.sort_unstable();
    format!(
        "{key}_p50={} {key}_p90={} {key}_p95={} {key}_p99={} {key}_max={} {key}_min={}",
        quantile(&values, 0.50),
        quantile(&values, 0.90),
        quantile(&values, 0.95),
        quantile(&values, 0.99),
        values[values.len() - 1],
        values[0],
    )
}

/// The probe's summary line for `frames`: one machine-readable line,
/// `key=value` pairs.
fn probe_line(label: &str, arm: ProbeArm, frames: &[Timed]) -> String {
    let n = frames.len();
    let early = frames.iter().filter(|frame| frame.err_ns() < 0).count();
    let words_bad = frames.iter().filter(|frame| !frame.word_ok).count();
    let same = frames.iter().filter(|frame| frame.same_buffer).count();
    let mut line = format!(
        "F249 {label} arm={} source={:?} sync_word={} n={n} early={early} words_bad={words_bad} \
         same_buffer={same} {} {} {} {}",
        arm.name(),
        arm.source(),
        arm.sync(),
        spread(
            "crit_ns",
            frames.iter().map(|frame| frame.crit_ns).collect()
        ),
        spread("off_ns", frames.iter().map(|frame| frame.off_ns).collect()),
        spread(
            "submit_ns",
            frames.iter().map(|frame| frame.submit_ns).collect()
        ),
        spread("err_ns", frames.iter().map(Timed::err_ns).collect()),
    );
    if arm.legacy() {
        let ns = |pick: fn(&LegacySplit) -> Duration| {
            frames
                .iter()
                .map(|frame| pick(&frame.split).as_nanos() as u64)
                .collect::<Vec<_>>()
        };
        let _ = write!(
            line,
            " {} {} {} {}",
            spread("legacy_total_ns", ns(|split| split.total)),
            spread("legacy_reads_ns", ns(|split| split.reads)),
            spread("legacy_releases_ns", ns(|split| split.releases)),
            spread("legacy_commit_ns", ns(|split| split.commit)),
        );
    }
    line
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().map_or(default, |value| {
        value.parse().unwrap_or_else(|_| panic!("{name}={value}"))
    })
}

/// F-249's probe (ignored; run quiet): each arm's part of a paced frame on
/// the frame thread, per raw stand-in frame, and its GPU end against the
/// frame's own.
///
/// Per frame it times, with `Instant`, nothing printed inside the timed
/// parts: `submit_ns`, the ring's `before_submit` (F's arming) and the
/// submit call; `crit_ns`, from the submit's return
/// to where a paced frame's hold starts (the ring's commit; for the legacy
/// arms E0 and S0, today's read, release and commit, split into
/// `legacy_*_ns`); `off_ns`, the ring's half after the present call. On
/// the GPU's clock, `err_ns` is the arm's end minus the frame's own end
/// (negative: early). Each frame is waited on before the next, so each
/// frame's reads find the last frame's buffer finished, as a paced frame's
/// do.
///
/// Settings (environment): `KUI_F249_ARMS` (default `E,S,P,F,E0,S0`),
/// `KUI_F249_FRAMES` timed frames per arm and round (default 200),
/// `KUI_F249_WARMUP` untimed frames first (default 20), `KUI_F249_ROUNDS`
/// (default 1; the arms interleave per round), `KUI_F249_RAW` a directory
/// for per-frame CSV files (`f249-<arm>-r<round>.csv`). Prints one `F249
/// round=<r>` line per arm and round and one `F249 pooled` line per arm.
///
/// `cargo test --locked -p kui-host --lib -- --ignored --exact --nocapture
/// graphics::gpu_completion::tests::gpu_end::probe_gpu_end_arms`
#[test]
#[ignore = "probe: run quiet"]
fn probe_gpu_end_arms() {
    let arms: Vec<ProbeArm> = std::env::var("KUI_F249_ARMS")
        .unwrap_or_else(|_| "E,S,P,F,E0,S0".to_owned())
        .split(',')
        .map(|name| ProbeArm::parse(name.trim()).unwrap_or_else(|| panic!("no arm {name}")))
        .collect();
    let frames = env_usize("KUI_F249_FRAMES", 200);
    let warmup = env_usize("KUI_F249_WARMUP", 20);
    let rounds = env_usize("KUI_F249_ROUNDS", 1);
    let raw = std::env::var_os("KUI_F249_RAW").map(std::path::PathBuf::from);
    let arms: Vec<ProbeArm> = if cfg!(feature = "wgpu-frame-end") {
        arms
    } else {
        eprintln!("F249 note: wgpu-frame-end is off, so arm F measures nothing and is skipped");
        arms.into_iter().filter(|&arm| arm != ProbeArm::F).collect()
    };
    let _device_lock = METAL_DEVICE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut pooled: Vec<Vec<Timed>> = vec![Vec::new(); arms.len()];
    for round in 1..=rounds {
        for (index, &arm) in arms.iter().enumerate() {
            let Some(timed) = probe_run(arm, frames, warmup) else {
                return;
            };
            println!("{}", probe_line(&format!("round={round}"), arm, &timed));
            if let Some(dir) = &raw {
                write_raw(dir, arm, round, &timed);
            }
            pooled[index].extend(timed);
        }
    }
    for (index, &arm) in arms.iter().enumerate() {
        println!(
            "{}",
            probe_line(&format!("pooled rounds={rounds}"), arm, &pooled[index])
        );
    }
}

/// One arm and round's frames as CSV, written after the run.
fn write_raw(dir: &std::path::Path, arm: ProbeArm, round: usize, frames: &[Timed]) {
    let mut csv = String::from(
        "frame,submit_ns,crit_ns,off_ns,truth_start,truth_end,end_start,end_end,err_ns,word_ok,\
         same_buffer,legacy_total_ns,legacy_reads_ns,legacy_releases_ns,legacy_commit_ns\n",
    );
    for (frame, timed) in frames.iter().enumerate() {
        let _ = writeln!(
            csv,
            "{frame},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            timed.submit_ns,
            timed.crit_ns,
            timed.off_ns,
            timed.truth.0,
            timed.truth.1,
            timed.end.0,
            timed.end.1,
            timed.err_ns(),
            u8::from(timed.word_ok),
            u8::from(timed.same_buffer),
            timed.split.total.as_nanos(),
            timed.split.reads.as_nanos(),
            timed.split.releases.as_nanos(),
            timed.split.commit.as_nanos(),
        );
    }
    std::fs::create_dir_all(dir).expect("the raw directory");
    std::fs::write(dir.join(format!("f249-{}-r{round}.csv", arm.name())), csv)
        .expect("the raw file");
}
