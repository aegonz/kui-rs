//! Measured GPU completion per frame (G-time; K-latch part 1).
//!
//! The late latch subtracts a frame's expected stage costs from the next
//! vsync, and its GPU cost g was the GPU budget (2.5 ms at 120 Hz), which
//! samples the pointer earlier than the GPU needs. After each frame's
//! submit, the window loop hands the ring a Metal command buffer whose
//! `GPUEndTime` marks the frame's GPU end; g is that end minus the host time
//! at which the frame's submit returned, both host media time (measured on
//! the G-time spike, `2bc9e333`). Where the buffer comes from is the ring's
//! [`GpuEndSource`]; every ring starts with [`GpuEndSource::DEFAULT`], the
//! frame's own buffers on macOS with the `wgpu-frame-end` feature (on by
//! default) and the sentinel without it:
//!
//! - [`GpuEndSource::Sentinel`] (the default without the feature): a
//!   sentinel the ring commits on wgpu's own Metal queue right after the
//!   submit. An empty one shares no resource with the frame, and Metal may
//!   overlap independent command buffers in a queue
//!   (`wgpu-hal-31.0.1/src/metal/mod.rs:541-545`), so it may end while the
//!   frame still runs. Headless it never did, and ended 57 to 138 µs after
//!   the frame: Metal stamps an empty buffer when it retires it
//!   (`gpu_completion/tests/stand_in.rs`); that order is observed, not
//!   promised. A ring with a sync word ([`GpuCompletion::sync_word`])
//!   closes the overlap: each sentinel copies a 4-byte word that the frame
//!   writes last, so Metal's hazard tracking starts the copy only after
//!   that write (F-11); the copy costs the frame thread a blit encoder. The
//!   frame writes its own value and the read checks it, so a frame that
//!   skips the write gives no sample instead of an early one.
//! - [`GpuEndSource::PreEncodedSentinel`]: the same sentinel, encoded after
//!   the present call and held, never enqueued, until the next frame's
//!   submit, which only commits it. Metal runs a queue's buffers in the
//!   order they are enqueued, which `commit` does, and resolves tracked
//!   hazards in that order, whenever a buffer was made.
//! - [`GpuEndSource::FrameEnd`] (the default with the feature): the Metal
//!   command buffers the frame's submit recorded (each pass's and each run
//!   of commands outside a pass), which KUI's wgpu-core patch hands to the
//!   submitting thread (feature `wgpu-frame-end`,
//!   `vendor/wgpu-core/KUI-PATCH.md`): no sentinel at all, and the latest
//!   of their ends is the frame's GPU end, whatever Metal overlaps. Not in
//!   it, each holding only work that a recorded buffer touching the same
//!   resource waits for (Metal's hazard tracking), and each stamped when
//!   Metal retires it, which for an empty one can be hundreds of µs after
//!   the frame: a pass's "Pre Pass" buffer (zero-fills of discarded
//!   textures, indirect-draw validation), the buffers wgpu-core adds at the
//!   submit (its transit buffer of zero-fills; its "(wgpu internal)
//!   Finalize" buffer, whose transition to present encodes nothing on
//!   Metal) and its pending writes (uploads). A frame that hands none over
//!   gets no sample, never a sentinel
//!   ([`GpuCompletion::frame_end_misses`]). In a paced window (F-253) it
//!   raised neither the misses, the acquire waits nor the frames without a
//!   drawable, and it ended within 2 µs of the frame's last GPU work on
//!   99.6 % of frames or more, which an empty sentinel ended a median 50 µs
//!   after: so it is the default.
//!
//! A sentinel that ends more than 0.5 ms (`FENCE_LEAD`) before the fence's
//! wake falls outside the band of
//! `sentinels_agree_with_a_blocking_fence_wait_on_a_metal_queue`, which
//! fails once at least 30 of its 39 measured sentinels do; the stand-in
//! tests compare each source against the frame's own GPU end.
//!
//! A frame's part is split in two (F-249). Right after the submit,
//! [`GpuCompletion::commit_after_submit`] only commits (or takes) the
//! frame's buffer: for a paced frame it runs before the present call's
//! hold, on the frame's measured path. After the present call,
//! [`GpuCompletion::after_present_call`] reads the buffers of earlier frames
//! that finished, releases them, and encodes the next pre-encoded sentinel.
//!
//! At most [`IN_FLIGHT`] frames' buffers stay retained, and each frame
//! reads them: one `status` read per buffer, with no completed handler, no
//! block, no lock, and no allocation of KUI's in a steady frame (Metal
//! allocates each sentinel, as it does wgpu's own command buffers; the
//! frame-end vectors circulate between the ring and wgpu-core's capture).
//! The ring retains wgpu's raw Metal queue once, when it is built, so a
//! frame reaches the queue without wgpu-core's registry lock
//! (`wgpu::Queue::as_hal`). A frame's cost is reported by a later frame's
//! read; a frame read without one is counted by its cause
//! ([`GpuCompletion::dropped`]). What the ring knows is a
//! [`GpuCostSample`]; the window loop turns it into the late latch's g.
//!
//! Each buffer also carries the id of the frame it ends, so a read names
//! the newest frame it found completed ([`GpuCompletion::newest_tagged`]):
//! the window loop joins that cost to its own frame, one to [`IN_FLIGHT`]
//! frames after that frame was presented.
//!
//! A ring with a sync word
//! ([`crate::graphics::WindowSurface::with_sync_word`]) closes the overlap:
//! each sentinel copies a 4-byte word that the frame writes last, so
//! Metal's hazard tracking starts the copy only after that write: the
//! sentinel then ends a median 8 µs (at most 21 µs) after the frame's last
//! pass, ordered by Metal's hazard tracking, not by the order in which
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

/// The late start past which a frame is counted in [`GpuLateStarts::over`]
/// (F-841 D6).
///
/// A frame's late start is how long after its submit returned its GPU
/// work started: an idle GPU's wake-up is 0.4 to 1.2 ms in a presenting
/// window (F-841 P0), a busy or pre-warmed one's under 0.1 ms in the
/// offscreen probe (P1).
pub const LATE_START_OVER: Duration = Duration::from_micros(150);

/// Whether the ring reads each frame's late start
/// ([`FrameGpuCost::late_start`]): with kui-host's `metrics` feature only,
/// since it costs one more `GPUStartTime` read per buffer.
const READ_LATE_START: bool = cfg!(feature = "metrics");

/// The value frame `frame_id` writes to the sync word: the low 32 bits of
/// `frame_id + 1`, so that no frame's value is the zero a fresh slot holds
/// until the count wraps (once in 2^32 frames; a frame whose value is 0
/// then gives no sample).
const fn sync_value(frame_id: u64) -> u32 {
    (frame_id as u32).wrapping_add(1)
}

/// Where the ring reads each frame's GPU end (see the module docs). Every
/// ring and window surface starts with [`Self::DEFAULT`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuEndSource {
    /// A sentinel encoded and committed right after each submit: empty, or
    /// copying the sync word when the ring has one.
    Sentinel,
    /// The same sentinel, encoded after the present call and held,
    /// unenqueued, until the next submit, which only commits it.
    PreEncodedSentinel,
    /// Every Metal command buffer the frame's submit recorded, from KUI's
    /// wgpu-core patch: the frame ends at the latest of their ends. A frame
    /// that hands none over gets no sample, never a sentinel.
    FrameEnd,
}

impl GpuEndSource {
    /// The product's source, which every ring starts with (F-253):
    /// [`Self::FrameEnd`] on macOS with kui-host's `wgpu-frame-end` feature
    /// (on by default), [`Self::Sentinel`] otherwise. Without the feature
    /// wgpu-core hands no buffer over, so a frame-end ring would measure
    /// nothing; off macOS nothing is measured, and a ring reports the
    /// sentinel.
    pub const DEFAULT: Self = if cfg!(all(target_os = "macos", feature = "wgpu-frame-end")) {
        Self::FrameEnd
    } else {
        Self::Sentinel
    };
}

// The frame's own end only where wgpu-core hands it over: a frame-end
// default anywhere else fails the build.
const _: () = assert!(
    cfg!(all(target_os = "macos", feature = "wgpu-frame-end"))
        || !matches!(GpuEndSource::DEFAULT, GpuEndSource::FrameEnd),
    "GpuEndSource::FrameEnd is the default only on macOS with kui-host's wgpu-frame-end feature"
);

impl Default for GpuEndSource {
    /// [`Self::DEFAULT`].
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// The frames whose GPU end a ring read no sample from, by cause.
///
/// Read by [`GpuCompletion::dropped`]; all 0 off macOS, where nothing is
/// read. Each such frame is left out of the pacer's G-times, never given a
/// sentinel's or a guessed end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuEndDropped {
    /// [`GpuEndSource::FrameEnd`] frames whose submit handed no command
    /// buffer over (a submit off the frame thread, a failed one, or one
    /// that recorded nothing).
    pub frame_end_misses: u64,
    /// Sync-word sentinels that did not copy their frame's value
    /// ([`GpuCompletion::sync_word`]).
    pub wrong_words: u64,
    /// Entries whose buffers all completed with one reading a 0
    /// `GPUEndTime`: Metal said done before the end reached the CPU.
    pub unstamped: u64,
    /// Entries with a buffer that ended in error, or whose sync word a
    /// second [`GpuCompletion::sync_word`] replaced since its copy.
    pub errored: u64,
}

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

/// One frame's measured GPU cost, from its submit's return to its GPU end
/// ([`GpuEndSource`]), tagged with the frame's id.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameGpuCost {
    /// The frame whose GPU end was read.
    pub frame_id: u64,
    /// Its submit's return to its GPU end's `GPUEndTime` (its own buffers'
    /// latest, or its sentinel's).
    pub cost: Duration,
    /// Its submit's return to the earliest `GPUStartTime` of its own
    /// buffers, 0 when the GPU started first: how long an idle GPU took to
    /// start the frame (F-841 D6). Read only with kui-host's `metrics`
    /// feature and [`GpuEndSource::FrameEnd`]; `None` otherwise, and for a
    /// frame whose buffers read no start.
    pub late_start: Option<Duration>,
}

/// The frames read with a late start ([`FrameGpuCost::late_start`]), and
/// those over [`LATE_START_OVER`]. All 0 without the `metrics` feature, off
/// [`GpuEndSource::FrameEnd`] and off macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuLateStarts {
    /// Frames read with a late start.
    pub read: u64,
    /// Those whose late start was over [`LATE_START_OVER`].
    pub over: u64,
}

impl GpuLateStarts {
    /// Count one frame's late start.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub(crate) fn note(&mut self, late_start: Duration) {
        self.read += 1;
        self.over += u64::from(late_start > LATE_START_OVER);
    }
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
            late_start: None,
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
    use std::ptr::NonNull;
    use std::time::Duration;

    use kui_frame::vsync::macos::host_time::{host_now_ns, secs_to_host_ns};
    use objc2_06::Message;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::ProtocolObject;
    use objc2_metal_03::{
        MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLResourceOptions,
    };
    use tracing::warn;

    use super::{
        FrameGpuCost, GpuCostSample, GpuDone, GpuEndDropped, GpuEndSource, GpuLateStarts,
        IN_FLIGHT, READ_LATE_START, SYNC_WORD_SIZE, SampleAge, sync_value,
    };

    type CommandBuffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

    /// Slots in the ring's copy of the sync word: one per sentinel in
    /// flight, and one for the held or newly encoded one.
    const SYNC_SLOTS: usize = IN_FLIGHT + 1;

    /// What ends one frame: a sentinel, or every Metal command buffer the
    /// frame's submit recorded ([`GpuEndSource::FrameEnd`]).
    enum Ends {
        One(CommandBuffer),
        Frame(Vec<CommandBuffer>),
    }

    impl Ends {
        fn buffers(&self) -> &[CommandBuffer] {
            match self {
                Self::One(buffer) => std::slice::from_ref(buffer),
                Self::Frame(buffers) => buffers,
            }
        }
    }

    /// Where a sync-word sentinel copied the word: its slot in the ring's
    /// copy, and the word it copied (the ring's count of words made).
    #[derive(Clone, Copy, PartialEq, Eq)]
    struct Check {
        word: u32,
        slot: usize,
    }

    /// Committed command buffers that end a frame, the frame they end
    /// (`None`: a present that named no frame), the host time (ns) at which
    /// that frame's submit returned, and, for a sync-word sentinel, where it
    /// copied the word.
    struct Sentinel {
        ends: Ends,
        frame_id: Option<u64>,
        submitted_ns: u64,
        check: Option<Check>,
    }

    /// The pre-encoded sentinel and where it copies the word.
    struct Held {
        buffer: CommandBuffer,
        check: Option<Check>,
    }

    /// A finished entry's reading; each but `Ended` gives no sample and is
    /// counted ([`GpuEndDropped`]).
    enum Finished {
        /// The frame it ends, its cost and its late start.
        Ended(Option<u64>, Duration, Option<Duration>),
        /// Every buffer completed, and one read a 0 `GPUEndTime`.
        Unstamped,
        /// A buffer ended in error, or the word it copied was replaced
        /// since.
        Errored,
        /// The sentinel did not copy its frame's value
        /// ([`super::sync_value`]): the frame did not write the word last,
        /// so the sentinel did not wait for it.
        WrongWord,
    }

    /// How an entry's buffers finished ([`read_buffers`]).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum Buffers {
        /// One has not finished.
        Running,
        /// One ended in error: the entry gives no sample.
        Errored,
        /// Every one completed: their latest end and earliest start (host
        /// ns; the start `u64::MAX` when not read or none stamped), and
        /// whether every end was stamped.
        Completed {
            end_ns: u64,
            start_ns: u64,
            stamped: bool,
        },
    }

    /// An entry's `buffers`, read newest first: [`Buffers::Running`] at the
    /// first that has not finished, [`Buffers::Errored`] at the first that
    /// ended in error, else their ends (`end`) and, with `start`, their
    /// starts. A buffer's times are read only once its `status` says it
    /// completed: an errored buffer's never are, so it never feeds a
    /// sample (F-1029).
    pub(super) fn read_buffers<B>(
        buffers: impl Iterator<Item = B>,
        status: impl Fn(&B) -> MTLCommandBufferStatus,
        end: impl Fn(&B) -> u64,
        start: Option<impl Fn(&B) -> u64>,
    ) -> Buffers {
        let (mut end_ns, mut start_ns, mut stamped) = (0, u64::MAX, true);
        for buffer in buffers {
            let state = status(&buffer);
            if state == MTLCommandBufferStatus::Error {
                return Buffers::Errored;
            }
            if state != MTLCommandBufferStatus::Completed {
                return Buffers::Running;
            }
            // 0 means the completion has not reached the CPU yet; `status`
            // says it has, so a 0 is skipped, not waited on.
            let ended = end(&buffer);
            stamped &= ended != 0;
            end_ns = end_ns.max(ended);
            if let Some(start) = &start {
                start_ns = earlier_start(start_ns, start(&buffer));
            }
        }
        Buffers::Completed {
            end_ns,
            start_ns,
            stamped,
        }
    }

    /// The earlier of `start_ns`, the earliest start so far (`u64::MAX`
    /// before any), and `start`, one buffer's GPU start (host ns); a start
    /// of 0 (no stamp yet) leaves it.
    pub(super) const fn earlier_start(start_ns: u64, start: u64) -> u64 {
        if start != 0 && start < start_ns {
            start
        } else {
            start_ns
        }
    }

    /// A frame's late start: from `submitted_ns`, when its submit returned,
    /// to `start_ns`, its buffers' earliest stamped GPU start; 0 when the
    /// GPU started inside the submit, `None` when no buffer had a stamp.
    pub(super) fn late_start(start_ns: u64, submitted_ns: u64) -> Option<Duration> {
        (start_ns != u64::MAX).then(|| Duration::from_nanos(start_ns.saturating_sub(submitted_ns)))
    }

    /// The frame's sync word and the ring's copies of it
    /// ([`GpuCompletion::sync_word`]).
    struct SyncWord {
        /// The word the frame writes last: each sentinel's copy source.
        word: Retained<ProtocolObject<dyn MTLBuffer>>,
        /// [`SYNC_SLOTS`] words, one per sentinel that may be in flight or
        /// held: where each sentinel copies the word, checked when the
        /// sentinel is read.
        copy: Retained<ProtocolObject<dyn MTLBuffer>>,
        /// `copy`'s contents, read once: a shared buffer's stay put, and a
        /// frame then sends no message to reach them.
        slots: NonNull<u32>,
        /// This word's number among the ring's words.
        id: u32,
    }

    impl SyncWord {
        /// What slot `slot` of the copy holds.
        fn copied(&self, slot: usize) -> u32 {
            assert!(slot < SYNC_SLOTS);
            // SAFETY: `slots` points at `copy`'s `SYNC_SLOTS` words, which
            // `copy` keeps alive; read only for a sentinel that completed
            // (or, in tests, with every sentinel settled): no copy writes the
            // slot during the read.
            unsafe { self.slots.add(slot).read_volatile() }
        }

        /// Zero slot `slot` before a sentinel that copies into it is
        /// committed, so a slot never shows an older frame's value.
        fn clear(&self, slot: usize) {
            assert!(slot < SYNC_SLOTS);
            // SAFETY: as `copied`; the slot is free: no sentinel in flight or
            // held copies into it.
            unsafe { self.slots.add(slot).write_volatile(0) }
        }
    }

    /// The frame-end capture of KUI's wgpu-core (`wgpu::wgc::kui`).
    #[cfg(feature = "wgpu-frame-end")]
    mod frame_end {
        /// Collect this thread's next submits' recorded buffers.
        #[inline]
        pub fn arm() {
            wgpu::wgc::kui::arm_frame_end();
        }

        /// Those buffers, swapped into `into`; disarms.
        #[inline]
        pub fn take(into: &mut Vec<super::CommandBuffer>) {
            wgpu::wgc::kui::take_frame_ends(into);
        }
    }

    /// Without the patched wgpu-core nothing is captured, and a
    /// [`GpuEndSource::FrameEnd`] ring measures nothing.
    #[cfg(not(feature = "wgpu-frame-end"))]
    mod frame_end {
        #[inline]
        pub const fn arm() {}

        #[inline]
        pub fn take(into: &mut Vec<super::CommandBuffer>) {
            into.clear();
        }
    }

    /// One surface's sentinel ring.
    pub struct GpuCompletion {
        /// wgpu's raw Metal queue, retained once; `None` when the queue is
        /// not Metal, and then the ring commits nothing.
        queue: Option<Retained<ProtocolObject<dyn MTLCommandQueue>>>,
        /// The sync word each sentinel copies; `None`: empty sentinels.
        sync: Option<SyncWord>,
        /// Words made so far ([`SyncWord::id`]).
        words: u32,
        /// Where each frame's end comes from.
        source: GpuEndSource,
        /// The next pre-encoded sentinel: encoded, never enqueued, never
        /// committed, and never in `in_flight`
        /// ([`GpuEndSource::PreEncodedSentinel`]).
        held: Option<Held>,
        in_flight: VecDeque<Sentinel>,
        /// Emptied vectors of frame ends, handed to wgpu-core's capture and
        /// back, so that a steady frame allocates nothing.
        spare: Vec<Vec<CommandBuffer>>,
        /// This frame's commit added the newest entry of `in_flight`, which
        /// this frame's read leaves alone.
        pushed: bool,
        age: SampleAge,
        /// The newest cost this frame's reads found, tagged or not.
        newest: Option<Duration>,
        /// Every frame-tagged cost this frame's reads found, oldest first.
        done: GpuDone,
        /// Frames read without a sample, by cause.
        dropped: GpuEndDropped,
        /// Frames read with a late start.
        late_starts: GpuLateStarts,
    }

    // SAFETY: the ring owns retained Metal command buffers: committed ones,
    // whose `status` and `GPUEndTime` it reads before it releases them, and
    // at most one encoded and uncommitted, which it only commits or
    // releases. Metal command buffers may be committed, queried and
    // released on any thread; wgpu-hal asserts the same for its own
    // (`wgpu-hal-31.0.1/src/metal/mod.rs:1466`, `unsafe impl Send for
    // CommandBuffer`; its `CommandEncoder`, which holds an uncommitted one,
    // is `Send` too). The retained queue is `Send` and `Sync` already:
    // objc2-metal declares `MTLCommandQueue: Send + Sync`. The sync word's
    // buffers are not marked `Send` there (`MTLBuffer` and `MTLResource` add
    // no bound to `NSObjectProtocol`), but a Metal buffer may be retained,
    // released and encoded against on any thread, as wgpu-hal asserts for
    // its own (`unsafe impl Send for Buffer`, `:896`); the pointer into the
    // copy's contents moves with the buffer that owns them. The ring
    // belongs to one `WindowSurface`, which one render thread owns.
    // The allow: `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not
    // `Send`, so clippy's denied nursery lint fires on this impl, as it does
    // for the same shape on `SendLink`'s `Send` impl in
    // `kui-frame/src/vsync/macos/view_link.rs`.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for GpuCompletion {}

    impl GpuCompletion {
        /// An empty ring on `queue` with [`GpuEndSource::DEFAULT`]; its
        /// two allocations happen here.
        pub fn new(queue: &wgpu::Queue) -> Self {
            // SAFETY: `as_hal` asks that the raw queue is not destroyed. The
            // ring only retains it (one more reference, independent of the
            // guard), never destroys it, and only creates and commits its
            // own command buffers on it (see `encode_sentinel`).
            let queue =
                unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }.map(|hal| hal.as_raw().retain());
            Self::on(queue)
        }

        fn on(queue: Option<Retained<ProtocolObject<dyn MTLCommandQueue>>>) -> Self {
            Self {
                queue,
                sync: None,
                words: 0,
                source: GpuEndSource::DEFAULT,
                held: None,
                in_flight: VecDeque::with_capacity(IN_FLIGHT),
                // At most `IN_FLIGHT` in flight, one in the capture's slot and
                // one in hand.
                spare: Vec::with_capacity(IN_FLIGHT + 2),
                pushed: false,
                age: SampleAge::default(),
                newest: None,
                done: GpuDone::EMPTY,
                dropped: GpuEndDropped::default(),
                late_starts: GpuLateStarts::default(),
            }
        }

        /// Read each frame's end from `source` from the next frame on. A
        /// pre-encoded ring encodes its first sentinel here, off the frame's
        /// path; any other drops a held one uncommitted.
        pub fn set_source(&mut self, source: GpuEndSource) {
            self.source = source;
            self.hold_next();
        }

        /// Where each frame's end comes from.
        pub const fn source(&self) -> GpuEndSource {
            self.source
        }

        /// Make the frame's sync word, a zeroed 4-byte buffer on `device`,
        /// and copy it in every sentinel from now on. Each frame writes it
        /// last with its own value, [`sync_value`] of its frame id: after
        /// its last pass, in the encoder's last copy (`copy_buffer_to_buffer`
        /// from a buffer holding that value), or in that pass, as a 1-pixel
        /// draw whose fragment stage stores the value to it. The copy reads
        /// what that write left, and Metal's hazard tracking (on for this
        /// buffer, and the default for wgpu-hal's) starts the copy only after
        /// the encoder that wrote it: the sentinel ends after the frame's
        /// last write, where an empty sentinel may end while the frame still
        /// runs.
        ///
        /// Each sentinel copies the word into a slot of its own, and its
        /// read checks that the slot holds its frame's value. A frame that
        /// does not write the word, or writes another value, gives no sample
        /// (counted, [`Self::wrong_words`]): its sentinel did not wait for
        /// the frame, and a copy is real GPU work that may end before the
        /// frame does (the stand-in test's unrelated-copy control: 39 of 40
        /// frames, a median 0.6 ms early). So does an untagged frame (no
        /// frame id), whose value is unknown.
        ///
        /// Returns the word as a storage and copy-destination buffer for the
        /// frame to write; the ring holds the Metal buffer, so dropping or
        /// destroying the returned one does not free what the copy reads.
        /// `None`, and no copy, when the device or the queue is not Metal. A
        /// second call replaces the word (and a held sentinel); a sentinel
        /// in flight that copied the old word gives no sample.
        ///
        /// The copy is outside wgpu: wgpu-hal inserts no barriers on Metal,
        /// so Metal alone orders the frame's write and the copy's read.
        pub fn sync_word(&mut self, device: &wgpu::Device) -> Option<wgpu::Buffer> {
            self.queue.as_ref()?;
            // SAFETY: `as_hal` asks that the raw device is not destroyed;
            // it is only retained and asked for two buffers.
            let raw_device = unsafe { device.as_hal::<wgpu::hal::api::Metal>() }
                .map(|hal| hal.raw_device().clone())?;
            let (word, copy) = autoreleasepool(|_| {
                Some((
                    zeroed_words(&raw_device, 1)?,
                    zeroed_words(&raw_device, SYNC_SLOTS)?,
                ))
            })?;
            // SAFETY: `word` was made on this device's raw Metal device, is
            // `SYNC_WORD_SIZE` bytes as the descriptor says, and is
            // initialised (zeroed above). The descriptor's usages need no
            // Metal option at creation: wgpu-hal makes such a buffer with
            // default hazard tracking, and in private storage only because
            // it is not mapped, which this one never is. wgpu-hal 31's
            // `buffer_from_raw` takes no size: the buffer's size is the
            // descriptor's, `SYNC_WORD_SIZE`, the raw buffer's length.
            let buffer = unsafe {
                device.create_buffer_from_hal::<wgpu::hal::api::Metal>(
                    wgpu::hal::metal::Device::buffer_from_raw(word.clone()),
                    &wgpu::BufferDescriptor {
                        label: Some("kui-sync-word"),
                        size: SYNC_WORD_SIZE,
                        usage: wgpu::BufferUsages::STORAGE
                            | wgpu::BufferUsages::COPY_SRC
                            | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    },
                )
            };
            self.words = self.words.wrapping_add(1);
            let slots = copy.contents().cast::<u32>();
            self.sync = Some(SyncWord {
                word,
                copy,
                slots,
                id: self.words,
            });
            self.hold_next();
            Some(buffer)
        }

        /// The value frame `frame_id` writes to the sync word
        /// ([`Self::sync_word`]).
        #[inline]
        pub const fn sync_value(frame_id: u64) -> u32 {
            sync_value(frame_id)
        }

        /// The host time now (ns). Read right after a frame's submit returns.
        #[inline]
        pub fn submit_returned() -> u64 {
            host_now_ns()
        }

        /// Right before the frame's submit, on the thread that submits: a
        /// [`GpuEndSource::FrameEnd`] ring on a Metal queue asks wgpu-core
        /// to collect the command buffers the submit records. Two
        /// thread-local writes.
        #[inline]
        pub fn before_submit(&self) {
            if self.takes_frame_ends() {
                frame_end::arm();
            }
        }

        /// A [`GpuEndSource::FrameEnd`] ring on a Metal queue: it arms
        /// before each submit and takes the frame's buffers after it. A
        /// ring with no Metal queue reads nothing, so it neither arms nor
        /// takes (an armed thread left untaken would keep collecting).
        #[inline]
        fn takes_frame_ends(&self) -> bool {
            self.source == GpuEndSource::FrameEnd && self.queue.is_some()
        }

        /// Right after frame `frame_id`'s submit returned at
        /// `submitted_ns`: take every buffer the frame's submit recorded
        /// ([`GpuEndSource::FrameEnd`]), or commit the held sentinel
        /// ([`GpuEndSource::PreEncodedSentinel`]), or encode and commit one,
        /// and keep it in flight. A frame-end frame that handed nothing over
        /// (a submit off this thread, a failed one, or one that recorded
        /// nothing) gets no sample, never a sentinel: an empty one is not
        /// promised to end after the frame ([`Self::frame_end_misses`]). A
        /// ring with no Metal queue does nothing here, and counts nothing.
        /// Nothing is read here, unless the ring is full: the GPU is then
        /// [`IN_FLIGHT`] frames behind, and the ring reads first so that
        /// this frame still gets an entry once one finished. Still full, the
        /// frame gets none, and a held sentinel stays held. A paced frame
        /// calls it before its present call's hold; any other frame after
        /// its present call.
        pub fn commit_after_submit(&mut self, frame_id: Option<u64>, submitted_ns: u64) {
            self.newest = None;
            self.done.clear();
            self.pushed = false;
            // No queue: nothing was armed, and no frame end can be read.
            if self.queue.is_none() {
                return;
            }
            // Taken first, so the thread's slot never keeps them.
            let frame = self.takes_frame_ends().then(|| {
                let mut ends = self.spare.pop().unwrap_or_default();
                frame_end::take(&mut ends);
                ends
            });
            if let Some(ends) = &frame
                && ends.is_empty()
            {
                self.missed(frame_id);
            }
            if self.in_flight.len() == IN_FLIGHT {
                self.read_finished(IN_FLIGHT);
                if self.in_flight.len() == IN_FLIGHT {
                    self.recycle(frame);
                    return;
                }
            }
            let (ends, check) = match frame {
                Some(ends) if ends.is_empty() => {
                    self.recycle(Some(ends));
                    return;
                }
                Some(ends) => (Ends::Frame(ends), None),
                None => {
                    let Some(held) = self.held.take().or_else(|| self.encode_held()) else {
                        return;
                    };
                    // Read before the commit, asserted after it: an enqueued
                    // buffer dropped uncommitted would block the queue.
                    let status = cfg!(debug_assertions).then(|| held.buffer.status());
                    autoreleasepool(|_| held.buffer.commit());
                    debug_assert!(
                        status.is_none_or(|status| status == MTLCommandBufferStatus::NotEnqueued),
                        "a sentinel is never enqueued before its commit: {status:?}"
                    );
                    (Ends::One(held.buffer), held.check)
                }
            };
            self.in_flight.push_back(Sentinel {
                ends,
                frame_id,
                submitted_ns,
                check,
            });
            self.pushed = true;
        }

        /// After the frame's present call: read the entries of earlier
        /// frames that finished, oldest first, and release them; then a
        /// pre-encoded ring encodes the next frame's sentinel. Returns what
        /// the ring knows of the GPU's time ([`GpuCostSample`]);
        /// [`Self::newest_tagged`] names the newest frame the reads found.
        /// This frame's own entry is read by a later frame, so a frame's
        /// cost arrives one to [`IN_FLIGHT`] frames later, as before the
        /// split.
        pub fn after_present_call(&mut self) -> GpuCostSample {
            let earlier = self.in_flight.len() - usize::from(self.pushed);
            self.read_finished(earlier);
            // Only an earlier entry still waiting says the GPU is behind.
            let waiting = self.in_flight.len() > usize::from(self.pushed);
            let cost = self.age.observe(self.newest, waiting);
            if self.held.is_none() {
                self.hold_next();
            }
            cost
        }

        /// The newest frame-tagged cost the last frame's reads found.
        #[inline]
        pub fn newest_tagged(&self) -> Option<FrameGpuCost> {
            self.done.newest()
        }

        /// Every frame-tagged cost the last frame's reads found, oldest
        /// first.
        #[inline]
        pub const fn done(&self) -> &GpuDone {
            &self.done
        }

        /// Frames read without a sample so far, by cause.
        #[inline]
        pub const fn dropped(&self) -> GpuEndDropped {
            self.dropped
        }

        /// The frames read with a late start so far, and those over
        /// [`super::LATE_START_OVER`] (`metrics` and
        /// [`GpuEndSource::FrameEnd`] only).
        #[inline]
        pub const fn late_starts(&self) -> GpuLateStarts {
            self.late_starts
        }

        /// [`GpuEndSource::FrameEnd`] frames whose submit handed no buffer
        /// over, and so gave no sample.
        #[inline]
        pub const fn frame_end_misses(&self) -> u64 {
            self.dropped.frame_end_misses
        }

        /// Sync-word sentinels that did not copy their frame's value
        /// ([`Self::sync_word`]), and so gave no sample.
        #[inline]
        pub const fn wrong_words(&self) -> u64 {
            self.dropped.wrong_words
        }

        /// A frame-end frame handed nothing over. Warns at the 1st, 2nd,
        /// 4th, 8th... miss, so that a surface that keeps missing (its
        /// submit left the frame thread) keeps saying so, at a line per
        /// doubling and no cost to a frame that hands its buffers over.
        #[cold]
        fn missed(&mut self, frame_id: Option<u64>) {
            self.dropped.frame_end_misses += 1;
            let misses = self.dropped.frame_end_misses;
            if misses.is_power_of_two() {
                warn!(
                    ?frame_id,
                    misses,
                    "the frame's submit handed no command buffer over (FrameEnd): no GPU \
                     sample for it; is the submit on the frame thread, and is kui-host's \
                     wgpu-frame-end feature on?"
                );
            }
        }

        /// Hand an emptied vector of frame ends back for the next capture.
        fn recycle(&mut self, ends: Option<Vec<CommandBuffer>>) {
            if let Some(mut ends) = ends {
                ends.clear();
                if self.spare.len() < self.spare.capacity() {
                    self.spare.push(ends);
                }
            }
        }

        /// A pre-encoded ring's next sentinel, encoded now; any other ring
        /// holds none. A held one is dropped uncommitted first.
        fn hold_next(&mut self) {
            self.held = None;
            if self.source == GpuEndSource::PreEncodedSentinel {
                self.held = self.encode_held();
            }
        }

        /// A sentinel, encoded and not committed: with a sync word, into a
        /// slot no entry in flight uses, zeroed first.
        fn encode_held(&self) -> Option<Held> {
            let queue = self.queue.as_ref()?;
            let check = self.sync.as_ref().map(|sync| {
                let slot = (0..SYNC_SLOTS)
                    .find(|&slot| {
                        self.in_flight
                            .iter()
                            .all(|sentinel| sentinel.check.is_none_or(|check| check.slot != slot))
                    })
                    .expect("more slots than entries in flight");
                sync.clear(slot);
                (sync, slot)
            });
            let buffer = encode_sentinel(queue, check)?;
            Some(Held {
                buffer,
                check: check.map(|(sync, slot)| Check {
                    word: sync.id,
                    slot,
                }),
            })
        }

        /// Pop up to `limit` finished entries, oldest first, keeping the
        /// newest cost. One that errored, read no end time, or copied the
        /// wrong word is dropped without a sample, and counted.
        fn read_finished(&mut self, limit: usize) {
            for _ in 0..limit {
                let Some(finished) = self.read_front() else {
                    break;
                };
                self.note(finished);
                if let Some(Sentinel {
                    ends: Ends::Frame(ends),
                    ..
                }) = self.in_flight.pop_front()
                {
                    self.recycle(Some(ends));
                }
            }
        }

        /// The oldest entry's reading once every buffer in it has finished
        /// (its end is their latest end); `None` while one runs or when none
        /// is in flight.
        fn read_front(&self) -> Option<Finished> {
            let sentinel = self.in_flight.front()?;
            // The frame's own buffers' earliest start (a sentinel's start
            // says nothing about the frame's).
            let read_start = READ_LATE_START && matches!(sentinel.ends, Ends::Frame(_));
            // Newest first: the likeliest still to run.
            let (end_ns, start_ns) = match read_buffers(
                sentinel.ends.buffers().iter().rev(),
                |buffer| buffer.status(),
                |buffer| secs_to_host_ns(buffer.GPUEndTime()),
                read_start
                    .then_some(|buffer: &&CommandBuffer| secs_to_host_ns(buffer.GPUStartTime())),
            ) {
                Buffers::Running => return None,
                Buffers::Errored => return Some(Finished::Errored),
                Buffers::Completed { stamped: false, .. } => return Some(Finished::Unstamped),
                Buffers::Completed {
                    end_ns, start_ns, ..
                } => (end_ns, start_ns),
            };
            if let Some(check) = sentinel.check {
                let Some(sync) = self.sync.as_ref().filter(|sync| sync.id == check.word) else {
                    return Some(Finished::Errored);
                };
                let expected = sentinel
                    .frame_id
                    .map(sync_value)
                    .filter(|&value| value != 0);
                if expected != Some(sync.copied(check.slot)) {
                    return Some(Finished::WrongWord);
                }
            }
            Some(Finished::Ended(
                sentinel.frame_id,
                Duration::from_nanos(end_ns.saturating_sub(sentinel.submitted_ns)),
                late_start(start_ns, sentinel.submitted_ns),
            ))
        }

        fn note(&mut self, finished: Finished) {
            match finished {
                Finished::Ended(frame_id, cost, late_start) => {
                    self.newest = Some(cost);
                    if let Some(late_start) = late_start {
                        self.late_starts.note(late_start);
                    }
                    if let Some(frame_id) = frame_id {
                        self.done.push(FrameGpuCost {
                            frame_id,
                            cost,
                            late_start,
                        });
                    }
                }
                Finished::Unstamped => self.dropped.unstamped += 1,
                Finished::Errored => self.dropped.errored += 1,
                Finished::WrongWord => self.dropped.wrong_words += 1,
            }
        }
    }

    /// One buffer of an entry in flight, for tests: its label, GPU start
    /// and end (host ns; `None` until it completed), and its address.
    #[cfg(test)]
    #[derive(Clone, Debug)]
    #[cfg_attr(
        not(feature = "wgpu-frame-end"),
        expect(dead_code, reason = "label and times are read by the frame-end tests")
    )]
    pub(crate) struct BufferTimes {
        pub label: Option<String>,
        pub times: Option<(u64, u64)>,
        pub ptr: *const ProtocolObject<dyn MTLCommandBuffer>,
    }

    /// In tests only: a planted break that enqueues the held sentinel would
    /// otherwise leave it uncommitted when a failing test unwinds, and the
    /// queue's teardown would then wait for it forever; committing it turns
    /// the hang into the test's failure.
    #[cfg(test)]
    impl Drop for GpuCompletion {
        fn drop(&mut self) {
            self.commit_enqueued_held();
        }
    }

    /// Test hooks.
    #[cfg(test)]
    impl GpuCompletion {
        /// [`Self::commit_after_submit`] then [`Self::after_present_call`]:
        /// a frame whose present call has returned, as before F-249's split.
        pub(crate) fn after_present(
            &mut self,
            frame_id: Option<u64>,
            submitted_ns: u64,
        ) -> GpuCostSample {
            self.commit_after_submit(frame_id, submitted_ns);
            self.after_present_call()
        }

        /// Fail with each errored buffer in flight's error
        /// ([`crate::graphics::gpu_wait::buffer_error`]): a test reads its
        /// buffers' times once settled, and an errored one has none.
        ///
        /// # Panics
        ///
        /// When a buffer in flight ended in error.
        pub(crate) fn assert_no_errors(&self, what: &str) {
            let errors: Vec<String> = self
                .in_flight
                .iter()
                .flat_map(|sentinel| sentinel.ends.buffers().iter())
                .filter(|buffer| buffer.status() == MTLCommandBufferStatus::Error)
                .map(|buffer| crate::graphics::gpu_wait::buffer_error(buffer))
                .collect();
            assert!(errors.is_empty(), "{what}: a buffer errored: {errors:?}");
        }

        /// Whether every buffer in flight has finished.
        pub(crate) fn settled(&self) -> bool {
            self.in_flight.iter().all(|sentinel| {
                sentinel.ends.buffers().iter().all(|buffer| {
                    let status = buffer.status();
                    status == MTLCommandBufferStatus::Completed
                        || status == MTLCommandBufferStatus::Error
                })
            })
        }

        /// Entries in flight.
        pub(crate) fn in_flight(&self) -> usize {
            self.in_flight.len()
        }

        /// Enqueue a command buffer on the ring's queue without committing
        /// it. `None` when the queue is not Metal.
        pub(crate) fn hold_queue(&self) -> Option<QueueHold> {
            let queue = self.queue.as_ref()?;
            autoreleasepool(|_| {
                let buffer = queue.commandBuffer()?;
                buffer.enqueue();
                Some(QueueHold(buffer))
            })
        }

        /// A ring on a queue that is not Metal: it commits nothing.
        pub(crate) fn without_queue() -> Self {
            Self::on(None)
        }

        /// Note an entry read without a sample as its read would: one
        /// whose buffers completed with a 0 end (`unstamped`), else one
        /// that errored. No headless queue produces either.
        pub(crate) fn note_unread(&mut self, unstamped: bool) {
            self.note(if unstamped {
                Finished::Unstamped
            } else {
                Finished::Errored
            });
        }

        /// The cost each entry in flight measured, oldest first (its
        /// buffers' latest end); `None` for one not completed.
        pub(crate) fn costs_in_flight(&self) -> Vec<Option<Duration>> {
            self.times_in_flight()
                .iter()
                .zip(&self.in_flight)
                .map(|(times, sentinel)| {
                    times.map(|(_, end)| {
                        Duration::from_nanos(end.saturating_sub(sentinel.submitted_ns))
                    })
                })
                .collect()
        }

        /// Each entry in flight's GPU start and end (host ns: its buffers'
        /// earliest start and latest end), oldest first; `None` for one
        /// with a buffer not completed.
        pub(crate) fn times_in_flight(&self) -> Vec<Option<(u64, u64)>> {
            self.in_flight
                .iter()
                .map(|sentinel| {
                    sentinel.ends.buffers().iter().try_fold(
                        (u64::MAX, 0),
                        |(start, end), buffer| {
                            (buffer.status() == MTLCommandBufferStatus::Completed).then(|| {
                                (
                                    start.min(secs_to_host_ns(buffer.GPUStartTime())),
                                    end.max(secs_to_host_ns(buffer.GPUEndTime())),
                                )
                            })
                        },
                    )
                })
                .collect()
        }

        /// Whether the newest entry in flight holds `buffer` itself.
        pub(crate) fn newest_holds(&self, buffer: &ProtocolObject<dyn MTLCommandBuffer>) -> bool {
            self.newest_buffers()
                .iter()
                .any(|newest| newest.ptr == std::ptr::from_ref(buffer))
        }

        /// The newest entry in flight's buffers, in the order they were
        /// handed over.
        pub(crate) fn newest_buffers(&self) -> Vec<BufferTimes> {
            let Some(sentinel) = self.in_flight.back() else {
                return Vec::new();
            };
            sentinel
                .ends
                .buffers()
                .iter()
                .map(|buffer| BufferTimes {
                    // Read checked, as every NSString kui-host reads.
                    label: buffer
                        .label()
                        .and_then(|label| crate::ns_string::utf8_of(&label, str::to_owned)),
                    times: (buffer.status() == MTLCommandBufferStatus::Completed).then(|| {
                        (
                            secs_to_host_ns(buffer.GPUStartTime()),
                            secs_to_host_ns(buffer.GPUEndTime()),
                        )
                    }),
                    ptr: Retained::as_ptr(buffer),
                })
                .collect()
        }

        /// The held sentinel's status; `None` when none is held.
        pub(crate) fn held_status(&self) -> Option<MTLCommandBufferStatus> {
            self.held.as_ref().map(|held| held.buffer.status())
        }

        /// Commit the held sentinel if something enqueued it, which the
        /// ring never does: an enqueued buffer left uncommitted blocks its
        /// queue, and wgpu's queue waits for idle when it drops, so a test
        /// of a broken ring would hang instead of failing.
        pub(crate) fn commit_enqueued_held(&mut self) {
            if self
                .held
                .as_ref()
                .is_some_and(|held| held.buffer.status() != MTLCommandBufferStatus::NotEnqueued)
                && let Some(held) = self.held.take()
            {
                autoreleasepool(|_| held.buffer.commit());
            }
        }

        /// The sync word's Metal buffer, for a test's raw-Metal frame to
        /// write.
        pub(crate) fn sync_word_raw(&self) -> Option<&ProtocolObject<dyn MTLBuffer>> {
            self.sync.as_ref().map(|sync| &*sync.word)
        }

        /// The word the newest entry in flight copied, or `None` without a
        /// sync word or such an entry (read only once it has settled).
        pub(crate) fn copied_word(&self) -> Option<u32> {
            let sync = self.sync.as_ref()?;
            let check = self.in_flight.back()?.check?;
            Some(sync.copied(check.slot))
        }

        /// Zero every slot of the ring's copy that no sentinel in flight or
        /// held copies into, so that a test can tell a fresh copy from an
        /// old one (with every sentinel settled). The ring zeroes each slot
        /// itself before its sentinel's commit; an unread entry's slot is
        /// left alone.
        pub(crate) fn clear_copied_word(&self) {
            let Some(sync) = &self.sync else {
                return;
            };
            let used = |slot: usize| {
                self.in_flight
                    .iter()
                    .filter_map(|sentinel| sentinel.check)
                    .chain(self.held.as_ref().and_then(|held| held.check))
                    .any(|check| check.slot == slot)
            };
            (0..SYNC_SLOTS)
                .filter(|&slot| !used(slot))
                .for_each(|slot| sync.clear(slot));
        }

        /// The ring's part of a paced frame before F-249, timed in parts
        /// (F-249's Gate 0): read every finished sentinel and release it,
        /// then encode and commit this frame's, all before the hold. A
        /// [`GpuEndSource::Sentinel`] ring only. Its reads check the word
        /// as today's do; the pre-F-249 ring's did not.
        pub(crate) fn legacy_after_present_timed(
            &mut self,
            frame_id: Option<u64>,
            submitted_ns: u64,
        ) -> LegacySplit {
            use std::time::Instant;

            let start = Instant::now();
            self.newest = None;
            self.done.clear();
            let (mut reads, mut releases) = (Duration::ZERO, Duration::ZERO);
            loop {
                let read_at = Instant::now();
                let front = self.read_front();
                reads += read_at.elapsed();
                let Some(finished) = front else {
                    break;
                };
                self.note(finished);
                let release_at = Instant::now();
                self.in_flight.pop_front();
                releases += release_at.elapsed();
            }
            let waiting = !self.in_flight.is_empty();
            let _ = self.age.observe(self.newest, waiting);
            let commit_at = Instant::now();
            if let Some(held) = (self.in_flight.len() < IN_FLIGHT)
                .then(|| self.encode_held())
                .flatten()
            {
                autoreleasepool(|_| held.buffer.commit());
                self.in_flight.push_back(Sentinel {
                    ends: Ends::One(held.buffer),
                    frame_id,
                    submitted_ns,
                    check: held.check,
                });
            }
            let commit = commit_at.elapsed();
            LegacySplit {
                total: start.elapsed(),
                reads,
                releases,
                commit,
            }
        }
    }

    /// The parts of the ring's pre-F-249 paced-frame work (tests).
    #[cfg(test)]
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct LegacySplit {
        /// All of it, as the frame's path paid it.
        pub total: Duration,
        /// The `status` (and `GPUEndTime`) reads.
        pub reads: Duration,
        /// Releasing the finished sentinels.
        pub releases: Duration,
        /// Encoding and committing the frame's sentinel.
        pub commit: Duration,
    }

    /// A command buffer enqueued and not committed. Metal schedules a
    /// queue's buffers in the order they were enqueued, so nothing committed
    /// after it is scheduled until it is committed, which dropping it does
    /// (tests).
    #[cfg(test)]
    pub(crate) struct QueueHold(CommandBuffer);

    #[cfg(test)]
    impl Drop for QueueHold {
        fn drop(&mut self) {
            self.0.commit();
        }
    }

    /// Encode one sentinel on wgpu's raw queue, never enqueued or committed:
    /// empty, or, with `copy`, one 4-byte blit copy of the sync word into
    /// slot `copy.1` of the ring's copy. `None` when Metal gives no buffer
    /// or no blit encoder; an encoder-less buffer is then dropped
    /// uncommitted, which Metal allows (wgpu-hal's `discard_encoding` does
    /// the same).
    ///
    /// An empty buffer records no resource, and wgpu-hal commits its own
    /// internal buffers on this queue the same way
    /// (`wgpu-hal-31.0.1/src/metal/mod.rs:667-669`). The copy records only
    /// the ring's two buffers: it reads the word, which the frame writes
    /// through wgpu, and writes the copy, which only the ring touches; the
    /// buffer retains them until it completes (Metal's default). As in
    /// wgpu-hal, the messages run inside an autorelease pool; the buffer
    /// returned is retained, so it outlives the pool.
    fn encode_sentinel(
        queue: &ProtocolObject<dyn MTLCommandQueue>,
        copy: Option<(&SyncWord, usize)>,
    ) -> Option<CommandBuffer> {
        autoreleasepool(|_| {
            let buffer = queue.commandBuffer()?;
            if let Some((sync, slot)) = copy {
                let blit = buffer.blitCommandEncoder()?;
                // SAFETY: the word is `SYNC_WORD_SIZE` bytes and the copy
                // `SYNC_SLOTS` words, `slot` among them; the ring and then
                // this buffer keep both alive.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                        &sync.word,
                        0,
                        &sync.copy,
                        slot * SYNC_WORD_SIZE as usize,
                        SYNC_WORD_SIZE as usize,
                    );
                }
                blit.endEncoding();
            }
            Some(buffer)
        })
    }

    /// `words` zeroed shared 4-byte words, hazard tracked.
    fn zeroed_words(
        device: &ProtocolObject<dyn MTLDevice>,
        words: usize,
    ) -> Option<Retained<ProtocolObject<dyn MTLBuffer>>> {
        let buffer = device.newBufferWithLength_options(
            words * SYNC_WORD_SIZE as usize,
            MTLResourceOptions::StorageModeShared | MTLResourceOptions::HazardTrackingModeTracked,
        )?;
        // SAFETY: a new shared buffer of `words` words, page aligned, that
        // no GPU work uses yet.
        unsafe { buffer.contents().cast::<u32>().write_bytes(0, words) };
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

    /// Nothing is read off macOS, whatever the source.
    pub const fn set_source(&mut self, _source: GpuEndSource) {}

    /// [`GpuEndSource::DEFAULT`] whatever was set, which off macOS is the
    /// sentinel: never the frame's own end, which only Metal hands over.
    /// Nothing is measured here.
    pub const fn source(&self) -> GpuEndSource {
        GpuEndSource::DEFAULT
    }

    #[inline]
    pub const fn sync_value(frame_id: u64) -> u32 {
        sync_value(frame_id)
    }

    #[inline]
    pub const fn submit_returned() -> u64 {
        0
    }

    #[inline]
    pub const fn before_submit(&self) {}

    pub const fn commit_after_submit(&mut self, _frame_id: Option<u64>, _submitted_ns: u64) {}

    pub const fn after_present_call(&mut self) -> GpuCostSample {
        GpuCostSample::Unmeasured
    }

    pub const fn newest_tagged(&self) -> Option<FrameGpuCost> {
        None
    }

    pub const fn done(&self) -> &GpuDone {
        &GpuDone::EMPTY
    }

    pub const fn dropped(&self) -> GpuEndDropped {
        GpuEndDropped {
            frame_end_misses: 0,
            wrong_words: 0,
            unstamped: 0,
            errored: 0,
        }
    }

    pub const fn frame_end_misses(&self) -> u64 {
        0
    }

    pub const fn late_starts(&self) -> GpuLateStarts {
        GpuLateStarts { read: 0, over: 0 }
    }

    pub const fn wrong_words(&self) -> u64 {
        0
    }

    pub const fn sync_word(&mut self, _device: &wgpu::Device) -> Option<wgpu::Buffer> {
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    #[cfg(target_os = "macos")]
    use kui_frame::vsync::macos::host_time::host_now_ns;

    use super::*;
    // The headless Metal tests run one at a time, and one at a time with
    // every other kui-host test that opens a Metal device (F-255), so that
    // one's device and polling do not land inside another's fence readings.
    #[cfg(target_os = "macos")]
    use crate::graphics::METAL_DEVICE;

    /// The sentinel against a raw-Metal stand-in frame's own GPU end (F-11).
    #[cfg(target_os = "macos")]
    mod stand_in;

    /// Each [`GpuEndSource`] against the stand-in frames' own GPU ends, and
    /// the probe that times them (F-249).
    #[cfg(target_os = "macos")]
    mod gpu_end;

    /// The product's GPU-end source (F-253): with KUI's wgpu-core patch on
    /// macOS, the frame's own command buffers, which a new ring reads.
    #[cfg(all(target_os = "macos", feature = "wgpu-frame-end"))]
    #[test]
    fn with_the_patch_a_new_ring_reads_the_frames_own_end() {
        assert_eq!(GpuEndSource::DEFAULT, GpuEndSource::FrameEnd);
        assert_eq!(GpuEndSource::default(), GpuEndSource::FrameEnd);
        assert_eq!(
            GpuCompletion::without_queue().source(),
            GpuEndSource::FrameEnd,
            "a new ring's source"
        );
    }

    /// Without the patch (feature `wgpu-frame-end` off) wgpu-core hands no
    /// buffer over, and off macOS nothing is measured: the default is the
    /// sentinel there, and a new ring reports it.
    #[cfg(not(all(target_os = "macos", feature = "wgpu-frame-end")))]
    #[test]
    fn without_the_patch_a_new_ring_reads_a_sentinel() {
        assert_eq!(GpuEndSource::DEFAULT, GpuEndSource::Sentinel);
        assert_eq!(GpuEndSource::default(), GpuEndSource::Sentinel);
        #[cfg(target_os = "macos")]
        assert_eq!(
            GpuCompletion::without_queue().source(),
            GpuEndSource::Sentinel,
            "a new ring's source"
        );
        #[cfg(not(target_os = "macos"))]
        {
            let mut ring = GpuCompletion;
            assert_eq!(ring.source(), GpuEndSource::Sentinel, "a new ring's source");
            ring.set_source(GpuEndSource::FrameEnd);
            assert_eq!(
                ring.source(),
                GpuEndSource::Sentinel,
                "off macOS no frame's own end is read, whatever was set"
            );
        }
    }

    /// A poll keeps every frame it finds done, oldest first; past
    /// [`IN_FLIGHT`] (which no poll reads) the oldest is dropped, and the
    /// next poll's clear empties it.
    #[test]
    fn the_done_frames_keep_the_newest_in_flight() {
        let cost = |frame_id: u64| FrameGpuCost {
            frame_id,
            cost: Duration::from_micros(frame_id),
            late_start: None,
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
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _gpu = crate::graphics::gpu_wait::gpu_section();
        let (device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return None;
            }
        };
        let view = frame_target(&device);
        let mut ring = GpuCompletion::new(&queue);
        ring.set_source(GpuEndSource::Sentinel);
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
            crate::graphics::gpu_wait::device_idle(&device, "the frame completes");
            fence.push(Duration::from_nanos(
                host_now_ns().saturating_sub(submitted),
            ));
            // The sentinel is not wgpu's, so the poll does not wait for it.
            crate::graphics::gpu_wait::until("the sentinel completes", || ring.settled());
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
    /// signals (`wgpu-hal-31.0.1/src/metal/mod.rs:788-809`,
    /// `device.rs:2237-2260`). A sentinel that runs after the frame on the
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

    /// A ring whose queue is not Metal commits no sentinel and takes no
    /// frame's buffers, whatever its source, so nothing ever waits: it
    /// reports `Unmeasured` however long it runs, never `Stale`, and drops
    /// nothing, since nothing could be read. (A frame-end ring once counted
    /// each such frame a miss and warned that its submit had left the frame
    /// thread.) A ring whose every entry ends in `Error`, or with a 0
    /// `GPUEndTime`, empties the same way and counts each
    /// (`an_entry_read_without_a_sample_is_counted_by_its_cause`).
    #[cfg(target_os = "macos")]
    #[test]
    fn a_ring_that_commits_nothing_stays_unmeasured() {
        for source in [
            GpuEndSource::Sentinel,
            GpuEndSource::PreEncodedSentinel,
            GpuEndSource::FrameEnd,
        ] {
            let mut ring = GpuCompletion::without_queue();
            ring.set_source(source);
            for poll in 0..2 * STALE_AFTER_FRAMES {
                ring.before_submit();
                assert_eq!(
                    ring.after_present(Some(u64::from(poll)), GpuCompletion::submit_returned()),
                    GpuCostSample::Unmeasured,
                    "{source:?}, poll {poll}: nothing waits, so nothing says the GPU is behind"
                );
                assert_eq!(ring.in_flight(), 0, "{source:?}");
            }
            assert_eq!(
                ring.dropped(),
                GpuEndDropped::default(),
                "{source:?}: nothing could be read, so nothing was dropped"
            );
        }
    }

    /// An entry read without a sample is counted by its cause (F-253): one
    /// whose buffers all completed with a 0 end apart from one that
    /// errored, so that a window run can tell such losses from its reader's
    /// edges. Neither gives a sample.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_entry_read_without_a_sample_is_counted_by_its_cause() {
        let mut ring = GpuCompletion::without_queue();
        ring.note_unread(true);
        ring.note_unread(false);
        ring.note_unread(false);
        assert_eq!(
            ring.dropped(),
            GpuEndDropped {
                unstamped: 1,
                errored: 2,
                ..GpuEndDropped::default()
            }
        );
        assert!(ring.done().costs().is_empty(), "no frame's cost");
        assert_eq!(ring.after_present_call(), GpuCostSample::Unmeasured);
    }

    /// A present that names no frame still measures the GPU's time for the
    /// latch, and its cost names no frame.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_untagged_present_feeds_the_sample_and_names_no_frame() {
        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _gpu = crate::graphics::gpu_wait::gpu_section();
        let (_device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return;
            }
        };
        let mut ring = GpuCompletion::new(&queue);
        ring.set_source(GpuEndSource::Sentinel);
        let _ = ring.after_present(None, GpuCompletion::submit_returned());
        crate::graphics::gpu_wait::until("the sentinel completes", || ring.settled());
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
        // Between polls, so that the sentinels, which the hold releases
        // together, measure costs a millisecond apart.
        const FRAME_GAP: Duration = Duration::from_millis(1);

        let _device_lock = METAL_DEVICE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _gpu = crate::graphics::gpu_wait::gpu_section();
        let (_device, queue) = match metal_device() {
            Ok(pair) => pair,
            Err(reason) => {
                skip_without_metal(&reason);
                return;
            }
        };
        let mut ring = GpuCompletion::new(&queue);
        ring.set_source(GpuEndSource::Sentinel);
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
        crate::graphics::gpu_wait::until("the sentinels complete", || ring.settled());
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
                late_start: None,
            }),
            "the newest cost names its own frame"
        );
    }

    /// An entry with a buffer that ended in error gives no sample, wherever
    /// that buffer is and whatever the others read, once none runs before
    /// it; its times are never read (F-1029). Every order of up to three
    /// buffers, each completed (stamped or not), errored or running.
    #[cfg(target_os = "macos")]
    #[test]
    fn an_errored_buffer_never_feeds_a_sample() {
        use std::cell::Cell;

        use objc2_metal_03::MTLCommandBufferStatus as Status;

        use super::metal::{Buffers, read_buffers};

        /// A fake buffer: its status, end and start.
        #[derive(Clone, Copy, Debug)]
        struct Fake(Status, u64, u64);
        let kinds = [
            Fake(Status::Completed, 9_000, 4_000),
            Fake(Status::Completed, 0, 0),
            Fake(Status::Error, 7_000, 2_000),
            Fake(Status::Scheduled, 0, 0),
        ];
        let mut entries: Vec<Vec<Fake>> = Vec::new();
        for len in 1..=3 {
            for mut code in 0..kinds.len().pow(len) {
                entries.push(
                    (0..len)
                        .map(|_| {
                            let kind = kinds[code % kinds.len()];
                            code /= kinds.len();
                            kind
                        })
                        .collect(),
                );
            }
        }
        assert_eq!(entries.len(), 4 + 16 + 64);
        for entry in &entries {
            let errored_read = Cell::new(false);
            let read = |fake: &&Fake, value: u64| {
                if fake.0 == Status::Error {
                    errored_read.set(true);
                }
                value
            };
            let got = read_buffers(
                entry.iter(),
                |fake| fake.0,
                |fake| read(fake, fake.1),
                Some(|fake: &&Fake| read(fake, fake.2)),
            );
            assert!(
                !errored_read.get(),
                "an errored buffer's times were read: {entry:?}"
            );
            let first_unfinished = entry.iter().find(|fake| fake.0 != Status::Completed);
            let expected = match first_unfinished.map(|fake| fake.0) {
                Some(Status::Error) => Buffers::Errored,
                Some(_) => Buffers::Running,
                None => Buffers::Completed {
                    end_ns: entry.iter().map(|fake| fake.1).max().unwrap_or(0),
                    start_ns: entry
                        .iter()
                        .map(|fake| fake.2)
                        .filter(|&start| start != 0)
                        .min()
                        .unwrap_or(u64::MAX),
                    stamped: entry.iter().all(|fake| fake.1 != 0),
                },
            };
            assert_eq!(got, expected, "{entry:?}");
            if entry.iter().any(|fake| fake.0 == Status::Error) {
                assert!(
                    !matches!(got, Buffers::Completed { .. }),
                    "an entry with an errored buffer gave a sample: {entry:?}"
                );
            }
        }
    }

    /// A frame's late start is its buffers' earliest stamped GPU start
    /// after its submit returned, whatever order they are read in: a
    /// buffer with no stamp is skipped, none stamped is no late start, and
    /// a start inside the submit is 0.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_late_start_is_the_earliest_stamped_start_after_the_submit() {
        use super::metal::{earlier_start, late_start};
        let fold = |starts: &[u64]| {
            starts
                .iter()
                .fold(u64::MAX, |at, &start| earlier_start(at, start))
        };
        for starts in [
            [9_000, 4_000, 7_000],
            [4_000, 9_000, 7_000],
            [7_000, 9_000, 4_000],
        ] {
            assert_eq!(fold(&starts), 4_000, "{starts:?}");
        }
        assert_eq!(fold(&[0, 6_000, 0]), 6_000, "no stamp is skipped");
        assert_eq!(
            late_start(fold(&[0, 6_000]), 1_000),
            Some(Duration::from_micros(5))
        );
        assert_eq!(late_start(fold(&[0, 0]), 1_000), None, "none stamped");
        assert_eq!(late_start(fold(&[]), 1_000), None);
        assert_eq!(
            late_start(fold(&[800]), 1_000),
            Some(Duration::ZERO),
            "started inside the submit"
        );
    }

    /// A Metal test that found no device: a failure, unless
    /// `KUI_SKIP_METAL_TESTS=1` asks it to skip, which it says (as the
    /// surface tests do), so the tests cannot pass by not running.
    #[cfg(target_os = "macos")]
    pub(crate) fn skip_without_metal(reason: &str) {
        assert!(
            std::env::var_os("KUI_SKIP_METAL_TESTS").is_some_and(|skip| skip == "1"),
            "{reason}: set KUI_SKIP_METAL_TESTS=1 to skip the Metal tests"
        );
        println!("SKIPPED gpu_completion Metal test: {reason}");
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn metal_device() -> Result<(wgpu::Device, wgpu::Queue), String> {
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
            default_queue: wgpu::QueueDescriptor::default(),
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
                texture_binding_view_dimension: None,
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
