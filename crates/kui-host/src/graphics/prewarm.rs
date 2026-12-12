//! The GPU pre-warm (F-841): a few microseconds of GPU work committed just
//! before a planned frame, so that a GPU that went idle in the frame's slot
//! is awake when the frame's own work arrives.
//!
//! A paced frame leaves the GPU idle most of its slot, and the next frame's
//! work then starts late: 0.88 ms (p50) and 1.24 ms (p90) after its submit
//! returned in a presenting window (F-841 P0), all of it inside the frame's
//! G-time. A small pass committed a fraction of a millisecond before the
//! frame's submit wakes the GPU first (the F-822 probe; F-841 P1).
//!
//! Two halves, for the two threads that use them:
//!
//! - [`PrewarmEncoder`], the frame thread's: it encodes the next buffer off
//!   the frame's measured path (after the present call), into a 4-byte
//!   buffer of its own made once, so that committing it is all that is
//!   left to do.
//! - [`PrewarmSlot`], the committing thread's: it commits one buffer at a
//!   time and keeps at most one on the GPU (the cap: a buffer that finds the
//!   last one unfinished is handed back uncommitted). It reads only the
//!   last buffer's status: a finished one comes back out
//!   ([`FinishedPrewarm`]), so that reading its GPU span and releasing it
//!   run on the caller's chosen thread, not the committing one. Pre-warm
//!   buffers are never in [`super::gpu_completion::GpuCompletion`]'s books:
//!   they end no frame and carry no frame's id.
//!
//! The slot reads no clock and takes no lock. In release builds neither
//! half allocates in KUI (Metal allocates each command buffer, as it does
//! wgpu's own); in debug builds objc2's check of the fill's `NSRange`
//! argument allocates twice a fill. Which thread commits, and when,
//! belongs to the pacing hook (F-841 D2, D8). Off Metal nothing is made;
//! [`PrewarmCounts`] stays 0.

use std::time::Duration;

/// Why a planned frame went without a pre-warm (F-841 D6). A frame not
/// warmed starts late on an idle GPU, so each cause is counted, by the
/// thread that knows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unwarmed {
    /// The armed instant the frame started from was not marked as a frame
    /// start (a retry, a reading, the previous frame's call, a rest): the
    /// frame thread's count.
    NoMark,
    /// The link thread woke with less than the minimum lead left: the
    /// committing thread's.
    ShortLead,
    /// The link thread woke at or past the frame's start: the committing
    /// thread's.
    PastStart,
    /// The frame started before the pre-warm was claimed for it: the frame
    /// thread's.
    LostToFrame,
    /// No encoded buffer was ready: the frame thread's.
    NoBuffer,
}

impl Unwarmed {
    /// Every cause, in [`UnwarmedCounts`]' order.
    pub const ALL: [Self; 5] = [
        Self::NoMark,
        Self::ShortLead,
        Self::PastStart,
        Self::LostToFrame,
        Self::NoBuffer,
    ];

    const fn index(self) -> usize {
        self as usize
    }
}

/// Planned frames that went without a pre-warm, by [`Unwarmed`] cause.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UnwarmedCounts([u64; Unwarmed::ALL.len()]);

impl UnwarmedCounts {
    /// Frames that went without one for `cause`.
    #[must_use]
    pub const fn get(&self, cause: Unwarmed) -> u64 {
        self.0[cause.index()]
    }

    /// Frames that went without one, for any cause.
    #[must_use]
    pub fn total(&self) -> u64 {
        self.0.iter().sum()
    }

    /// Count one frame that went without one for `cause`.
    pub const fn note(&mut self, cause: Unwarmed) {
        self.0[cause.index()] += 1;
    }
}

/// What the pre-warm did (F-841 D6, and P3's GPU time).
///
/// Each thread keeps its own and writes only what it knows: the committing
/// thread the commits, the capped frames and its [`Unwarmed`] causes; the
/// frame thread the spans, the unread buffers, its causes and its start
/// waits. A readout adds them (`+`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrewarmCounts {
    /// Pre-warm buffers committed.
    pub committed: u64,
    /// Planned frames whose pre-warm found the last one unfinished (the
    /// cap), so committed none: the GPU still had the last one's work, so
    /// these are not [`Unwarmed`] frames.
    pub capped: u64,
    /// Finished buffers whose GPU span was read (completed and stamped).
    pub spans: u64,
    /// Their GPU spans' sum, ns.
    pub span_total_ns: u64,
    /// The longest of them, ns.
    pub span_max_ns: u64,
    /// Finished buffers that ended in error, or completed with no stamp.
    pub unread: u64,
    /// Planned frames that went without a pre-warm, by cause.
    pub unwarmed: UnwarmedCounts,
    /// Frames whose first submit waited for a pre-warm's commit to end
    /// (F-841 D8).
    pub start_waits: u64,
}

impl std::ops::Add for PrewarmCounts {
    type Output = Self;

    /// Two threads' counts together: summed, with the longer of their
    /// longest spans.
    fn add(self, other: Self) -> Self {
        let mut unwarmed = self.unwarmed;
        for (count, more) in unwarmed.0.iter_mut().zip(other.unwarmed.0) {
            *count += more;
        }
        Self {
            committed: self.committed + other.committed,
            capped: self.capped + other.capped,
            spans: self.spans + other.spans,
            span_total_ns: self.span_total_ns.saturating_add(other.span_total_ns),
            span_max_ns: self.span_max_ns.max(other.span_max_ns),
            unread: self.unread + other.unread,
            unwarmed,
            start_waits: self.start_waits + other.start_waits,
        }
    }
}

impl PrewarmCounts {
    /// Count a finished buffer's GPU span.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    fn note_span(&mut self, span: Duration) {
        let span_ns = u64::try_from(span.as_nanos()).unwrap_or(u64::MAX);
        self.spans += 1;
        self.span_total_ns = self.span_total_ns.saturating_add(span_ns);
        self.span_max_ns = self.span_max_ns.max(span_ns);
    }
}

/// The work a pre-warm buffer carries.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PrewarmWork {
    /// A blit that fills the encoder's 4-byte buffer: about 8 µs of GPU
    /// time, which wakes an idle GPU (F-841 P1's off-window read).
    #[default]
    Fill,
    /// A command buffer with no work. Metal retires it without waking the
    /// GPU (P1), so it is only a control.
    Empty,
}

#[cfg(target_os = "macos")]
pub use metal::{FinishedPrewarm, PrewarmBuffer, PrewarmEncoder, PrewarmSlot};

#[cfg(target_os = "macos")]
mod metal {
    use std::time::Duration;

    use kui_frame::vsync::macos::host_time::secs_to_host_ns;
    use objc2_06::Message;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::ProtocolObject;
    use objc2_foundation_03::NSRange;
    use objc2_metal_03::{
        MTLBlitCommandEncoder, MTLBuffer, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLCommandQueue, MTLDevice, MTLResourceOptions,
    };

    use super::{PrewarmCounts, PrewarmWork, Unwarmed};

    type CommandBuffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

    /// The encoder's own buffer, bytes.
    const WORD: usize = 4;

    /// Whether `buffer` is done on the GPU, completed or errored.
    fn finished(buffer: &ProtocolObject<dyn MTLCommandBuffer>) -> bool {
        let status = buffer.status();
        status == MTLCommandBufferStatus::Completed || status == MTLCommandBufferStatus::Error
    }

    /// A pre-warm command buffer, encoded and never yet committed. Dropping
    /// it releases a Metal buffer on the dropping thread.
    #[must_use = "a pre-warm buffer is committed, or handed back and kept"]
    pub struct PrewarmBuffer {
        buffer: CommandBuffer,
        /// The byte its fill writes (0 for an empty one).
        #[cfg(test)]
        value: u8,
    }

    // SAFETY: an encoded, uncommitted Metal command buffer may be committed
    // or released on any thread: wgpu-hal asserts the same for its own
    // (`wgpu-hal-31.0.1/src/metal/mod.rs:1466`, `unsafe impl Send for
    // CommandBuffer`; its `CommandEncoder`, which holds an uncommitted one,
    // is `Send` too, `:1452`). Nothing encodes into it after
    // `PrewarmEncoder::encode` returns it.
    // The allow: `Retained<ProtocolObject<dyn MTLCommandBuffer>>` is not
    // `Send`, so clippy's denied nursery lint fires, as on
    // `GpuCompletion`'s `Send` impl.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmBuffer {}

    impl PrewarmBuffer {
        /// The byte its fill writes into the encoder's buffer.
        #[cfg(test)]
        pub(crate) const fn value(&self) -> u8 {
            self.value
        }

        /// Its Metal status (tests).
        #[cfg(test)]
        pub(crate) fn status(&self) -> MTLCommandBufferStatus {
            self.buffer.status()
        }
    }

    /// The frame thread's half: it encodes pre-warm buffers on wgpu's own
    /// Metal queue.
    pub struct PrewarmEncoder {
        queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
        /// The 4 bytes every fill writes: private to the GPU, as P1
        /// measured, and touched by nothing else, so hazard tracking orders
        /// no frame's work behind a pre-warm.
        word: Retained<ProtocolObject<dyn MTLBuffer>>,
        work: PrewarmWork,
        /// The byte the last fill wrote.
        value: u8,
    }

    // SAFETY: the encoder holds a retained Metal queue (`Send + Sync` in
    // objc2-metal) and its own private 4-byte buffer, which objc2-metal
    // does not mark `Send` (`MTLBuffer` and `MTLResource` add no bound to
    // `NSObjectProtocol`). A Metal buffer may be retained, released and
    // encoded against on any thread, as wgpu-hal asserts for its own
    // (`unsafe impl Send for Buffer`, wgpu-hal-31.0.1
    // `src/metal/mod.rs:896`). One thread at a time encodes with it
    // (`encode` takes `&mut self`); no CPU access touches the buffer.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmEncoder {}

    impl PrewarmEncoder {
        /// An encoder of `work` on `queue`, wgpu's own Metal queue (the one
        /// the frame's buffers and the GPU-completion ring's use), with its
        /// 4-byte buffer made here, once. `None` when the queue is not Metal
        /// or Metal makes no buffer.
        #[must_use]
        pub fn new(queue: &wgpu::Queue, work: PrewarmWork) -> Option<Self> {
            // SAFETY: `as_hal` asks that the raw queue is not destroyed. The
            // encoder only retains it (one more reference, independent of the
            // guard), never destroys it, and only creates command buffers on
            // it.
            let queue = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
                .map(|hal| hal.as_raw().retain())?;
            Self::on(queue, work)
        }

        fn on(
            queue: Retained<ProtocolObject<dyn MTLCommandQueue>>,
            work: PrewarmWork,
        ) -> Option<Self> {
            // Its contents start undefined; only fills write them, and
            // nothing reads them but the tests' copy.
            let target = queue.device().newBufferWithLength_options(
                WORD,
                MTLResourceOptions::StorageModePrivate
                    | MTLResourceOptions::HazardTrackingModeTracked,
            )?;
            Some(Self {
                queue,
                word: target,
                work,
                value: 0,
            })
        }

        /// What its buffers carry.
        #[must_use]
        pub const fn work(&self) -> PrewarmWork {
            self.work
        }

        /// The next pre-warm buffer, encoded and not committed. `None` when
        /// Metal gives no buffer or no blit encoder; an encoder-less buffer
        /// is then dropped uncommitted, which Metal allows.
        pub fn encode(&mut self) -> Option<PrewarmBuffer> {
            let value = match self.work {
                PrewarmWork::Fill => self.value.wrapping_add(1).max(1),
                PrewarmWork::Empty => 0,
            };
            let buffer = autoreleasepool(|_| {
                let buffer = self.queue.commandBuffer()?;
                if self.work == PrewarmWork::Fill {
                    let blit = buffer.blitCommandEncoder()?;
                    blit.fillBuffer_range_value(&self.word, NSRange::new(0, WORD), value);
                    blit.endEncoding();
                }
                Some(buffer)
            })?;
            self.value = value;
            Some(PrewarmBuffer {
                buffer,
                #[cfg(test)]
                value,
            })
        }

        /// The 4 bytes of its buffer, copied out by a blit committed after
        /// every pre-warm before it and waited on (tests).
        #[cfg(test)]
        pub(crate) fn word(&self) -> [u8; WORD] {
            autoreleasepool(|_| {
                let readback = self
                    .queue
                    .device()
                    .newBufferWithLength_options(WORD, MTLResourceOptions::StorageModeShared)
                    .expect("a readback buffer");
                let buffer = self.queue.commandBuffer().expect("a command buffer");
                let blit = buffer.blitCommandEncoder().expect("a blit encoder");
                // SAFETY: both buffers hold `WORD` bytes; the copy stays
                // inside them.
                unsafe {
                    blit.copyFromBuffer_sourceOffset_toBuffer_destinationOffset_size(
                        &self.word, 0, &readback, 0, WORD,
                    );
                }
                blit.endEncoding();
                buffer.commit();
                buffer.waitUntilCompleted();
                // SAFETY: a shared buffer of `WORD` bytes (a `u32`; Metal's
                // contents are page-aligned), written by the copy, which has
                // completed.
                unsafe { readback.contents().cast::<u32>().read_volatile() }.to_ne_bytes()
            })
        }

        /// Fill its buffer with `byte` and wait for the fill (tests): an
        /// empty encoder's buffer then holds a byte its own work never
        /// writes.
        #[cfg(test)]
        pub(crate) fn set_word(&self, byte: u8) {
            autoreleasepool(|_| {
                let buffer = self.queue.commandBuffer().expect("a command buffer");
                let blit = buffer.blitCommandEncoder().expect("a blit encoder");
                blit.fillBuffer_range_value(&self.word, NSRange::new(0, WORD), byte);
                blit.endEncoding();
                buffer.commit();
                buffer.waitUntilCompleted();
            });
        }
    }

    /// A pre-warm the GPU has finished, taken out of the slot.
    ///
    /// Reading its GPU span and releasing it (Metal's dealloc) happen where
    /// the caller takes it, off the committing thread. Dropping it unread
    /// releases it on the dropping thread, uncounted.
    #[must_use = "a finished pre-warm is read where it belongs (`FinishedPrewarm::read`)"]
    pub struct FinishedPrewarm(CommandBuffer);

    // SAFETY: a finished Metal command buffer may be queried and released
    // on any thread (wgpu-hal, as for `PrewarmBuffer`); the slot handed it
    // out and keeps no reference.
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for FinishedPrewarm {}

    impl FinishedPrewarm {
        /// Count its GPU span into `counts`, or count it unread (an error,
        /// or no stamp), and release it.
        pub fn read(self, counts: &mut PrewarmCounts) {
            let buffer = self.0;
            if buffer.status() == MTLCommandBufferStatus::Completed {
                // 0 means the stamp has not reached the CPU yet; `status`
                // says it has, so a 0 is counted unread, not waited on.
                let start = secs_to_host_ns(buffer.GPUStartTime());
                let end = secs_to_host_ns(buffer.GPUEndTime());
                if start != 0 && end >= start {
                    counts.note_span(Duration::from_nanos(end - start));
                    return;
                }
            }
            counts.unread += 1;
        }
    }

    /// The committing thread's half: one pre-warm on the GPU at most.
    #[derive(Default)]
    pub struct PrewarmSlot {
        /// The last committed buffer, until it is taken out finished.
        last: Option<CommandBuffer>,
        counts: PrewarmCounts,
    }

    // SAFETY: the slot owns at most one committed Metal command buffer,
    // whose `status` it reads, and which it hands out or releases. Metal
    // command buffers may be queried and released on any thread (wgpu-hal,
    // as for `PrewarmBuffer`).
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmSlot {}

    impl PrewarmSlot {
        /// An empty slot.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Commit `buffer`, unless the last pre-warm is unfinished. Only the
        /// last one's status is read: when it has finished it comes back
        /// out, for the caller to read and release
        /// ([`FinishedPrewarm::read`]). No clock is read; the caller has
        /// the time. What it returns is the caller's to move off the
        /// committing thread: dropping it there releases a Metal buffer
        /// there.
        ///
        /// # Errors
        ///
        /// `buffer` itself, uncommitted, when the last pre-warm is still on
        /// the GPU (the cap), counted in [`PrewarmCounts::capped`].
        pub fn commit(
            &mut self,
            buffer: PrewarmBuffer,
        ) -> Result<Option<FinishedPrewarm>, PrewarmBuffer> {
            if self.last.as_deref().is_some_and(|last| !finished(last)) {
                self.counts.capped += 1;
                return Err(buffer);
            }
            let done = self.last.take().map(FinishedPrewarm);
            autoreleasepool(|_| buffer.buffer.commit());
            self.last = Some(buffer.buffer);
            self.counts.committed += 1;
            Ok(done)
        }

        /// The last pre-warm, once it has finished, for the caller to read
        /// and release; `None` while it runs or when the slot is empty.
        #[must_use = "a finished pre-warm is read where it belongs (`FinishedPrewarm::read`)"]
        pub fn take_finished(&mut self) -> Option<FinishedPrewarm> {
            if self.last.as_deref().is_some_and(finished) {
                self.last.take().map(FinishedPrewarm)
            } else {
                None
            }
        }

        /// Whether a pre-warm is still on the GPU.
        #[must_use]
        pub fn busy(&self) -> bool {
            self.last.as_deref().is_some_and(|last| !finished(last))
        }

        /// What it counted so far: its commits, capped frames and causes.
        #[must_use]
        pub const fn counts(&self) -> PrewarmCounts {
            self.counts
        }

        /// Count a planned frame that went without a pre-warm, for a cause
        /// the committing thread knows.
        pub const fn note_unwarmed(&mut self, cause: Unwarmed) {
            self.counts.unwarmed.note(cause);
        }
    }

    #[cfg(test)]
    mod tests {
        use kui_frame::vsync::macos::host_time::host_now_ns;
        use objc2_06::Message;
        use objc2_06::rc::Retained;
        use objc2_06::runtime::ProtocolObject;
        use objc2_metal_03::{MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue};

        use super::super::{PrewarmCounts, PrewarmWork};
        use super::{FinishedPrewarm, PrewarmBuffer, PrewarmEncoder, PrewarmSlot};
        use crate::graphics::METAL_DEVICE;
        use crate::graphics::gpu_completion::tests::{metal_device, skip_without_metal};
        use crate::graphics::gpu_wait;

        /// wgpu's Metal device and queue; `None` only where the Metal tests
        /// are asked to skip.
        fn metal() -> Option<(wgpu::Device, wgpu::Queue)> {
            match metal_device() {
                Ok(pair) => Some(pair),
                Err(reason) => {
                    skip_without_metal(&reason);
                    None
                }
            }
        }

        /// A command buffer enqueued and not committed: Metal schedules
        /// nothing committed after it on its queue until it is committed,
        /// which dropping it does, so a failing test leaves the queue
        /// running.
        struct Hold(Retained<ProtocolObject<dyn MTLCommandBuffer>>);

        impl Hold {
            fn on(queue: &wgpu::Queue) -> Self {
                // SAFETY: only retained, to enqueue a hold; never destroyed.
                let raw = unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }
                    .map(|hal| hal.as_raw().retain())
                    .expect("a Metal queue");
                let buffer = raw.commandBuffer().expect("a buffer");
                buffer.enqueue();
                Self(buffer)
            }
        }

        impl Drop for Hold {
            fn drop(&mut self) {
                self.0.commit();
            }
        }

        /// The encoder, a buffer, a finished pre-warm and the slot each move
        /// to the thread that uses them (a compile check).
        #[test]
        fn the_halves_move_between_threads() {
            fn send<T: Send>() {}
            send::<PrewarmEncoder>();
            send::<PrewarmBuffer>();
            send::<FinishedPrewarm>();
            send::<PrewarmSlot>();
        }

        /// Wait until the slot's last pre-warm has finished.
        fn wait_idle(slot: &PrewarmSlot) {
            gpu_wait::until("the pre-warm completes", || !slot.busy());
        }

        /// A fill pre-warm is encoded and left uncommitted, then committed
        /// by the slot, which hands the one before it back out once
        /// finished: each writes its byte into the encoder's buffer, and
        /// each one's GPU span is read, inside the time from its commit to
        /// its finish. How long a span is depends on the GPU's other work
        /// (another process's, or a device's first fill: 75 ms read once),
        /// so its price is read in a quiet window (F-841 P3), not here. A
        /// buffer that errors or completes with no stamp (counted unread)
        /// is not made here.
        #[test]
        fn a_committed_fill_writes_its_byte_and_its_span_is_read() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut encoder = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let mut read = PrewarmCounts::default();
            let mut lived = 0;
            for round in 1..=3_u8 {
                let buffer = encoder.encode().expect("a buffer");
                assert_eq!(buffer.value(), round, "each fill writes a new byte");
                assert_eq!(
                    buffer.status(),
                    MTLCommandBufferStatus::NotEnqueued,
                    "encoding commits nothing"
                );
                let before = host_now_ns();
                let done = slot.commit(buffer).unwrap_or_else(|_| panic!("committed"));
                assert_eq!(done.is_some(), round > 1, "the one before comes back out");
                if let Some(done) = done {
                    done.read(&mut read);
                }
                wait_idle(&slot);
                lived += host_now_ns() - before;
                assert_eq!(encoder.word(), [round; 4], "the fill landed");
            }
            slot.take_finished()
                .expect("the last, finished")
                .read(&mut read);
            assert!(slot.take_finished().is_none(), "taken once");
            let (committed, counts) = (slot.counts(), read);
            assert_eq!((committed.committed, committed.capped), (3, 0));
            assert_eq!((counts.spans, counts.unread), (3, 0));
            assert!(
                counts.span_max_ns > 0 && counts.span_total_ns <= lived,
                "spans read, each inside its buffer's life ({lived} ns): {counts:?}"
            );
            assert_eq!((committed + counts).unwarmed.total(), 0);
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// The cap: while the last pre-warm is still on the GPU (held behind
        /// an enqueued, uncommitted buffer), the next is handed back
        /// uncommitted and counted capped, not unwarmed; once the last
        /// finishes, it commits and the last comes back out.
        #[test]
        fn a_pre_warm_waits_for_the_last_one_to_leave_the_gpu() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut encoder = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let hold = Hold::on(&queue);
            let first = encoder.encode().expect("a buffer");
            assert!(
                slot.commit(first).is_ok_and(|done| done.is_none()),
                "the first commits"
            );
            assert!(slot.busy() && slot.take_finished().is_none(), "held");
            let second = encoder.encode().expect("a buffer");
            let second = slot
                .commit(second)
                .err()
                .expect("the first is still on the GPU");
            assert_eq!(
                second.status(),
                MTLCommandBufferStatus::NotEnqueued,
                "handed back uncommitted"
            );
            let counts = slot.counts();
            assert_eq!((counts.committed, counts.capped), (1, 1));
            assert_eq!(counts.unwarmed.total(), 0, "a capped frame is not unwarmed");
            drop(hold);
            wait_idle(&slot);
            let done = slot
                .commit(second)
                .ok()
                .flatten()
                .expect("committed once the first left, which comes back out");
            let mut read = PrewarmCounts::default();
            done.read(&mut read);
            wait_idle(&slot);
            slot.take_finished().expect("finished").read(&mut read);
            assert_eq!((slot.counts().committed, read.spans), (2, 2));
            assert_eq!(encoder.word(), [2; 4], "the second's fill landed last");
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// An empty pre-warm carries no work and commits like a fill (its
        /// buffer keeps a byte set before); an encoded buffer dropped
        /// uncommitted never runs, and leaves the queue running.
        #[test]
        fn an_empty_or_dropped_pre_warm_leaves_the_queue_running() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut empty = PrewarmEncoder::new(&queue, PrewarmWork::Empty).expect("an encoder");
            let mut slot = PrewarmSlot::new();
            let mut read = PrewarmCounts::default();
            empty.set_word(7);
            let buffer = empty.encode().expect("a buffer");
            assert_eq!(buffer.value(), 0);
            assert!(slot.commit(buffer).is_ok());
            wait_idle(&slot);
            assert_eq!(empty.word(), [7; 4], "an empty pre-warm writes nothing");
            let mut fill = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            let first = fill.encode().expect("a buffer");
            if let Some(done) = slot.commit(first).ok().flatten() {
                done.read(&mut read);
            }
            wait_idle(&slot);
            assert_eq!(fill.word(), [1; 4], "the first fill landed");
            drop(fill.encode().expect("a buffer"));
            assert_eq!(fill.word(), [1; 4], "the dropped fill never ran");
            let after = fill.encode().expect("a buffer");
            if let Some(done) = slot.commit(after).ok().flatten() {
                done.read(&mut read);
            }
            wait_idle(&slot);
            assert_eq!(fill.word(), [3; 4], "the queue ran on");
            gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// A steady pre-warm (encode, commit, then the finished one read and
        /// released) allocates nothing of KUI's once warm, for either work:
        /// Metal allocates each buffer, KUI nothing. Each phase is counted
        /// on its own; the wait between is not. A debug build's fill is the
        /// one exception, and not KUI's: objc2 checks each message's
        /// argument types against the runtime's, and parses a struct
        /// argument's (the fill's `NSRange`) into a name and a field list,
        /// 2 allocations a fill. A release build checks nothing (0 in every
        /// phase, read once).
        #[test]
        fn a_steady_pre_warm_allocates_nothing() {
            fn counted<R>(run: impl FnOnce() -> R) -> (R, usize) {
                let before = crate::alloc_counter::thread_snapshot();
                let out = run();
                let allocs = crate::alloc_counter::thread_snapshot()
                    .delta_since(before)
                    .allocs;
                (out, allocs)
            }
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            let mut read = Vec::new();
            for work in [PrewarmWork::Fill, PrewarmWork::Empty] {
                let mut encoder = PrewarmEncoder::new(&queue, work).expect("an encoder");
                let mut slot = PrewarmSlot::new();
                let mut counts = PrewarmCounts::default();
                let mut phases = [[0; 3]; 9];
                for round in &mut phases {
                    let (buffer, in_encode) = counted(|| encoder.encode());
                    let buffer = buffer.expect("a buffer");
                    let (committed, in_commit) = counted(|| slot.commit(buffer).is_ok());
                    assert!(committed);
                    wait_idle(&slot);
                    let ((), in_read) = counted(|| {
                        slot.take_finished().expect("finished").read(&mut counts);
                    });
                    *round = [in_encode, in_commit, in_read];
                }
                read.push((work, phases));
            }
            gpu_wait::device_idle(&device, "the pre-warms complete");
            let fill_check = if cfg!(debug_assertions) { 2 } else { 0 };
            let steady = |work| match work {
                PrewarmWork::Fill => [fill_check, 0, 0],
                PrewarmWork::Empty => [0; 3],
            };
            assert!(
                read.iter()
                    .all(|(work, phases)| phases[1..].iter().all(|round| *round == steady(*work))),
                "allocations a round (encode, commit, read), past the first: {read:?}"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PrewarmCounts, Unwarmed, UnwarmedCounts};

    /// Each cause counts in its own place, in [`Unwarmed::ALL`]'s order.
    #[test]
    fn each_cause_counts_in_its_own_place() {
        let mut counts = UnwarmedCounts::default();
        for (place, cause) in Unwarmed::ALL.into_iter().enumerate() {
            assert_eq!(cause.index(), place, "{cause:?}");
            for _ in 0..=place {
                counts.note(cause);
            }
        }
        for (place, cause) in Unwarmed::ALL.into_iter().enumerate() {
            assert_eq!(counts.get(cause), place as u64 + 1, "{cause:?}");
        }
        assert_eq!(counts.total(), 1 + 2 + 3 + 4 + 5);
    }

    /// Two threads' counts add: sums, and the longer longest span.
    #[test]
    fn two_threads_counts_add() {
        let mut hook = PrewarmCounts {
            committed: 7,
            capped: 2,
            ..PrewarmCounts::default()
        };
        hook.unwarmed.note(Unwarmed::ShortLead);
        let mut frame = PrewarmCounts {
            unread: 1,
            start_waits: 3,
            ..PrewarmCounts::default()
        };
        frame.note_span(std::time::Duration::from_micros(9));
        frame.note_span(std::time::Duration::from_micros(4));
        frame.unwarmed.note(Unwarmed::NoMark);
        let both = hook + frame;
        assert_eq!(both, frame + hook, "either way round");
        assert_eq!(
            (both.committed, both.capped, both.unread, both.start_waits),
            (7, 2, 1, 3)
        );
        assert_eq!(
            (both.spans, both.span_total_ns, both.span_max_ns),
            (2, 13_000, 9_000)
        );
        assert_eq!(
            (
                both.unwarmed.get(Unwarmed::ShortLead),
                both.unwarmed.get(Unwarmed::NoMark),
                both.unwarmed.total()
            ),
            (1, 1, 2)
        );
        let twice = frame + frame;
        assert_eq!(
            (twice.spans, twice.span_total_ns, twice.span_max_ns),
            (4, 26_000, 9_000),
            "the longest span is the longer, not their sum"
        );
    }
}
