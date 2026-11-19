//! The whole-submit bracket: GPU time around a frame's whole submission.
//!
//! An empty raw command buffer is committed on wgpu's own Metal queue
//! before the frame's submit and another after it (the prototype's sentinels, `PROTO/gpu.rs:9-18`, read by polling their
//! status as `V2/crates/kui/src/graphics/gpu_completion.rs` does, with no
//! completed handler). The first one's `GPUEndTime` and the second one's
//! `GPUStartTime` bound the frame's command buffers, copies included; the
//! second one's `GPUEndTime` is an upper bound.
//!
//! Bench only: Metal allocates each sentinel (outside Rust's allocator), and
//! the harness commits them in its `Measure` region.

use std::time::{Duration, Instant};

/// One frame's bracket, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CbTimes {
    /// Post sentinel's start minus pre sentinel's end.
    pub frame_ms: f64,
    /// Post sentinel's end minus pre sentinel's end.
    pub frame_end_ms: f64,
}

#[cfg(target_os = "macos")]
pub use metal::Bracket;

#[cfg(target_os = "macos")]
mod metal {
    use objc2_06::Message as _;
    use objc2_06::rc::{Retained, autoreleasepool};
    use objc2_06::runtime::ProtocolObject;
    use objc2_metal_03::{MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue};

    use super::{CbTimes, Duration, Instant};

    type Buffer = Retained<ProtocolObject<dyn MTLCommandBuffer>>;

    /// Pre and post sentinels for `slots` frames in flight.
    pub struct Bracket {
        queue: Option<Retained<ProtocolObject<dyn MTLCommandQueue>>>,
        pairs: Vec<(Option<Buffer>, Option<Buffer>)>,
    }

    impl Bracket {
        pub fn new(queue: &wgpu::Queue, slots: usize) -> Self {
            // SAFETY: `as_hal` asks that the raw queue is not destroyed. The
            // bracket only retains it and creates and commits empty command
            // buffers on it, as wgpu-hal commits its own
            // (`wgpu-hal-30.0.2/src/metal/mod.rs`); the guard is dropped here.
            let queue =
                unsafe { queue.as_hal::<wgpu::hal::api::Metal>() }.map(|hal| hal.as_raw().retain());
            Self {
                queue,
                pairs: (0..slots.max(1)).map(|_| (None, None)).collect(),
            }
        }

        /// Whether sentinels can be committed (a Metal queue).
        pub const fn available(&self) -> bool {
            self.queue.is_some()
        }

        /// Commit the pre sentinel of `slot`, right before the frame's submit.
        pub fn before_submit(&mut self, slot: usize) {
            let buffer = self.commit();
            if let Some(pair) = self.pairs.get_mut(slot) {
                *pair = (buffer, None);
            }
        }

        /// Commit the post sentinel of `slot`, right after the frame's submit.
        pub fn after_submit(&mut self, slot: usize) {
            let buffer = self.commit();
            if let Some(pair) = self.pairs.get_mut(slot) {
                pair.1 = buffer;
            }
        }

        /// The slot's times once both sentinels completed, waiting up to
        /// `wait` (the frame itself has completed by then, so the post
        /// sentinel follows within microseconds). Clears the slot.
        pub fn take(&mut self, slot: usize, wait: Duration) -> Option<CbTimes> {
            let (pre, post) = self.pairs.get_mut(slot).map(std::mem::take)?;
            let (pre, post) = (pre?, post?);
            let deadline = Instant::now() + wait;
            let done = |b: &Buffer| {
                let status = b.status();
                status == MTLCommandBufferStatus::Completed
                    || status == MTLCommandBufferStatus::Error
            };
            while !(done(&pre) && done(&post)) {
                if Instant::now() >= deadline {
                    return None;
                }
                std::hint::spin_loop();
            }
            let (pre_end, post_start, post_end) =
                (pre.GPUEndTime(), post.GPUStartTime(), post.GPUEndTime());
            let ok = |t: f64| t > 1e-6 && pre_end > 1e-6 && t >= pre_end;
            (ok(post_start) && ok(post_end)).then_some(CbTimes {
                frame_ms: (post_start - pre_end) * 1e3,
                frame_end_ms: (post_end - pre_end) * 1e3,
            })
        }

        fn commit(&self) -> Option<Buffer> {
            let queue = self.queue.as_ref()?;
            autoreleasepool(|_| {
                let buffer = queue.commandBuffer()?;
                buffer.commit();
                Some(buffer)
            })
        }
    }
}

/// Off macOS there is no raw queue to bracket with.
#[cfg(not(target_os = "macos"))]
pub struct Bracket;

#[cfg(not(target_os = "macos"))]
impl Bracket {
    pub const fn new(_queue: &wgpu::Queue, _slots: usize) -> Self {
        Self
    }
    pub const fn available(&self) -> bool {
        false
    }
    pub const fn before_submit(&mut self, _slot: usize) {}
    pub const fn after_submit(&mut self, _slot: usize) {}
    pub fn take(&mut self, _slot: usize, _wait: Duration) -> Option<CbTimes> {
        let _ = Instant::now();
        None
    }
}
