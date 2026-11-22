//! Measured GPU completion per frame (G-time; K-latch part 1).
//!
//! The late latch subtracts a frame's expected stage costs from the next
//! vsync, and its GPU cost g was the GPU budget (2.5 ms at 120 Hz), which
//! samples the pointer earlier than the GPU needs. After each frame's
//! present, the window loop commits an empty command buffer, a sentinel,
//! on wgpu's own Metal queue. g is the sentinel's `GPUEndTime` minus the
//! host time at which the frame's submit returned; both are host media time
//! (measured on the G-time spike, `2bc9e333`).
//!
//! The sentinel's end is the frame's only if the GPU finishes the frame
//! first, and Metal does not promise that: it may overlap independent
//! command buffers in a queue (`wgpu-hal-30.0.0/src/metal/mod.rs:498-502`),
//! and the empty sentinel shares no resource with the frame. Measured
//! headless on an M4 Pro, the sentinel's end came a median 44 µs (28 to
//! 49 µs after the first frame) before the CPU saw the frame's fence: about
//! the completed handler's and the wake's latency, which is consistent with
//! the sentinel ending after its frame; the frame's own GPU end is not
//! measured. A sentinel that ends more than 0.5 ms (`FENCE_LEAD`) before
//! that wake falls outside the band of
//! `sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue`, which
//! fails once at least 30 of its 39 measured sentinels do (a near-zero
//! constant puts there every frame whose fence wait exceeds `FENCE_LEAD`,
//! and the test's frame is heavy enough that those are at least 30). A
//! shorter overlap, or one on fewer frames, goes unseen and reads g low by
//! as much as it overlaps, which moves the latch too late.
//!
//! At most [`IN_FLIGHT`] sentinels stay retained, and each frame polls them:
//! one `status` read each, with no completed handler, no block, no lock,
//! and no allocation of KUI's after the ring's first (Metal allocates each
//! sentinel, as it does wgpu's own command buffers). The ring retains wgpu's
//! raw Metal queue once, when it is built, so a frame reaches the queue
//! without wgpu-core's registry lock (`wgpu::Queue::as_hal`). A frame's cost
//! is reported by a later frame's poll. What the ring knows is a
//! [`GpuCostSample`]; the window loop turns it into the late latch's g.
//!
//! Each sentinel also carries the id of the frame it follows, so a poll
//! names the newest frame whose sentinel it found completed
//! ([`GpuCompletion::newest_tagged`]): the window loop joins that cost to
//! its own frame, one to [`IN_FLIGHT`] frames after that frame was
//! presented.
//!
//! A ring with a sync word
//! ([`crate::graphics::WindowSurface::with_sync_word`]) closes the overlap:
//! each sentinel copies a 4-byte word that the frame writes in a final
//! 1-pixel draw, so Metal's hazard tracking starts the copy only after that
//! draw's pass: the sentinel then ends a median 8 µs (at most 21 µs) after
//! that pass, ordered by Metal's hazard tracking, not by the order in which
//! Metal retires buffers, which it does not promise (F-11).

use std::time::Duration;

/// Sentinels kept in flight at most. A GPU that falls this far behind gets
/// no new sentinel until one completes, and one poll reads at most this
/// many frames' costs.
pub const IN_FLIGHT: usize = 4;

/// The sync word's size, bytes ([`GpuCompletion::sync_word`]).
pub const SYNC_WORD_SIZE: u64 = 4;

/// Polls without a new sample after which the last one is no longer
/// fresh (an estimate; see the carry-over plan's open questions).
pub(crate) const STALE_AFTER_FRAMES: u32 = 4;

/// What the sentinel ring knows about the GPU's time when a frame is
/// presented (G-time).
///
/// The window loop maps it to the late latch's GPU stage cost: a fresh
/// cost as measured (at most a period), nothing measured to a constant
/// well under the GPU budget, and a stale ring to the budget.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuCostSample {
    /// Nothing measured on this surface yet, the queue is not Metal, or
    /// the last sample is four polls old and no sentinel is waiting: no
    /// evidence about the GPU either way.
    #[default]
    Unmeasured,
    /// Four polls in a row have read no sample, and a sentinel is still
    /// waiting at the fourth: the GPU is behind. A surface's first poll
    /// comes before any sentinel exists, so at its start the first sentinel
    /// has then waited three polls.
    Stale,
    /// An earlier frame's measured time from its submit's return to the
    /// GPU's completion of it, read within the last four polls.
    Fresh(Duration),
}

/// One frame's measured GPU cost, from its submit's return to its
/// sentinel's end, tagged with the frame's id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameGpuCost {
    /// The frame the sentinel followed.
    pub frame_id: u64,
    /// Its submit's return to its sentinel's `GPUEndTime`.
    pub cost: Duration,
}

/// Every frame-tagged GPU cost one poll read, oldest first.
///
/// At most [`IN_FLIGHT`]. The pacer takes each (kui-frame's
/// `Pacer::on_gpu_time`), so a poll that finds two frames done, behind a
/// slow GPU, loses neither.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuDone {
    costs: [FrameGpuCost; IN_FLIGHT],
    len: usize,
}

impl GpuDone {
    /// None read.
    pub const EMPTY: Self = Self {
        costs: [FrameGpuCost {
            frame_id: 0,
            cost: Duration::ZERO,
        }; IN_FLIGHT],
        len: 0,
    };

    /// The costs, oldest first.
    pub fn costs(&self) -> &[FrameGpuCost] {
        &self.costs[..self.len]
    }

    /// The newest, if any.
    pub fn newest(&self) -> Option<FrameGpuCost> {
        self.costs().last().copied()
    }

    /// One more; past [`IN_FLIGHT`] (which a poll cannot read) the oldest
    /// is dropped.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn push(&mut self, cost: FrameGpuCost) {
        if self.len == IN_FLIGHT {
            self.costs.rotate_left(1);
            self.len -= 1;
        }
        self.costs[self.len] = cost;
        self.len += 1;
    }

    /// None read: the next poll's start.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) const fn clear(&mut self) {
        self.len = 0;
    }
}

/// The newest measured GPU cost and how many polls ago it was read.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SampleAge {
    last: Option<Duration>,
    polls: u32,
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl SampleAge {
    /// Record one poll, with the cost it read if a sentinel completed.
    /// `waiting` says whether a sentinel was still in flight after it.
    /// Returns what to report.
    pub fn observe(&mut self, sample: Option<Duration>, waiting: bool) -> GpuCostSample {
        match sample {
            Some(cost) => {
                self.last = Some(cost);
                self.polls = 0;
            }
            None => self.polls = self.polls.saturating_add(1),
        }
        self.current(waiting)
    }

    /// The newest cost while fresh. After [`STALE_AFTER_FRAMES`] polls
    /// without a sample: stale if a sentinel is waiting, else unmeasured.
    pub const fn current(&self, waiting: bool) -> GpuCostSample {
        match self.last {
            Some(cost) if self.polls < STALE_AFTER_FRAMES => GpuCostSample::Fresh(cost),
            _ if self.polls >= STALE_AFTER_FRAMES && waiting => GpuCostSample::Stale,
            _ => GpuCostSample::Unmeasured,
        }
    }
}

#[cfg(target_os = "macos")]
pub use metal::GpuCompletion;

#[cfg(target_os = "macos")]
mod metal {
    use std::collections::VecDeque;
    use std::time::Duration;

    use kui_frame::vsync::macos::host_time::{host_now_ns, secs_to_host_ns};
    use objc2_06::Message;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::ProtocolObject;
    use objc2_metal_03::{
        MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLResourceOptions,
    };

    use super::{FrameGpuCost, GpuCostSample, GpuDone, IN_FLIGHT, SYNC_WORD_SIZE, SampleAge};

    /// A committed sentinel, the frame it follows (`None`: a present that
    /// named no frame) and the host time (ns) at which that frame's submit
    /// returned.
    struct Sentinel {
        buffer: Retained<ProtocolObject<dyn MTLCommandBuffer>>,
        frame_id: Option<u64>,
        submitted_ns: u64,
    }

    /// The frame's sync word and the ring's copy of it
    /// ([`GpuCompletion::sync_word`]).
    struct SyncWord {
        /// The word the frame's last pass writes: each sentinel's copy
        /// source.
        word: Retained<ProtocolObject<dyn MTLBuffer>>,
        /// Where each sentinel copies the word to; only tests read it.
        copy: Retained<ProtocolObject<dyn MTLBuffer>>,
    }

    /// One surface's sentinel ring.
    pub struct GpuCompletion {
        /// wgpu's raw Metal queue, retained once; `None` when the queue is
        /// not Metal, and then the ring commits nothing.
        queue: Option<Retained<ProtocolObject<dyn MTLCommandQueue>>>,
        /// The sync word each sentinel copies; `None`: empty sentinels.
        sync: Option<SyncWord>,
        in_flight: VecDeque<Sentinel>,
        age: SampleAge,
        /// The newest cost the last poll read, tagged or not.
        newest: Option<Duration>,
        /// Every frame-tagged cost the last poll read, oldest first.
        done: GpuDone,
    }

    // SAFETY: the ring owns retained Metal command buffers and only reads
    // `status` and `GPUEndTime` from them, then releases them. Metal command
    // buffers may be queried and released on any thread; wgpu-hal asserts
    // the same for its own (`wgpu-hal-30.0.0/src/metal/mod.rs:1381`,
    // `unsafe impl Send for CommandBuffer`). The retained queue is `Send`
    // and `Sync` already: objc2-metal declares `MTLCommandQueue: Send +
    // Sync`, and so are the sync word's buffers (`MTLBuffer: Send + Sync`
    // through `MTLResource`), as wgpu-hal asserts for its own
    // (`unsafe impl Send for Buffer`). The ring belongs to one
    // `WindowSurface`, which one render thread owns.
    // The allow: `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not
    // `Send`, so clippy's denied nursery lint fires on this impl, as it does
    // for the same shape on `SendLink`'s `Send` impl in
    // `kui-frame/src/vsync/macos/view_link.rs`.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for GpuCompletion {}

    impl GpuCompletion {
        /// An empty ring on `queue`; its one allocation happens here.
        pub fn new(queue: &wgpu::Queue) -> Self {
            // SAFETY: `as_hal` asks that the raw queue is not destroyed. The
            // ring only retains it (one more reference, independent of the
            // guard), never destroys it, and only creates and commits empty
            // command buffers on it (see `commit_sentinel`).
            let queue =
                unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }.map(|hal| hal.as_raw().retain());
            Self {
                queue,
                sync: None,
                in_flight: VecDeque::with_capacity(IN_FLIGHT),
                age: SampleAge::default(),
                newest: None,
                done: GpuDone::EMPTY,
            }
        }

        /// Make the frame's sync word, a zeroed 4-byte buffer on `device`,
        /// and copy it in every sentinel from now on. The frame writes it in
        /// its last pass: a 1-pixel draw whose fragment stage stores any
        /// value to it, in its own small pipeline, every frame. The copy
        /// reads what that draw wrote, and Metal's hazard tracking (on for
        /// this buffer, and the default for wgpu-hal's) starts the copy only
        /// after the draw's pass: the sentinel ends after the frame's last
        /// pass, where an empty sentinel may end while the frame still runs.
        /// A frame that does not write the word shares nothing with its
        /// sentinel, whose copy is real GPU work: Metal may run it beside
        /// the frame, and it then ends before the frame (the stand-in test's
        /// unrelated-copy control: 39 of 40 frames, a median 0.6 ms early),
        /// which an empty sentinel did not. So every frame must write it.
        ///
        /// Returns the word as a storage buffer for the frame to bind; the
        /// ring holds the Metal buffer, so dropping or destroying the
        /// returned one does not free what the copy reads. `None`, and no
        /// copy, when the device or the queue is not Metal. A second call
        /// replaces the word.
        ///
        /// The copy is outside wgpu: wgpu-hal inserts no barriers on Metal,
        /// so Metal alone orders the draw's write and the copy's read.
        pub(crate) fn sync_word(&mut self, device: &wgpu::Device) -> Option<wgpu::Buffer> {
            self.queue.as_ref()?;
            // SAFETY: `as_hal` asks that the raw device is not destroyed;
            // it is only retained and asked for two buffers.
            let raw_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
                .map(|hal| hal.raw_device().clone())?;
            let (word, copy) =
                autoreleasepool(|_| Some((zeroed_word(&raw_device)?, zeroed_word(&raw_device)?)))?;
            // SAFETY: `word` was made on this device's raw Metal device, is
            // `SYNC_WORD_SIZE` bytes as the descriptor says, and is
            // initialised (zeroed above). The descriptor's usages need no
            // Metal option at creation: wgpu-hal makes such a buffer with
            // default hazard tracking, and in private storage only because
            // it is not mapped, which this one never is.
            let buffer = unsafe {
                device.create_buffer_from_hal::<wgpu::hal::api::Metal>(
                    wgpu::hal::metal::Device::buffer_from_raw(word.clone(), SYNC_WORD_SIZE),
                    &wgpu::BufferDescriptor {
                        label: Some("kui-sync-word"),
                        size: SYNC_WORD_SIZE,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_SRC,
                        mapped_at_creation: false,
                    },
                )
            };
            self.sync = Some(SyncWord { word, copy });
            Some(buffer)
        }

        /// The host time now (ns). Read right after a frame's submit returns.
        #[inline]
        pub fn submit_returned() -> u64 {
            host_now_ns()
        }

        /// After frame `frame_id`'s submit (a paced frame's, before its
        /// present call's hold) or its present call (any other frame's):
        /// read the sentinels that completed, then commit this frame's.
        /// Returns what the ring knows of the GPU's time
        /// ([`GpuCostSample`]); [`Self::newest_tagged`] names the newest
        /// frame the read found. A present with no frame id still measures
        /// the GPU's time and names no frame.
        pub fn after_present(&mut self, frame_id: Option<u64>, submitted_ns: u64) -> GpuCostSample {
            self.poll();
            // Read before this frame's sentinel joins: only an older
            // sentinel still waiting says the GPU is behind.
            let waiting = !self.in_flight.is_empty();
            let cost = self.age.observe(self.newest, waiting);
            // A full ring, or Metal giving no buffer, commits no sentinel:
            // this frame's cost will never arrive.
            if let Some(queue) = &self.queue
                && let Some(buffer) = (self.in_flight.len() < IN_FLIGHT)
                    .then(|| commit_sentinel(queue, self.sync.as_ref()))
                    .flatten()
            {
                self.in_flight.push_back(Sentinel {
                    buffer,
                    frame_id,
                    submitted_ns,
                });
            }
            cost
        }

        /// The newest frame-tagged cost the last [`Self::after_present`]
        /// read.
        #[inline]
        pub fn newest_tagged(&self) -> Option<FrameGpuCost> {
            self.done.newest()
        }

        /// Every frame-tagged cost the last [`Self::after_present`] read,
        /// oldest first.
        #[inline]
        pub const fn done(&self) -> &GpuDone {
            &self.done
        }

        /// Pop every finished sentinel, oldest first, keeping the newest
        /// cost. A sentinel that errored, or read no end time, is dropped
        /// without a sample.
        fn poll(&mut self) {
            self.newest = None;
            self.done.clear();
            while let Some(sentinel) = self.in_flight.front() {
                let status = sentinel.buffer.status();
                if status == MTLCommandBufferStatus::Completed {
                    // 0 means the completion has not reached the CPU yet;
                    // `status` says it has, so a 0 is skipped, not waited on.
                    let end_ns = secs_to_host_ns(sentinel.buffer.GPUEndTime());
                    if end_ns != 0 {
                        let cost =
                            Duration::from_nanos(end_ns.saturating_sub(sentinel.submitted_ns));
                        self.newest = Some(cost);
                        if let Some(frame_id) = sentinel.frame_id {
                            self.done.push(FrameGpuCost { frame_id, cost });
                        }
                    }
                } else if status != MTLCommandBufferStatus::Error {
                    break;
                }
                self.in_flight.pop_front();
            }
        }

        /// Whether every sentinel in flight has finished (tests).
        #[cfg(test)]
        pub(crate) fn settled(&self) -> bool {
            self.in_flight.iter().all(|sentinel| {
                let status = sentinel.buffer.status();
                status == MTLCommandBufferStatus::Completed
                    || status == MTLCommandBufferStatus::Error
            })
        }

        /// Sentinels in flight (tests).
        #[cfg(test)]
        pub(crate) fn in_flight(&self) -> usize {
            self.in_flight.len()
        }

        /// Enqueue a command buffer on the ring's queue without committing
        /// it. `None` when the queue is not Metal (tests).
        #[cfg(test)]
        pub(crate) fn hold_queue(&self) -> Option<QueueHold> {
            let queue = self.queue.as_ref()?;
            autoreleasepool(|_| {
                let buffer = queue.commandBuffer()?;
                buffer.enqueue();
                Some(QueueHold(buffer))
            })
        }

        /// A ring on a queue that is not Metal: it commits nothing (tests).
        #[cfg(test)]
        pub(crate) fn without_queue() -> Self {
            Self {
                queue: None,
                sync: None,
                in_flight: VecDeque::with_capacity(IN_FLIGHT),
                age: SampleAge::default(),
                newest: None,
                done: GpuDone::EMPTY,
            }
        }

        /// The cost each sentinel in flight measured, oldest first; `None`
        /// for one that has not completed (tests).
        #[cfg(test)]
        pub(crate) fn costs_in_flight(&self) -> Vec<Option<Duration>> {
            self.in_flight
                .iter()
                .map(|sentinel| {
                    (sentinel.buffer.status() == MTLCommandBufferStatus::Completed).then(|| {
                        Duration::from_nanos(
                            secs_to_host_ns(sentinel.buffer.GPUEndTime())
                                .saturating_sub(sentinel.submitted_ns),
                        )
                    })
                })
                .collect()
        }

        /// The GPU's start and end (host ns) of each sentinel in flight,
        /// oldest first; `None` for one that has not completed (tests).
        #[cfg(test)]
        pub(crate) fn times_in_flight(&self) -> Vec<Option<(u64, u64)>> {
            self.in_flight
                .iter()
                .map(|sentinel| {
                    (sentinel.buffer.status() == MTLCommandBufferStatus::Completed).then(|| {
                        (
                            secs_to_host_ns(sentinel.buffer.GPUStartTime()),
                            secs_to_host_ns(sentinel.buffer.GPUEndTime()),
                        )
                    })
                })
                .collect()
        }

        /// The sync word's Metal buffer, for a test's raw-Metal frame to
        /// write (tests).
        #[cfg(test)]
        pub(crate) fn sync_word_raw(&self) -> Option<&ProtocolObject<dyn MTLBuffer>> {
            self.sync.as_ref().map(|sync| &*sync.word)
        }

        /// The word the newest finished copy left, or `None` without a
        /// sync word (tests; read only once the sentinels have settled).
        #[cfg(test)]
        pub(crate) fn copied_word(&self) -> Option<u32> {
            // SAFETY: a shared 4-byte buffer; the caller waits for every
            // sentinel to finish, so no copy writes it during the read.
            self.sync
                .as_ref()
                .map(|sync| unsafe { sync.copy.contents().cast::<u32>().read_volatile() })
        }

        /// Zero the ring's copy of the word, so that a test can tell a fresh
        /// copy from an old one (tests; with every sentinel settled).
        #[cfg(test)]
        pub(crate) fn clear_copied_word(&self) {
            if let Some(sync) = &self.sync {
                // SAFETY: as `copied_word`.
                unsafe { sync.copy.contents().cast::<u32>().write_volatile(0) };
            }
        }
    }

    /// A command buffer enqueued and not committed. Metal schedules a
    /// queue's buffers in the order they were enqueued, so nothing committed
    /// after it is scheduled until it is committed, which dropping it does
    /// (tests).
    #[cfg(test)]
    pub(crate) struct QueueHold(Retained<ProtocolObject<dyn MTLCommandBuffer>>);

    #[cfg(test)]
    impl Drop for QueueHold {
        fn drop(&mut self) {
            self.0.commit();
        }
    }

    /// Commit one sentinel on wgpu's raw queue: empty, or with one 4-byte
    /// blit copy of the sync word when the ring has one. `None` when Metal
    /// gives no buffer or no blit encoder; an encoder-less buffer is then
    /// dropped uncommitted.
    ///
    /// An empty buffer records no resource, and wgpu-hal commits its own
    /// internal buffers on this queue the same way
    /// (`wgpu-hal-30.0.0/src/metal/mod.rs:625-627`). The copy records only
    /// the ring's two buffers: it reads the word, which the frame writes
    /// through wgpu, and writes the copy, which only the ring touches; the
    /// buffer retains them until it completes (Metal's default). As in
    /// wgpu-hal, the messages run inside an autorelease pool; the buffer
    /// returned is retained, so it outlives the pool.
    fn commit_sentinel(
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        sync: Option<&SyncWord>,
    ) -> Option<Retained<ProtocolObject<dyn MTLCommandBuffer>>> {
        autoreleasepool(|_| {
            let buffer = queue.commandBuffer()?;
            if let Some(sync) = sync {
                let blit = buffer.blitCommandEncoder()?;
                // SAFETY: both buffers are `SYNC_WORD_SIZE` bytes, and the
                // ring and then this buffer keep them alive.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                        &sync.word,
                        0,
                        &sync.copy,
                        0,
                        SYNC_WORD_SIZE as usize,
                    );
                }
                blit.endEncoding();
            }
            buffer.commit();
            Some(buffer)
        })
    }

    /// A zeroed shared 4-byte buffer, hazard tracked.
    fn zeroed_word(
        device: &ProtocolObject<dyn MTLDevice>,
    ) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
        let buffer = device.newBufferWithLength_options(
            SYNC_WORD_SIZE as usize,
            MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeTracked,
        )?;
        // SAFETY: a new shared buffer of `SYNC_WORD_SIZE` bytes, page
        // aligned, that no GPU work uses yet.
        unsafe { buffer.contents().cast::<u32>().write(0) };
        Some(buffer)
    }
}

/// Off macOS nothing is measured, and the late latch takes the unmeasured
/// constant.
#[cfg(not(target_os = "macos"))]
pub struct GpuCompletion;

#[cfg(not(target_os = "macos"))]
impl GpuCompletion {
    pub const fn new(_queue: &wgpu::Queue) -> Self {
        Self
    }

    #[inline]
    pub const fn submit_returned() -> u64 {
        0
    }

    pub const fn after_present(
        &mut self,
        _frame_id: Option<u64>,
        _submitted_ns: u64,
    ) -> GpuCostSample {
        GpuCostSample::Unmeasured
    }

    pub const fn newest_tagged(&self) -> Option<FrameGpuCost> {
        None
    }

    pub const fn done(&self) -> &GpuDone {
        &GpuDone::EMPTY
    }

    pub(crate) const fn sync_word(&mut self, _device: &wgpu::Device) -> Option<wgpu::Buffer> {
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    #[cfg(target_os = "macos")]
    use kui_frame::vsync::macos::host_time::host_now_ns;

    use super::*;

    /// The sentinel against a raw-Metal stand-in frame's own GPU end (F-11).
    #[cfg(target_os = "macos")]
    mod stand_in;

    // The headless Metal tests run one at a time, and one at a time with
    // every other kui-host test that opens a Metal device (F-255), so that
    // one's device and polling do not land inside another's fence readings.
    #[cfg(target_os = "macos")]
    use crate::graphics::METAL_DEVICE;

    /// A poll keeps every frame it finds done, oldest first; past
    /// [`IN_FLIGHT`] (which no poll reads) the oldest is dropped, and the
    /// next poll's clear empties it.
    #[test]
    fn the_done_frames_keep_the_newest_in_flight() {
        let cost = |frame_id: u64| FrameGpuCost {
            frame_id,
            cost: Duration::from_micros(frame_id),
        };
        let mut done = GpuDone::EMPTY;
        let past = IN_FLIGHT as u64 + 2;
        for frame_id in 1..=past {
            done.push(cost(frame_id));
        }
        let ids: Vec<u64> = done.costs().iter().map(|done| done.frame_id).collect();
        assert_eq!(ids, (3..=past).collect::<Vec<_>>());
        assert_eq!(done.newest(), Some(cost(past)));
        done.clear();
        assert!(done.costs().is_empty());
        assert_eq!(done.newest(), None);
    }

    #[test]
    fn a_sample_is_fresh_until_four_polls_read_nothing() {
        let mut age = SampleAge::default();
        assert_eq!(
            age.observe(None, false),
            GpuCostSample::Unmeasured,
            "nothing measured yet"
        );
        let cost = Duration::from_micros(900);
        assert_eq!(age.observe(Some(cost), false), GpuCostSample::Fresh(cost));
        for _ in 1..STALE_AFTER_FRAMES {
            assert_eq!(
                age.observe(None, true),
                GpuCostSample::Fresh(cost),
                "a frame behind is still fresh"
            );
        }
        assert_eq!(
            age.observe(None, true),
            GpuCostSample::Stale,
            "four polls without a sample while a sentinel waits: the GPU is behind"
        );
        let next = Duration::from_micros(1_100);
        assert_eq!(
            age.observe(Some(next), true),
            GpuCostSample::Fresh(next),
            "a new sample is fresh again"
        );
    }

    #[test]
    fn a_sentinel_waiting_from_the_start_is_stale_and_an_empty_ring_is_unmeasured() {
        // Before the first sample: polls that read nothing make no sample
        // stale, whether or not a sentinel waits, until four have passed.
        // (The ring's own first poll finds no sentinel; its start is pinned
        // by `a_ring_ahead_of_the_gpu_keeps_its_cap_and_reports_the_newest_sentinel`.)
        let mut age = SampleAge::default();
        for _ in 0..STALE_AFTER_FRAMES - 1 {
            assert_eq!(age.observe(None, true), GpuCostSample::Unmeasured);
        }
        assert_eq!(
            age.observe(None, true),
            GpuCostSample::Stale,
            "four polls without a sample, a sentinel waiting at the fourth: the GPU is behind \
             from the start"
        );
        // A sample, then four polls with no sentinel waiting (the commit
        // failed or the queue is not Metal): no evidence the GPU is slow.
        let mut age = SampleAge::default();
        age.observe(Some(Duration::from_micros(700)), false);
        for _ in 0..STALE_AFTER_FRAMES {
            age.observe(None, false);
        }
        assert_eq!(age.current(false), GpuCostSample::Unmeasured);
    }

    /// Frames in a headless sentinel run.
    #[cfg(target_os = "macos")]
    const SENTINEL_FRAMES: usize = 40;

    /// One headless sentinel run (see
    /// `sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue`).
    #[cfg(target_os = "macos")]
    struct SentinelRun {
        /// The cost the ring reported at each frame: frame k−1's at k.
        costs: Vec<GpuCostSample>,
        /// Per frame, from its submit's return: when the CPU saw the frame's
        /// fence.
        fence: Vec<Duration>,
    }

    /// Run [`SENTINEL_FRAMES`] frames on a Metal queue, each waited on by a
    /// blocking fence wait, then its sentinel; `None` without a Metal
    /// device. Asserts what holds however loaded the machine is: one
    /// sentinel in flight after each frame, nothing measured before the
    /// first frame, and every later frame's cost `Fresh`, positive and no
    /// later than the host read that saw its sentinel finished (the clock
    /// domain: load only delays host readings).
    #[cfg(target_os = "macos")]
    fn sentinel_run() -> Option<SentinelRun> {
        const WAIT: Duration = Duration::from_secs(5);
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return None;
            }
        };
        let view = frame_target(&device);
        let mut ring = GpuCompletion::new(&queue);
        let mut costs = Vec::with_capacity(SENTINEL_FRAMES);
        let mut fence = Vec::with_capacity(SENTINEL_FRAMES);
        let mut settled = Vec::with_capacity(SENTINEL_FRAMES);
        for frame in 0..SENTINEL_FRAMES {
            queue.submit(std::iter::once(frame_commands(&device, &view)));
            let submitted = GpuCompletion::submit_returned();
            costs.push(ring.after_present(Some(frame as u64), submitted));
            assert_eq!(
                ring.in_flight(),
                1,
                "frame {frame}: the last frame's sentinel was read and this frame's committed"
            );
            device
                .poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: Some(WAIT),
                })
                .expect("the frame completes");
            fence.push(Duration::from_nanos(
                host_now_ns().saturating_sub(submitted),
            ));
            // The sentinel is not wgpu's, so the poll does not wait for it.
            let deadline = std::time::Instant::now() + WAIT;
            while !ring.settled() {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the sentinel completes"
                );
                std::thread::yield_now();
            }
            settled.push(Duration::from_nanos(
                host_now_ns().saturating_sub(submitted),
            ));
        }
        eprintln!("gpu_completion headless sentinel g: {costs:?}");
        eprintln!("gpu_completion headless fence wait: {fence:?}");
        assert_eq!(
            costs[0],
            GpuCostSample::Unmeasured,
            "nothing is measured before the first frame"
        );
        for (frame, cost) in costs.iter().enumerate().skip(1) {
            let measured = frame - 1;
            let GpuCostSample::Fresh(g) = *cost else {
                panic!("frame {frame} reports frame {measured}: {cost:?}");
            };
            assert!(g > Duration::ZERO, "frame {measured}: g is positive");
            // The clock domain: the GPU's end, read as host media time,
            // cannot follow the host read that saw the sentinel finished.
            assert!(
                g <= settled[measured],
                "frame {measured}: g {g:?} after the CPU saw the sentinel end at {:?}",
                settled[measured]
            );
        }
        Some(SentinelRun { costs, fence })
    }

    /// Headless, on a Metal queue: every frame's sentinel reports a fresh,
    /// positive GPU cost in the host's clock domain (no later than the host
    /// read that saw it finished). The floor's half of
    /// `sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue`: CPU
    /// load cannot break it.
    #[cfg(target_os = "macos")]
    #[test]
    fn sentinels_report_fresh_costs_in_the_host_clock_domain_on_a_metal_queue() {
        let _ = sentinel_run();
    }

    /// Headless (no window): on a Metal queue, the sentinels report GPU
    /// costs that agree with a blocking fence wait on the same frame. The
    /// fence reading is the host time when `device.poll(Wait)` returned:
    /// wgpu-hal waits on a condvar that the frame's own completed handler
    /// signals (`wgpu-hal-30.0.0/src/metal/mod.rs:737-756`,
    /// `device.rs:2017-2051`). A sentinel that runs after the frame on the
    /// same queue has its `GPUEndTime` near that reading: earlier by the
    /// handler's and the wake's latency, later by at most the GPU's gap
    /// before the empty sentinel. One that overlaps the frame ends earlier
    /// still, by as much as it overlaps; its frame falls outside the band
    /// once it ends more than `FENCE_LEAD` before the wake. The ring reports
    /// frame k−1's cost at frame k, so `costs[k]` pairs with `fence[k−1]`.
    /// The test device is the G-time spike's (`2bc9e333`); the frame is
    /// heavier than the spike's one clear, so that a sentinel reporting a
    /// near-zero constant falls outside the band.
    ///
    /// Every frame's sentinel must be `Fresh`, positive and no later than
    /// the host read that saw it finished (the clock-domain bound). CPU load
    /// cannot break that bound, since it only delays host readings. A frame
    /// lands more than `FENCE_LAG` after its frame's fence reading only when
    /// the GPU ends its sentinel late, which reads g high and fires the
    /// latch early, and another process's GPU work does exactly that: a
    /// gate run beside other headless GPU tests read one frame 4.3 ms past
    /// its fence wait. So `FENCE_LAG`, like `FENCE_LEAD`, is judged on the
    /// frames load touched least: at least 10 of the 39 measured must be
    /// within it. A wrong clock domain or a constant moves every frame, so
    /// it still fails. In every unloaded run cited here the sentinel ended
    /// before the fence's wake, by at least 31 µs.
    ///
    /// The `FENCE_LEAD` edge is judged on the frames with the shortest
    /// leads: at least 10 of the 39 measured must be inside it. A late wake
    /// looks like an overlap there, and load only lengthens a frame's lead,
    /// so those frames are the readings that load touched least. The floor
    /// suite at `8dc32517` failed this edge per frame twice: in
    /// test-metrics-off 8 of 39 fence wakes came more than `FENCE_LEAD` after
    /// the sentinel's end (frame 0's by 7.6 ms), median lead 0.20 ms; in
    /// test-workspace 1 of 39 (frame 25's, by 0.82 ms), median 0.16 ms. Runs
    /// of the workspace or kui lib suite, whose other tests run beside this
    /// one, have put up to 15 of 39 outside (load 16, median lead 0.21 ms),
    /// too close to the 20 at which a majority rule fails; runs of this test
    /// alone, at most 2.
    ///
    /// A near-zero constant fails: the frame is heavy enough that at least
    /// 30 of the measured fence waits exceed 2 × `FENCE_LEAD` (checked: a run
    /// with fewer prints an INCONCLUSIVE line with the counts and returns
    /// without checking the band), and such a constant puts each of them
    /// outside. So does an overlap of more
    /// than about `FENCE_LEAD` on at least 30 of the 39 frames. A shorter
    /// overlap, or one on fewer frames, is not seen: load and overlap both
    /// lengthen a frame's lead, and only a GPU-side end time for the frame
    /// would tell them apart.
    ///
    /// Both bands are wall-clock bounds: a late CPU wake lengthens a frame's
    /// lead (the floor's builds read medians of 0.4-0.5 ms in other wake
    /// tests), so the floor skips this test and keeps its clock-domain half
    /// (`sentinels_report_fresh_costs_in_the_host_clock_domain_on_a_metal_queue`).
    /// Run it in a quiet window: `cargo test --locked -p kui-host --lib --
    /// --ignored --exact
    /// graphics::gpu_completion::tests::sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "wall-clock: run quiet"]
    fn sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue() {
        // Frames whose cost a later frame reports: all but the last.
        const MEASURED: usize = SENTINEL_FRAMES - 1;
        // Measured frames that must be inside each edge of the band: more
        // than a quarter (10 of 39).
        const INSIDE: usize = MEASURED / 4 + 1;
        // The band around the fence reading (estimates; the PR records the
        // measured gap from the printed series). FENCE_LEAD: the fence's
        // wake trails the frame's GPU end by the completed handler and the
        // condvar wake, which the sentinel's end does not include.
        // FENCE_LAG: the empty sentinel is scheduled after the frame; the
        // spike's frame bracket was 409 µs mean and 2,267 µs max (measured,
        // headless M4 Pro).
        const FENCE_LEAD: Duration = Duration::from_micros(500);
        const FENCE_LAG: Duration = Duration::from_millis(2);

        let Some(SentinelRun { costs, fence }) = sentinel_run() else {
            return;
        };
        // A constant at or under FENCE_LEAD puts outside the band every
        // measured frame whose fence wait exceeds 2 × FENCE_LEAD, so more
        // than MEASURED − INSIDE of them must, for such a constant to fail.
        // A loaded machine can run the frame faster than that (a GPU
        // clocked up by other work): the run then cannot tell a sentinel
        // from a constant, so it measures nothing and ends inconclusive
        // instead of failing.
        let heavy = fence[..MEASURED]
            .iter()
            .filter(|wait| **wait > 2 * FENCE_LEAD)
            .count();
        if heavy <= MEASURED - INSIDE {
            eprintln!(
                "INCONCLUSIVE: sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue could \
                 not measure: the frame is too light to tell a sentinel from a constant: {heavy} \
                 of {MEASURED} fence waits exceed {:?}, it needs more than {}; nothing was \
                 checked",
                2 * FENCE_LEAD,
                MEASURED - INSIDE
            );
            return;
        }
        // Per measured frame, how far the fence wake trails the sentinel's
        // end, in ns: positive when the sentinel ends first.
        let mut leads = Vec::with_capacity(MEASURED);
        let mut outside = Vec::new();
        let mut late = Vec::new();
        for (frame, cost) in costs.iter().enumerate().skip(1) {
            let measured = frame - 1;
            let GpuCostSample::Fresh(g) = *cost else {
                panic!("frame {frame} reports frame {measured}: {cost:?}");
            };
            let fence_g = fence[measured];
            // A late wake moves the fence later, so CPU load cannot put a
            // frame past this edge; only a sentinel that the GPU ends late,
            // as other GPU work makes it, can.
            if g > fence_g + FENCE_LAG {
                late.push(measured);
            }
            if g < fence_g.saturating_sub(FENCE_LEAD) {
                outside.push(measured);
            }
            leads.push(fence_g.as_nanos() as i128 - g.as_nanos() as i128);
        }
        // Shown with a failure, or with `--show-output` or `--nocapture`:
        // libtest drops a passing test's output, so a passing run records
        // its margin only when it asks for one of them. The check below
        // holds exactly when the INSIDE-th shortest lead is at most
        // FENCE_LEAD, so that lead is the margin.
        leads.sort_unstable();
        let median_lead_us = leads[MEASURED / 2] / 1_000;
        let judged_lead_us = leads[INSIDE - 1] / 1_000;
        eprintln!(
            "gpu_completion headless band: {} of {MEASURED} frames outside, {} beyond \
             FENCE_LAG, median lead {median_lead_us} µs, {INSIDE}th-shortest lead \
             {judged_lead_us} µs",
            outside.len(),
            late.len()
        );
        assert!(
            MEASURED - late.len() >= INSIDE,
            "frames {late:?} end more than {FENCE_LAG:?} after their fence wait: {} of \
             {MEASURED}, which leaves fewer than {INSIDE} within it",
            late.len()
        );
        assert!(
            MEASURED - outside.len() >= INSIDE,
            "frames {outside:?} end more than {FENCE_LEAD:?} before their fence wait: {} of \
             {MEASURED}, which leaves fewer than {INSIDE} inside (median lead {median_lead_us} µs)",
            outside.len()
        );
    }

    /// A ring whose queue is not Metal commits no sentinel, so no sentinel
    /// ever waits: it reports `Unmeasured` however long it runs, never
    /// `Stale`. (A ring whose every sentinel ends in `Error`, or with a 0
    /// `GPUEndTime`, empties the same way; no headless queue produces one.)
    #[cfg(target_os = "macos")]
    #[test]
    fn a_ring_that_commits_nothing_stays_unmeasured() {
        let mut ring = GpuCompletion::without_queue();
        for poll in 0..2 * STALE_AFTER_FRAMES {
            assert_eq!(
                ring.after_present(Some(u64::from(poll)), GpuCompletion::submit_returned()),
                GpuCostSample::Unmeasured,
                "poll {poll}: nothing waits, so nothing says the GPU is behind"
            );
            assert_eq!(ring.in_flight(), 0);
        }
    }

    /// A present that names no frame still measures the GPU's time for the
    /// latch, and its cost names no frame.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_untagged_present_feeds_the_sample_and_names_no_frame() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return;
            }
        };
        let mut ring = GpuCompletion::new(&queue);
        let _ = ring.after_present(None, GpuCompletion::submit_returned());
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !ring.settled() {
            assert!(
                std::time::Instant::now() < deadline,
                "the sentinel completes"
            );
            std::thread::yield_now();
        }
        let sample = ring.after_present(Some(1), GpuCompletion::submit_returned());
        assert!(matches!(sample, GpuCostSample::Fresh(_)), "{sample:?}");
        assert_eq!(ring.newest_tagged(), None, "no frame named");
    }

    /// Headless (no window): a command buffer enqueued and not committed
    /// holds every buffer committed after it on the queue, since Metal
    /// schedules a queue's buffers in the order they were enqueued, so the
    /// ring's sentinels wait as they would behind a slow GPU, with no GPU
    /// load. The ring then holds at most [`IN_FLIGHT`] sentinels: a frame
    /// that finds it full commits none. It reports `Stale` from the
    /// [`STALE_AFTER_FRAMES`]-th poll on; the first poll comes before any
    /// sentinel exists, so by then the first sentinel has waited one poll
    /// fewer. Once the hold is committed and every sentinel has finished,
    /// one poll pops them all and reports the newest one's cost.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_ring_ahead_of_the_gpu_keeps_its_cap_and_reports_the_newest_sentinel() {
        const FRAMES: usize = 2 * IN_FLIGHT;
        const WAIT: Duration = Duration::from_secs(5);
        // Between polls, so that the sentinels, which the hold releases
        // together, measure costs a millisecond apart.
        const FRAME_GAP: Duration = Duration::from_millis(1);

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (_device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return;
            }
        };
        let mut ring = GpuCompletion::new(&queue);
        let hold = ring.hold_queue().expect("the queue is Metal");
        let mut reports = Vec::with_capacity(FRAMES);
        let mut in_flight = Vec::with_capacity(FRAMES);
        for frame in 0..FRAMES {
            reports.push(ring.after_present(Some(frame as u64), GpuCompletion::submit_returned()));
            in_flight.push(ring.in_flight());
            std::thread::sleep(FRAME_GAP);
        }
        let capped: Vec<usize> = (1..=FRAMES).map(|frame| frame.min(IN_FLIGHT)).collect();
        assert_eq!(
            in_flight, capped,
            "one sentinel per frame until the ring holds IN_FLIGHT, then none"
        );
        let stale_from = STALE_AFTER_FRAMES as usize - 1;
        for (poll, report) in reports.iter().enumerate() {
            let expected = if poll >= stale_from {
                GpuCostSample::Stale
            } else {
                GpuCostSample::Unmeasured
            };
            assert_eq!(*report, expected, "poll {poll}, with the GPU behind");
        }

        drop(hold);
        let deadline = std::time::Instant::now() + WAIT;
        while !ring.settled() {
            assert!(
                std::time::Instant::now() < deadline,
                "the sentinels complete"
            );
            std::thread::yield_now();
        }
        let costs = ring.costs_in_flight();
        assert_eq!(costs.len(), IN_FLIGHT);
        let oldest = costs[0].expect("the oldest sentinel completed");
        let newest = costs[IN_FLIGHT - 1].expect("the newest sentinel completed");
        assert_ne!(
            oldest, newest,
            "the sentinels' costs must differ for the report to name one: {costs:?}"
        );
        assert_eq!(
            ring.after_present(Some(FRAMES as u64), GpuCompletion::submit_returned()),
            GpuCostSample::Fresh(newest),
            "one poll pops every finished sentinel and reports the newest: {costs:?}"
        );
        assert_eq!(ring.in_flight(), 1, "only this poll's own sentinel is left");
        // Of the frames that got a sentinel, the first IN_FLIGHT, the
        // newest comes back with its own sentinel's cost.
        assert_eq!(
            ring.newest_tagged(),
            Some(FrameGpuCost {
                frame_id: IN_FLIGHT as u64 - 1,
                cost: newest,
            }),
            "the newest cost names its own frame"
        );
    }

    /// A Metal test that found no device: a failure, unless
    /// `KUI_SKIP_METAL_TESTS=1` asks it to skip, which it says (as the
    /// surface tests do), so the tests cannot pass by not running.
    #[cfg(target_os = "macos")]
    fn skip_without_metal(reason: &str) {
        assert!(
            std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
            "{reason}: set KUI_SKIP_METAL_TESTS=1 to skip the Metal tests"
        );
        println!("SKIPPED gpu_completion Metal test: {reason}");
    }

    #[cfg(target_os = "macos")]
    fn metal_device() -> Result<(wgpu::Device, wgpu::Queue), String> {
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = wgpu::Backends::METAL;
        let instance = wgpu::Instance::new(descriptor);
        let adapter = pollster::block_on(instance.enumerate_adapters(wgpu::Backends::METAL))
            .into_iter()
            .next()
            .ok_or_else(|| "no Metal adapter".to_owned())?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui gpu_completion test"),
            required_features: wgpu::Features::empty(),
            required_limits: adapter.limits(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .map_err(|err| format!("request_device failed: {err}"))
    }

    /// The frame's target: 2048 x 2048 Bgra8, 16 MiB.
    #[cfg(target_os = "macos")]
    fn frame_target(device: &wgpu::Device) -> wgpu::TextureView {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("gpu_completion_target"),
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
            })
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    /// Clear passes per frame. Each clears and stores the whole 16 MiB
    /// target; 16 of them waited a median 0.75 ms on the fence (measured,
    /// headless M4 Pro), too close to the band's 0.5 ms lead, so the frame
    /// is twice that.
    #[cfg(target_os = "macos")]
    const PASSES: usize = 32;

    /// A stand-in frame: [`PASSES`] clear passes through the wgpu API.
    #[cfg(target_os = "macos")]
    fn frame_commands(device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::CommandBuffer {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_completion_frame"),
        });
        for pass in 0..PASSES {
            let shade = pass as f64 / PASSES as f64;
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gpu_completion_clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: shade,
                            g: shade,
                            b: shade,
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
        encoder.finish()
    }
}
