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
//!   last one still there is handed back uncommitted), and reads each one's
//!   own GPU span. Pre-warm buffers are never in
//!   [`super::gpu_completion::GpuCompletion`]'s books: they end no frame and
//!   carry no frame's id.
//!
//! Neither half allocates in KUI (Metal allocates each command buffer, as
//! it does wgpu's own), takes a lock, or reads a clock beyond the commit's
//! stamp. Which thread commits, and when, belongs to the pacing hook
//! (F-841 D2, D8). Off Metal nothing is made; [`PrewarmCounts`] is all 0.

use std::time::Duration;

/// Why a planned frame went without a pre-warm (F-841 D6). A frame not
/// warmed starts late on an idle GPU, so each cause is counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unwarmed {
    /// The armed instant the frame started from was not marked as a frame
    /// start (a retry, a reading, the previous frame's call, a rest).
    NoMark,
    /// The link thread woke with less than the minimum lead left.
    ShortLead,
    /// The link thread woke at or past the frame's start.
    PastStart,
    /// The frame started before the pre-warm was claimed for it.
    LostToFrame,
    /// No encoded buffer was ready.
    NoBuffer,
    /// The last pre-warm was still on the GPU ([`PrewarmSlot::commit`]'s
    /// cap).
    Capped,
}

impl Unwarmed {
    /// Every cause, in [`UnwarmedCounts`]' order.
    pub const ALL: [Self; 6] = [
        Self::NoMark,
        Self::ShortLead,
        Self::PastStart,
        Self::LostToFrame,
        Self::NoBuffer,
        Self::Capped,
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PrewarmCounts {
    /// Pre-warm buffers committed.
    pub committed: u64,
    /// Committed buffers whose GPU span was read (completed and stamped).
    pub spans: u64,
    /// Their GPU spans' sum, ns.
    pub span_total_ns: u64,
    /// The longest of them, ns.
    pub span_max_ns: u64,
    /// Committed buffers that ended in error, or completed with no stamp.
    pub unread: u64,
    /// Planned frames that went without a pre-warm, by cause.
    pub unwarmed: UnwarmedCounts,
}

impl PrewarmCounts {
    /// Count a completed buffer's GPU span.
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
pub use metal::{PrewarmBuffer, PrewarmEncoder, PrewarmSlot};

#[cfg(target_os = "macos")]
mod metal {
    use std::time::Duration;

    use kui_frame::vsync::macos::host_time::{host_now_ns, secs_to_host_ns};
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

    /// A pre-warm command buffer, encoded and never yet committed.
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
    // is `Send` too). Nothing encodes into it after `PrewarmEncoder::encode`
    // returns it.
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
        /// The 4 bytes every fill writes: shared with the CPU, which only
        /// tests read, and touched by nothing else, so hazard tracking
        /// orders no frame's work behind a pre-warm.
        word: Retained<ProtocolObject<dyn MTLBuffer>>,
        work: PrewarmWork,
        /// The byte the last fill wrote.
        value: u8,
    }

    // SAFETY: the encoder holds a retained Metal queue (`Send + Sync` in
    // objc2-metal) and its own 4-byte buffer, which objc2-metal does not
    // mark `Send` (`MTLBuffer` and `MTLResource` add no bound to
    // `NSObjectProtocol`). A Metal buffer may be retained, released and
    // encoded against on any thread, as wgpu-hal asserts for its own
    // (`unsafe impl Send for Buffer`, wgpu-hal-31.0.1
    // `src/metal/mod.rs:896`). One thread at a time encodes with it
    // (`encode` takes `&mut self`), and only tests read the buffer's CPU
    // contents, with no fill on the GPU.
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
            let target = queue.device().newBufferWithLength_options(
                WORD,
                MTLResourceOptions::StorageModeShared
                    | MTLResourceOptions::HazardTrackingModeTracked,
            )?;
            // SAFETY: a new shared buffer of `WORD` bytes that no GPU work
            // uses yet.
            unsafe { target.contents().cast::<u8>().write_bytes(0, WORD) };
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

        /// The 4 bytes of its buffer (tests; read only with no pre-warm on
        /// the GPU).
        #[cfg(test)]
        pub(crate) fn word(&self) -> [u8; WORD] {
            // SAFETY: a shared buffer of `WORD` bytes (a `u32`; Metal's
            // contents are page-aligned), which the encoder keeps alive; the
            // caller has every pre-warm settled, so no fill writes it during
            // the read.
            unsafe { self.word.contents().cast::<u32>().read_volatile() }.to_ne_bytes()
        }
    }

    /// The committing thread's half: one pre-warm on the GPU at most.
    #[derive(Default)]
    pub struct PrewarmSlot {
        /// The last committed buffer, until it is read.
        last: Option<CommandBuffer>,
        counts: PrewarmCounts,
    }

    // SAFETY: the slot owns at most one committed Metal command buffer,
    // whose `status`, `GPUStartTime` and `GPUEndTime` it reads before it
    // releases it. Metal command buffers may be queried and released on any
    // thread (wgpu-hal, as for `PrewarmBuffer`).
    #[allow(clippy::non_send_fields_in_send_ty)]
    unsafe impl Send for PrewarmSlot {}

    impl PrewarmSlot {
        /// An empty slot.
        #[must_use]
        pub fn new() -> Self {
            Self::default()
        }

        /// Commit `buffer`, and return the host time (ns) just before the
        /// commit. When the last pre-warm is still on the GPU, `buffer` is
        /// handed back uncommitted (the cap) and the frame counted as
        /// [`Unwarmed::Capped`]: a pre-warm that has not finished yet left
        /// the GPU awake anyway.
        ///
        /// # Errors
        ///
        /// `buffer` itself, uncommitted, under the cap.
        pub fn commit(&mut self, buffer: PrewarmBuffer) -> Result<u64, PrewarmBuffer> {
            if !self.retire() {
                self.counts.unwarmed.note(Unwarmed::Capped);
                return Err(buffer);
            }
            let at = host_now_ns();
            autoreleasepool(|_| buffer.buffer.commit());
            self.last = Some(buffer.buffer);
            self.counts.committed += 1;
            Ok(at)
        }

        /// Read and release the last pre-warm once it has finished: its GPU
        /// span counted, or the buffer counted unread. Whether none is left
        /// on the GPU.
        pub fn retire(&mut self) -> bool {
            let Some(last) = &self.last else {
                return true;
            };
            let status = last.status();
            if status == MTLCommandBufferStatus::Completed {
                // 0 means the stamp has not reached the CPU yet; `status`
                // says it has, so a 0 is counted unread, not waited on.
                let start = secs_to_host_ns(last.GPUStartTime());
                let end = secs_to_host_ns(last.GPUEndTime());
                if start != 0 && end >= start {
                    self.counts.note_span(Duration::from_nanos(end - start));
                } else {
                    self.counts.unread += 1;
                }
            } else if status == MTLCommandBufferStatus::Error {
                self.counts.unread += 1;
            } else {
                return false;
            }
            self.last = None;
            true
        }

        /// Whether the last pre-warm, if any, has finished (tests: it is
        /// not read or released).
        #[cfg(test)]
        pub(crate) fn finished(&self) -> bool {
            self.last.as_ref().is_none_or(|last| {
                let status = last.status();
                status == MTLCommandBufferStatus::Completed
                    || status == MTLCommandBufferStatus::Error
            })
        }

        /// What it did so far.
        #[must_use]
        pub const fn counts(&self) -> PrewarmCounts {
            self.counts
        }

        /// Count a planned frame that went without a pre-warm.
        pub const fn note_unwarmed(&mut self, cause: Unwarmed) {
            self.counts.unwarmed.note(cause);
        }
    }

    #[cfg(test)]
    mod tests {
        use objc2_06::Message;
        use objc2_06::rc::Retained;
        use objc2_06::runtime::ProtocolObject;
        use objc2_metal_03::{MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue};

        use super::super::{PrewarmWork, Unwarmed};
        use super::{PrewarmEncoder, PrewarmSlot};
        use crate::graphics::METAL_DEVICE;

        /// wgpu's Metal device and its raw queue; `None` (the test is
        /// skipped) without a Metal adapter.
        fn metal() -> Option<(wgpu::Device, wgpu::Queue)> {
            let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
            descriptor.backends = wgpu::Backends::METAL;
            let instance = wgpu::Instance::new(descriptor);
            let Some(adapter) =
                pollster::block_on(instance.enumerate_adapters(wgpu::Backends::METAL))
                    .into_iter()
                    .next()
            else {
                eprintln!("prewarm test skipped: no Metal adapter");
                return None;
            };
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("kui prewarm test"),
                required_features: wgpu::Features::empty(),
                required_limits: adapter.limits(),
                memory_hints: wgpu::MemoryHints::default(),
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::default(),
                default_queue: wgpu::QueueDescriptor::default(),
            }))
            .ok()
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

        /// The encoder, a buffer and the slot each move to the thread that
        /// uses them.
        #[test]
        fn the_halves_move_between_threads() {
            fn send<T: Send>() {}
            send::<PrewarmEncoder>();
            send::<super::PrewarmBuffer>();
            send::<PrewarmSlot>();
        }

        /// Retire the slot's last pre-warm, waiting for the GPU.
        fn settle(slot: &mut PrewarmSlot) {
            crate::graphics::gpu_wait::until("the pre-warm completes", || slot.retire());
        }

        /// A fill pre-warm is encoded and left uncommitted, then committed
        /// by the slot: it writes its byte into the encoder's buffer, and
        /// its own GPU span is read once it completes, inside the time from
        /// its commit to its read. How long the span is depends on the
        /// GPU's other work (a shared GPU, a device's first fill: 75 ms
        /// read once under the merge train's load), so its price is read
        /// in a quiet window (F-841 P3), not here.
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
            let mut lived = 0;
            for round in 1..=3_u8 {
                let buffer = encoder.encode().expect("a buffer");
                assert_eq!(buffer.value(), round, "each fill writes a new byte");
                assert_eq!(
                    buffer.status(),
                    MTLCommandBufferStatus::NotEnqueued,
                    "encoding commits nothing"
                );
                let before = kui_frame::vsync::macos::host_time::host_now_ns();
                let at = slot.commit(buffer).unwrap_or_else(|_| panic!("committed"));
                assert!(at >= before, "the stamp is the commit's");
                settle(&mut slot);
                lived += kui_frame::vsync::macos::host_time::host_now_ns() - at;
                assert_eq!(encoder.word(), [round; 4], "the fill landed");
            }
            let counts = slot.counts();
            assert_eq!((counts.committed, counts.spans, counts.unread), (3, 3, 0));
            assert!(
                counts.span_max_ns > 0 && counts.span_total_ns <= lived,
                "spans read, each inside its buffer's life ({lived} ns): {counts:?}"
            );
            assert_eq!(counts.unwarmed.total(), 0);
            crate::graphics::gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// The cap: while the last pre-warm is still on the GPU (held behind
        /// an enqueued, uncommitted buffer), the next is handed back
        /// uncommitted and counted; once the last completes, it commits.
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
            assert!(slot.commit(first).is_ok(), "the first commits");
            let second = encoder.encode().expect("a buffer");
            let second = slot
                .commit(second)
                .expect_err("the first is still on the GPU");
            assert_eq!(
                second.status(),
                MTLCommandBufferStatus::NotEnqueued,
                "handed back uncommitted"
            );
            assert_eq!(slot.counts().unwarmed.get(Unwarmed::Capped), 1);
            drop(hold);
            settle(&mut slot);
            assert!(slot.commit(second).is_ok(), "committed once the first left");
            settle(&mut slot);
            let counts = slot.counts();
            assert_eq!((counts.committed, counts.spans), (2, 2));
            assert_eq!(encoder.word(), [2; 4], "the second's fill landed last");
            crate::graphics::gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// An empty pre-warm carries no work and commits like a fill; an
        /// encoded buffer dropped uncommitted leaves the queue running.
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
            let buffer = empty.encode().expect("a buffer");
            assert_eq!(buffer.value(), 0);
            assert!(slot.commit(buffer).is_ok());
            settle(&mut slot);
            assert_eq!(empty.word(), [0; 4], "an empty pre-warm writes nothing");
            let mut fill = PrewarmEncoder::new(&queue, PrewarmWork::Fill).expect("an encoder");
            drop(fill.encode().expect("a buffer"));
            let after = fill.encode().expect("a buffer");
            assert!(slot.commit(after).is_ok());
            settle(&mut slot);
            assert_eq!(fill.word(), [2; 4], "only the committed fill landed");
            crate::graphics::gpu_wait::device_idle(&device, "the pre-warms complete");
        }

        /// A steady pre-warm (encode, commit, retire) allocates nothing of
        /// KUI's once warm, for either work: Metal allocates each buffer,
        /// KUI nothing. Each phase is counted on its own; the wait between
        /// is not. A debug build's fill is the one exception, and not
        /// KUI's: objc2 checks each message's argument types against the
        /// runtime's, and parses a struct argument's (the fill's `NSRange`)
        /// into a name and a field list, 2 allocations a fill. A release
        /// build checks nothing (0 in every phase, read 2026-12-12).
        #[test]
        fn a_steady_pre_warm_allocates_nothing() {
            let _device_lock = METAL_DEVICE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((device, queue)) = metal() else {
                return;
            };
            fn counted<R>(run: impl FnOnce() -> R) -> (R, usize) {
                let before = crate::alloc_counter::thread_snapshot();
                let out = run();
                let allocs = crate::alloc_counter::thread_snapshot()
                    .delta_since(before)
                    .allocs;
                (out, allocs)
            }
            let mut read = Vec::new();
            for work in [PrewarmWork::Fill, PrewarmWork::Empty] {
                let mut encoder = PrewarmEncoder::new(&queue, work).expect("an encoder");
                let mut slot = PrewarmSlot::new();
                let mut phases = [[0; 3]; 9];
                for round in &mut phases {
                    let (buffer, in_encode) = counted(|| encoder.encode());
                    let buffer = buffer.expect("a buffer");
                    let (committed, in_commit) = counted(|| slot.commit(buffer).is_ok());
                    assert!(committed);
                    crate::graphics::gpu_wait::until("the pre-warm completes", || slot.finished());
                    let (retired, in_retire) = counted(|| slot.retire());
                    assert!(retired);
                    *round = [in_encode, in_commit, in_retire];
                }
                read.push((work, phases));
            }
            crate::graphics::gpu_wait::device_idle(&device, "the pre-warms complete");
            let fill_check = if cfg!(debug_assertions) { 2 } else { 0 };
            let steady = |work| match work {
                PrewarmWork::Fill => [fill_check, 0, 0],
                PrewarmWork::Empty => [0; 3],
            };
            assert!(
                read.iter()
                    .all(|(work, phases)| phases[1..].iter().all(|round| *round == steady(*work))),
                "allocations a round (encode, commit, retire), past the first: {read:?}"
            );
        }
    }
}
