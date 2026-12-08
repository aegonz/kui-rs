//! Pass-boundary GPU timestamps, resolved after the frame's work completed.
//!
//! `TIMESTAMP_QUERY` times passes only on Apple GPUs, so a scene asks for
//! [`PassTimer::writes`] on each pass it wants timed. Two rules come from
//! measured failures:
//! - **The resolve runs after the frame completed**, in a small submission
//!   of its own. A resolve encoded with the frame read a stale end value on
//!   Metal: 0 valid frames of 40 (`crates/kui/src/render/gpu/
//!   gpu_pass_timer.rs`; the core-v2 prototype resolved after completion for
//!   the same reason). [`Placement::SameSubmit`] keeps that failure
//!   reproducible as a negative control.
//! - **Completion is a zero-timeout poll on the frame's submission index**,
//!   the renderer's own completion check, not `on_submitted_work_done`,
//!   which boxes a closure.
//!
//! The resolve buffer is `QUERY_RESOLVE | MAP_READ` and read through
//! wgpu-hal's mapping (Metal's `contents()`), so no `map_async` runs per
//! frame ([`ReadRoute::Mapped`]). Without `MAPPABLE_PRIMARY_BUFFERS`, or off
//! Metal, it falls back to a copy into a readback buffer and `map_async`
//! ([`ReadRoute::MapAsync`]), reported as such.
//!
//! A frame's span runs from its first pass's begin to its last pass's end.
//! On a tile-based GPU a pass's begin is its vertex start and can precede
//! the previous pass's end, so passes are not summed.

use std::cell::Cell;
use std::time::Duration;

/// Passes one frame may time.
pub const MAX_PASSES: u32 = 8;

const QUERY_BYTES: u64 = 8;

/// Where the queries are resolved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// In a submission of its own after the frame's work completed: the rule.
    AfterCompletion,
    /// In the frame's own submission, after its command buffers: the
    /// measured failure (a stale end value), kept as a negative control.
    SameSubmit,
}

/// How resolved values reach the CPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadRoute {
    /// Read straight from the resolve buffer's persistent hal mapping.
    Mapped,
    /// Copied to a readback buffer and mapped with `map_async`.
    MapAsync,
}

/// Why a timer could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    /// The device lacks `TIMESTAMP_QUERY`.
    NoTimestampQuery,
}

/// One frame's GPU times, in nanoseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameGpu {
    /// First pass begin to last pass end; `None` when no pass ran or any
    /// was degenerate.
    pub frame_ns: Option<f64>,
    /// Each timed pass, by the scene's pass number.
    pub passes: [Option<f64>; MAX_PASSES as usize],
    /// Passes whose end was not after their begin.
    pub degenerate: u32,
    /// The slot still held an earlier frame's samples (its first begin was
    /// not after the end read last time): no times are reported.
    pub stale: bool,
}

/// Turn one slot's raw samples into a frame's times. `used` has bit `p` set
/// for each pass `p` written this frame.
pub fn frame_times(raw: &[u64], used: u32, period_ns: f64) -> FrameGpu {
    let mut out = FrameGpu::default();
    let (mut first, mut last) = (u64::MAX, 0_u64);
    for pass in 0..MAX_PASSES as usize {
        if used & (1 << pass) == 0 || 2 * pass + 1 >= raw.len() {
            continue;
        }
        let (begin, end) = (raw[2 * pass], raw[2 * pass + 1]);
        if end > begin {
            out.passes[pass] = Some((end - begin) as f64 * period_ns);
        } else {
            out.degenerate += 1;
        }
        first = first.min(begin);
        last = last.max(end);
    }
    if used != 0 && out.degenerate == 0 && last > first {
        out.frame_ns = Some((last - first) as f64 * period_ns);
    }
    out
}

#[derive(Clone, Debug, Default)]
enum Slot {
    #[default]
    Free,
    /// The frame's passes are being encoded.
    Recording { frame: u64 },
    /// The frame was submitted; its resolve waits for its completion.
    Submitted {
        frame: u64,
        used: u32,
        index: wgpu::SubmissionIndex,
    },
    /// The resolve was submitted (or rode the frame's submission).
    Resolving {
        frame: u64,
        used: u32,
        index: wgpu::SubmissionIndex,
    },
}

enum Read {
    #[cfg(target_os = "macos")]
    Mapped(std::ptr::NonNull<u8>),
    MapAsync(Vec<wgpu::Buffer>),
}

/// Pass timestamps for `slots` frames in flight.
pub struct PassTimer {
    query: wgpu::QuerySet,
    passes: u32,
    stride: u64,
    slots: Vec<Slot>,
    resolve: wgpu::Buffer,
    read: Read,
    period_ns: f64,
    placement: Placement,
    used: Cell<u32>,
    recording: Option<usize>,
    /// Each slot's last end sample read, to catch a stale read.
    last_end: Vec<u64>,
    /// Completion polls that failed other than by timing out (a lost
    /// device); their frames read as stale or degenerate.
    poll_errors: u64,
}

impl PassTimer {
    /// A timer for `passes` timed passes per frame and `slots` frames in
    /// flight (at least 1).
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        passes: u32,
        slots: usize,
        placement: Placement,
    ) -> Result<Self, TimerError> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return Err(TimerError::NoTimestampQuery);
        }
        let (passes, slots) = (passes.clamp(1, MAX_PASSES), slots.max(1));
        let query = device.create_query_set(&wgpu::QuerySetDescriptor {
            label: Some("kui-render-bench pass timestamps"),
            ty: wgpu::QueryType::Timestamp,
            count: passes * 2 * slots as u32,
        });
        Self::adopt(device, queue, query, passes, slots, placement)
    }

    /// As [`Self::adopt`], reading through `route` ([`ReadRoute::Mapped`]
    /// still falls back to [`ReadRoute::MapAsync`] where it is unavailable).
    pub fn adopt_routed(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        query: wgpu::QuerySet,
        passes: u32,
        slots: usize,
        placement: Placement,
        route: ReadRoute,
    ) -> Result<Self, TimerError> {
        let mut timer = Self::adopt(device, queue, query, passes, slots, placement)?;
        if route == ReadRoute::MapAsync && timer.read_route() == ReadRoute::Mapped {
            timer.read = Read::MapAsync(readbacks(device, timer.stride, timer.slots.len()));
            timer.resolve = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui-render-bench timestamp resolve"),
                size: timer.stride * timer.slots.len() as u64,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            });
        }
        Ok(timer)
    }

    /// A timer that resolves `query`, a query set the caller's own passes
    /// write in [`Self::writes`]' layout (slot `s`, pass `p`: queries
    /// `(s * passes + p) * 2` and the next). The prototype's adapter times
    /// the prototype's frames this way; it reports each frame's passes with
    /// [`Self::set_used`]. `query` must hold `passes * 2 * slots` queries.
    pub fn adopt(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        query: wgpu::QuerySet,
        passes: u32,
        slots: usize,
        placement: Placement,
    ) -> Result<Self, TimerError> {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return Err(TimerError::NoTimestampQuery);
        }
        let (passes, slots) = (passes.clamp(1, MAX_PASSES), slots.max(1));
        let stride = (u64::from(passes) * 2 * QUERY_BYTES)
            .next_multiple_of(wgpu::QUERY_RESOLVE_BUFFER_ALIGNMENT);
        let size = stride * slots as u64;
        let mappable = device
            .features()
            .contains(wgpu::Features::MAPPABLE_PRIMARY_BUFFERS);
        let usage = if mappable {
            wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::MAP_READ
        } else {
            wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC
        };
        let resolve = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui-render-bench timestamp resolve"),
            size,
            usage,
            mapped_at_creation: false,
        });
        let read = mapped(device, &resolve, mappable)
            .unwrap_or_else(|| Read::MapAsync(readbacks(device, stride, slots)));
        Ok(Self {
            query,
            passes,
            stride,
            slots: vec![Slot::Free; slots],
            resolve,
            read,
            period_ns: f64::from(queue.get_timestamp_period()),
            placement,
            used: Cell::new(0),
            recording: None,
            last_end: vec![0; slots],
            poll_errors: 0,
        })
    }

    /// The query set the passes write (the prototype's adapter hands it to
    /// the prototype's own passes).
    pub const fn query_set(&self) -> &wgpu::QuerySet {
        &self.query
    }

    pub const fn read_route(&self) -> ReadRoute {
        match self.read {
            #[cfg(target_os = "macos")]
            Read::Mapped(_) => ReadRoute::Mapped,
            Read::MapAsync(_) => ReadRoute::MapAsync,
        }
    }

    pub const fn placement(&self) -> Placement {
        self.placement
    }

    /// Completion polls that failed other than by timing out.
    pub const fn poll_errors(&self) -> u64 {
        self.poll_errors
    }

    /// Start recording `frame` in slot `frame % slots`. `false` when that
    /// slot still holds an unread frame: [`Self::finish`] it first.
    pub fn begin(&mut self, frame: u64) -> bool {
        let slot = (frame % self.slots.len() as u64) as usize;
        if !matches!(self.slots[slot], Slot::Free) {
            return false;
        }
        self.slots[slot] = Slot::Recording { frame };
        self.recording = Some(slot);
        self.used.set(0);
        true
    }

    /// The timestamp writes for pass `pass` of the frame being recorded;
    /// `None` outside a recording or past the timer's pass count.
    pub fn writes(&self, pass: u32) -> Option<wgpu::RenderPassTimestampWrites<'_>> {
        let slot = self.recording?;
        if pass >= self.passes {
            return None;
        }
        self.used.set(self.used.get() | (1 << pass));
        let base = (slot as u32) * self.passes * 2 + 2 * pass;
        Some(wgpu::RenderPassTimestampWrites {
            query_set: &self.query,
            beginning_of_pass_write_index: Some(base),
            end_of_pass_write_index: Some(base + 1),
        })
    }

    /// Report the passes the frame being recorded wrote (bit `p` for pass
    /// `p`), for callers whose passes write an adopted query set.
    pub fn set_used(&self, mask: u32) {
        self.used.set(mask);
    }

    /// Under [`Placement::SameSubmit`], the resolve command buffer to submit
    /// with the frame, after its own buffers.
    pub fn same_submit_resolve(&self, device: &wgpu::Device) -> Option<wgpu::CommandBuffer> {
        let slot = self.recording?;
        (self.placement == Placement::SameSubmit).then(|| self.encode_resolve(device, slot))
    }

    /// The recorded frame was submitted as `index`.
    pub fn submitted(&mut self, index: wgpu::SubmissionIndex) {
        let Some(slot) = self.recording.take() else {
            return;
        };
        let Slot::Recording { frame } = self.slots[slot] else {
            return;
        };
        let used = self.used.get();
        self.slots[slot] = if self.placement == Placement::SameSubmit {
            Slot::Resolving { frame, used, index }
        } else {
            Slot::Submitted { frame, used, index }
        };
    }

    /// Drop the recording (the frame submitted nothing).
    pub fn abandon(&mut self) {
        if let Some(slot) = self.recording.take() {
            self.slots[slot] = Slot::Free;
        }
    }

    /// Advance every slot without blocking: a completed frame gets its
    /// resolve submitted, a completed resolve is read into `out`.
    pub fn poll(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        out: &mut impl FnMut(u64, FrameGpu),
    ) {
        for slot in 0..self.slots.len() {
            self.advance(device, queue, slot, Some(Duration::ZERO), out);
        }
    }

    /// Block until the slot holding `frame` (every slot when `None`) is
    /// read into `out`.
    pub fn finish(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: Option<u64>,
        out: &mut impl FnMut(u64, FrameGpu),
    ) {
        for slot in 0..self.slots.len() {
            let holds = match self.slots[slot] {
                Slot::Submitted { frame: f, .. } | Slot::Resolving { frame: f, .. } => {
                    frame.is_none_or(|wanted| wanted == f)
                }
                Slot::Free | Slot::Recording { .. } => false,
            };
            if holds {
                // Two steps at most: resolve, then read.
                self.advance(device, queue, slot, None, out);
                self.advance(device, queue, slot, None, out);
            }
        }
    }

    /// Whether any slot holds a submitted frame not yet read.
    pub fn pending(&self) -> bool {
        self.slots
            .iter()
            .any(|s| matches!(s, Slot::Submitted { .. } | Slot::Resolving { .. }))
    }

    fn advance(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        slot: usize,
        timeout: Option<Duration>,
        out: &mut impl FnMut(u64, FrameGpu),
    ) {
        match &self.slots[slot] {
            Slot::Submitted { frame, used, index } => {
                if !completed(device, index, timeout, &mut self.poll_errors) {
                    return;
                }
                let (frame, used) = (*frame, *used);
                let commands = self.encode_resolve(device, slot);
                let index = queue.submit(std::iter::once(commands)).expect(
                    "the timestamp resolve is submitted (wgpu submits nothing on a lost device)",
                );
                self.slots[slot] = Slot::Resolving { frame, used, index };
            }
            Slot::Resolving { frame, used, index } => {
                if !completed(device, index, timeout, &mut self.poll_errors) {
                    return;
                }
                let (frame, used) = (*frame, *used);
                let times = self.read_slot(device, slot, used);
                self.slots[slot] = Slot::Free;
                out(frame, times);
            }
            Slot::Free | Slot::Recording { .. } => {}
        }
    }

    fn encode_resolve(&self, device: &wgpu::Device, slot: usize) -> wgpu::CommandBuffer {
        let first = slot as u32 * self.passes * 2;
        let offset = slot as u64 * self.stride;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui-render-bench timestamp resolve"),
        });
        encoder.resolve_query_set(
            &self.query,
            first..first + self.passes * 2,
            &self.resolve,
            offset,
        );
        if let Read::MapAsync(readback) = &self.read {
            encoder.copy_buffer_to_buffer(&self.resolve, offset, &readback[slot], 0, self.stride);
        }
        encoder.finish()
    }

    fn read_slot(&mut self, device: &wgpu::Device, slot: usize, used: u32) -> FrameGpu {
        let mut raw = [0_u64; 2 * MAX_PASSES as usize];
        let n = (self.passes * 2) as usize;
        match &self.read {
            #[cfg(target_os = "macos")]
            Read::Mapped(base) => {
                // SAFETY: `base` is the resolve buffer's `contents()`, valid
                // for the buffer's life (the timer owns the buffer). The
                // slot's range lies inside it (`stride * slots` bytes), is
                // 256-byte aligned, and the resolve that wrote it has
                // completed (`advance` polled its index), so no GPU write
                // races this read. Shared storage on Apple GPUs is coherent.
                unsafe {
                    let src = base.as_ptr().add((slot as u64 * self.stride) as usize);
                    std::ptr::copy_nonoverlapping(src, raw.as_mut_ptr().cast::<u8>(), n * 8);
                }
            }
            Read::MapAsync(readback) => {
                let buffer = &readback[slot];
                buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
                if let Ok(view) = buffer.slice(..).get_mapped_range() {
                    for (value, bytes) in raw.iter_mut().zip(view.chunks_exact(8)).take(n) {
                        let mut word = [0_u8; 8];
                        word.copy_from_slice(bytes);
                        *value = u64::from_ne_bytes(word);
                    }
                }
                buffer.unmap();
            }
        }
        let mut times = frame_times(&raw[..n], used, self.period_ns);
        // Timestamps only grow: a slot whose first begin is not after the end
        // read from it last time still holds that earlier frame.
        let used_pairs = || {
            (0..self.passes as usize)
                .filter(move |p| used & (1 << p) != 0)
                .map(|p| (raw[2 * p], raw[2 * p + 1]))
        };
        let first = used_pairs().map(|(begin, _)| begin).min();
        if first.is_some_and(|begin| begin <= self.last_end[slot]) {
            times = FrameGpu {
                stale: true,
                ..FrameGpu::default()
            };
        } else if let Some(end) = used_pairs().map(|(_, end)| end).max() {
            // Raised, never lowered: a degenerate frame's old end must not
            // let an older sample read as fresh later.
            self.last_end[slot] = self.last_end[slot].max(end);
        }
        times
    }
}

/// One `map_async` readback buffer per slot.
fn readbacks(device: &wgpu::Device, stride: u64, slots: usize) -> Vec<wgpu::Buffer> {
    (0..slots)
        .map(|_| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui-render-bench timestamp readback"),
                size: stride,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        })
        .collect()
}

/// Whether `index` completed, waiting at most `timeout` (`None`: as long as
/// it takes). A failed poll (a lost device) reads as completed, so nothing
/// waits on it forever, and is counted in `errors`; its times then read as
/// stale or degenerate.
fn completed(
    device: &wgpu::Device,
    index: &wgpu::SubmissionIndex,
    timeout: Option<Duration>,
    errors: &mut u64,
) -> bool {
    match device.poll(wgpu::PollType::Wait {
        submission_index: Some(index.clone()),
        timeout,
    }) {
        Ok(_) => true,
        Err(wgpu::PollError::Timeout) => false,
        Err(_) => {
            *errors += 1;
            true
        }
    }
}

/// The resolve buffer's persistent mapping through wgpu-hal on Metal.
#[cfg(target_os = "macos")]
fn mapped(device: &wgpu::Device, buffer: &wgpu::Buffer, mappable: bool) -> Option<Read> {
    use wgpu::hal::Device as _;
    if !mappable {
        return None;
    }
    // SAFETY: both handles are live objects of this device. wgpu-hal's Metal
    // `map_buffer` only returns `contents()` of the shared-storage buffer
    // (`wgpu-hal-31.0.1/src/metal/device.rs:541-551`), valid for the
    // buffer's life; wgpu-core never learns of the mapping, so the buffer
    // stays usable as a resolve destination. The hal guards are dropped
    // before this returns, so no wgpu lock is held afterwards.
    unsafe {
        let hal_device = device.as_hal::<wgpu::hal::api::Metal>()?;
        let hal_buffer = buffer.as_hal::<wgpu::hal::api::Metal>()?;
        let mapping = hal_device.map_buffer(&hal_buffer, 0..buffer.size()).ok()?;
        Some(Read::Mapped(mapping.ptr))
    }
}

#[cfg(not(target_os = "macos"))]
fn mapped(_device: &wgpu::Device, _buffer: &wgpu::Buffer, _mappable: bool) -> Option<Read> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_run_from_first_begin_to_last_end_and_count_degenerate_passes() {
        // Pass 0: 10..40, pass 1: 35..90 (begins before pass 0 ends), pass 2 unused.
        let raw = [10, 40, 35, 90, 0, 0];
        let t = frame_times(&raw, 0b011, 1.0);
        assert_eq!(t.frame_ns, Some(80.0));
        assert_eq!(
            (t.passes[0], t.passes[1], t.passes[2]),
            (Some(30.0), Some(55.0), None)
        );
        assert_eq!(t.degenerate, 0);

        let stale = [10, 40, 50, 45];
        let t = frame_times(&stale, 0b11, 2.0);
        assert_eq!((t.degenerate, t.frame_ns, t.passes[1]), (1, None, None));
        assert_eq!(frame_times(&raw, 0, 1.0).frame_ns, None);
    }
}
