//! How a window's bytes reach its GPU slabs.
//!
//! - **Mapped** (the product route): slabs are persistently mapped shared
//!   buffers. At the start of each frame one zero-timeout completion check
//!   asks whether the window's last submission is done. If it is, the
//!   frame's writes are copied in place. If not, the frame is **staged**:
//!   every write of the frame goes into the staging ring and one buffer
//!   copy per merged range is encoded ahead of the frame's draws, counted.
//! - **QueueWrite** (degraded, reported): no mappable buffers, a device
//!   that is not Metal (the noop backend in tests), or forced. One
//!   `queue.write_buffer` per write; each allocates inside wgpu.

pub(crate) mod completion;
pub(crate) mod mapped;
mod staged;

use std::time::{Duration, Instant};

use completion::Completion;
use mapped::{MappedSlab, MappedWindow};
use staged::{StagingRing, WAIT_BOUND};

use crate::device::DeviceShared;
use crate::gpu;

/// How a window's writes reach the GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UploadRoute {
    /// Persistently mapped slabs, written in place after the completion
    /// check, or staged for one frame when it has not passed.
    Mapped,
    /// One `queue.write_buffer` per write: the degraded route.
    QueueWrite,
}

impl UploadRoute {
    /// The route's name in reports: `mapped` or `queue_write`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Mapped => "mapped",
            Self::QueueWrite => "queue_write",
        }
    }
}

/// The window's slabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlabId {
    Globals = 0,
    Rows = 1,
    Palette = 2,
    Quads = 3,
}

const SLABS: usize = 4;

/// A slab: mapped on the product route, plain on the degraded one.
enum Slab {
    Mapped(MappedSlab),
    Plain(wgpu::Buffer),
}

impl Slab {
    fn buffer(&self) -> &wgpu::Buffer {
        match self {
            Self::Mapped(slab) => slab.buffer(),
            Self::Plain(buffer) => buffer,
        }
    }
}

/// One slab's size and usage.
pub(crate) struct SlabSpec {
    pub(crate) label: &'static str,
    pub(crate) size: u64,
    pub(crate) usage: wgpu::BufferUsages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The completion check has not run for this frame.
    Undecided,
    /// Writes go straight into the slabs.
    InPlace,
    /// Writes go into the staging ring.
    Staged,
}

/// The smallest write the window makes: every record kind, resolved row,
/// palette entry and the frame globals are whole multiples of 16 bytes. It
/// bounds a region's staged copies at `region_bytes / 16`.
const MIN_STAGED_WRITE: u64 = 16;

/// One copy from the staging ring into a slab.
#[derive(Debug, Clone, Copy)]
struct StagedCopy {
    source: u64,
    slab: SlabId,
    destination: u64,
    len: u64,
}

/// Cumulative upload counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UploadStats {
    /// Frames whose writes were staged.
    pub frames_staged: u64,
    /// Bytes copied straight into mapped slabs.
    pub bytes_in_place: u64,
    /// Bytes written into the staging ring.
    pub bytes_staged: u64,
    /// Bytes handed to `queue.write_buffer`.
    pub bytes_queue_written: u64,
    /// Times the upload path waited for the GPU.
    pub upload_waits: u64,
    /// Microseconds spent in those waits.
    pub upload_wait_us: u64,
    /// Waits that hit their bound and went on anyway; each requests a
    /// resync, since a slab may hold stale bytes until it is rewritten.
    pub upload_wait_timeouts: u64,
    /// Completion polls made (a check that already knows the answer makes
    /// none).
    pub polls: u64,
    /// Writes dropped: out of a slab's bounds, or the device is lost.
    pub writes_refused: u64,
    /// Completion polls that failed other than by timing out.
    pub poll_errors: u64,
}

/// Where one batch of writes goes; the window's code writes through it.
pub(crate) trait Sink {
    /// Write `bytes` at `offset` in the batch's slab.
    fn write(&mut self, offset: u64, bytes: &[u8]);
}

#[derive(Default)]
struct Tally {
    written: u64,
    refused: u64,
}

struct InPlace<'a, 'w> {
    window: &'a mut MappedWindow<'w>,
    tally: Tally,
}

impl Sink for InPlace<'_, '_> {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        if self.window.write(offset, bytes) {
            self.tally.written += bytes.len() as u64;
        } else {
            self.tally.refused += 1;
        }
    }
}

struct Staging<'a, 'w> {
    window: &'a mut MappedWindow<'w>,
    cursor: &'a mut u64,
    end: u64,
    copies: &'a mut Vec<StagedCopy>,
    slab: SlabId,
    slab_len: u64,
    tally: Tally,
}

impl Sink for Staging<'_, '_> {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        let len = bytes.len() as u64;
        debug_assert!(
            len >= MIN_STAGED_WRITE && len.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT),
            "a {len}-byte write"
        );
        // A copy must be 4-byte aligned, or wgpu fails it (a panic); a full
        // copy list cannot grow on the frame path. Both are bug guards.
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.slab_len)
            || !len.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            || !offset.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT)
            || self.copies.len() == self.copies.capacity()
        {
            self.tally.refused += 1;
            return;
        }
        let Some(source) = StagingRing::push(self.window, self.cursor, self.end, bytes) else {
            // `reserve` sized the region for the frame; this is a bug guard.
            self.tally.refused += 1;
            return;
        };
        self.tally.written += len;
        if let Some(last) = self.copies.last_mut()
            && last.slab == self.slab
            && last.source + last.len == source
            && last.destination + last.len == offset
        {
            last.len += len;
        } else {
            self.copies.push(StagedCopy {
                source,
                slab: self.slab,
                destination: offset,
                len,
            });
        }
    }
}

struct Queued<'a> {
    queue: &'a wgpu::Queue,
    buffer: &'a wgpu::Buffer,
    tally: Tally,
}

impl Sink for Queued<'_> {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        if offset
            .checked_add(bytes.len() as u64)
            .is_none_or(|end| end > self.buffer.size())
        {
            self.tally.refused += 1;
            return;
        }
        gpu::write_buffer(self.queue, self.buffer, offset, bytes);
        self.tally.written += bytes.len() as u64;
    }
}

struct Refused(Tally);

impl Sink for Refused {
    fn write(&mut self, _offset: u64, _bytes: &[u8]) {
        self.0.refused += 1;
    }
}

/// The window's slabs, its completion check and its staging ring.
pub(crate) struct Uploader {
    route: UploadRoute,
    slabs: [Slab; SLABS],
    staging: Option<StagingRing>,
    completion: Completion,
    mode: Mode,
    copies: Vec<StagedCopy>,
    /// Submissions so far; the last one's number is `seq`.
    seq: u64,
    staged_this_frame: bool,
    lost: bool,
    /// A wait timed out since the last [`Self::take_resync`].
    resync: bool,
    stats: UploadStats,
}

impl Uploader {
    /// Create the slabs on `route`; falls back to [`UploadRoute::QueueWrite`]
    /// when a slab cannot be mapped.
    pub(crate) fn new(
        device: &wgpu::Device,
        route: UploadRoute,
        specs: [SlabSpec; SLABS],
        staging_region_bytes: u64,
    ) -> Self {
        let mapped = (route == UploadRoute::Mapped)
            .then(|| {
                let mut slabs = Vec::with_capacity(SLABS);
                for spec in &specs {
                    // COPY_DST: a staged frame's copies land in the slab.
                    let usage = spec.usage | wgpu::BufferUsages::COPY_DST;
                    slabs.push(Slab::Mapped(MappedSlab::new(
                        device, spec.label, spec.size, usage,
                    )?));
                }
                let staging = StagingRing::new(device, staging_region_bytes)?;
                let slabs: [Slab; SLABS] = slabs.try_into().ok()?;
                Some((slabs, staging))
            })
            .flatten();
        let (route, slabs, staging) = match mapped {
            Some((slabs, staging)) => (UploadRoute::Mapped, slabs, Some(staging)),
            None => (
                UploadRoute::QueueWrite,
                specs.map(|spec| {
                    Slab::Plain(device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some(spec.label),
                        size: spec.size,
                        usage: spec.usage | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    }))
                }),
                None,
            ),
        };
        Self {
            route,
            slabs,
            staging,
            completion: Completion::default(),
            mode: Mode::Undecided,
            // One frame stages into one region, so this never grows.
            copies: Vec::with_capacity((staging_region_bytes / MIN_STAGED_WRITE) as usize),
            seq: 0,
            staged_this_frame: false,
            lost: false,
            resync: false,
            stats: UploadStats::default(),
        }
    }

    /// The route the slabs were created on.
    pub(crate) const fn route(&self) -> UploadRoute {
        self.route
    }

    /// A slab's buffer.
    pub(crate) fn buffer(&self, slab: SlabId) -> &wgpu::Buffer {
        self.slabs[slab as usize].buffer()
    }

    /// The counters, the completion check's included.
    pub(crate) fn stats(&self) -> UploadStats {
        UploadStats {
            poll_errors: self.completion.poll_errors,
            polls: self.completion.polls,
            ..self.stats
        }
    }

    /// Whether a wait timed out since the last call: the window then asks
    /// for a resync.
    pub(crate) const fn take_resync(&mut self) -> bool {
        let resync = self.resync;
        self.resync = false;
        resync
    }

    fn timed_out(&mut self) {
        self.stats.upload_wait_timeouts += 1;
        self.resync = true;
    }

    /// From now on every write is refused: the device is lost.
    pub(crate) fn set_lost(&mut self) {
        self.lost = true;
    }

    /// Run the frame's completion check if it has not run: whether the
    /// frame writes in place.
    pub(crate) fn begin_frame(&mut self, shared: &DeviceShared) -> bool {
        if self.mode == Mode::Undecided {
            let done = self.route == UploadRoute::QueueWrite
                || self.completion.check(shared, Duration::ZERO);
            self.mode = if done { Mode::InPlace } else { Mode::Staged };
        }
        self.mode == Mode::InPlace
    }

    /// Before a staged write of at most `bound` bytes: make a region of the
    /// ring active with that much room, or, when none can hold it, submit
    /// the frame's staged copies, wait for the GPU (bounded, counted) and
    /// write the rest of the frame in place.
    pub(crate) fn reserve(&mut self, shared: &DeviceShared, bound: u64) {
        // A frame with nothing to write takes no region, so never waits.
        if bound == 0 || self.mode != Mode::Staged || self.lost {
            return;
        }
        let Some(ring) = self.staging.as_mut() else {
            return;
        };
        if !ring.is_active() && bound <= ring.region_bytes() {
            let acquired = ring.acquire(self.seq + 1, &mut self.completion, shared);
            if acquired.waited {
                self.stats.upload_waits += 1;
                self.stats.upload_wait_us += acquired.wait_us;
            }
            if acquired.timed_out {
                self.stats.upload_wait_timeouts += 1;
                self.resync = true;
            }
        }
        if ring.room() < bound {
            self.flush_and_wait(shared);
        }
    }

    /// Submit the staged copies so far on their own and wait for the
    /// window's last submission; the rest of the frame writes in place.
    fn flush_and_wait(&mut self, shared: &DeviceShared) {
        let start = Instant::now();
        if !self.copies.is_empty() {
            let mut encoder = gpu::encoder(shared.device());
            self.encode_copies(&mut encoder);
            let index = gpu::submit(shared, encoder);
            self.submitted(index);
        }
        let done = self.completion.check(shared, WAIT_BOUND);
        self.stats.upload_waits += 1;
        self.stats.upload_wait_us += start.elapsed().as_micros() as u64;
        if !done {
            self.timed_out();
        }
        self.mode = Mode::InPlace;
    }

    /// Run `write` against `slab` on the frame's route. The completion
    /// check must have run ([`Self::begin_frame`]), and a staged frame must
    /// have reserved room ([`Self::reserve`]).
    pub(crate) fn batch<R>(
        &mut self,
        queue: &wgpu::Queue,
        slab: SlabId,
        write: impl FnOnce(&mut dyn Sink) -> R,
    ) -> R {
        debug_assert!(self.mode != Mode::Undecided, "begin_frame runs first");
        let mut write = Some(write);
        let mut run = |sink: &mut dyn Sink| (write.take().expect("runs once"))(sink);
        let mut tally = Tally::default();
        let mut staged = false;
        let result = if self.lost {
            None
        } else {
            match (&mut self.slabs[slab as usize], self.mode) {
                (Slab::Plain(buffer), _) => {
                    let mut sink = Queued {
                        queue,
                        buffer,
                        tally: Tally::default(),
                    };
                    let result = run(&mut sink);
                    self.stats.bytes_queue_written += sink.tally.written;
                    tally = sink.tally;
                    Some(result)
                }
                (Slab::Mapped(mapped), Mode::InPlace) => mapped.open(|window| {
                    let mut sink = InPlace {
                        window,
                        tally: Tally::default(),
                    };
                    let result = run(&mut sink);
                    tally = sink.tally;
                    result
                }),
                (Slab::Mapped(mapped), _) => {
                    let slab_len = mapped.buffer().size();
                    let copies = &mut self.copies;
                    self.staging.as_mut().and_then(|ring| {
                        ring.open(|window, cursor, end| {
                            let mut sink = Staging {
                                window,
                                cursor,
                                end,
                                copies,
                                slab,
                                slab_len,
                                tally: Tally::default(),
                            };
                            let result = run(&mut sink);
                            tally = sink.tally;
                            staged = true;
                            result
                        })
                    })
                }
            }
        };
        let result = result.unwrap_or_else(|| {
            let mut refused = Refused(Tally::default());
            let result = run(&mut refused);
            tally.refused += refused.0.refused;
            result
        });
        if staged {
            self.stats.bytes_staged += tally.written;
            if tally.written > 0 && !self.staged_this_frame {
                self.staged_this_frame = true;
                self.stats.frames_staged += 1;
            }
        } else if self.route == UploadRoute::Mapped {
            self.stats.bytes_in_place += tally.written;
        }
        self.stats.writes_refused += tally.refused;
        result
    }

    /// Encode the frame's staged copies, in write order.
    pub(crate) fn encode_copies(&mut self, encoder: &mut wgpu::CommandEncoder) {
        let Some(ring) = self.staging.as_ref() else {
            return;
        };
        for copy in self.copies.drain(..) {
            gpu::copy_buffer(
                encoder,
                ring.buffer(),
                copy.source,
                self.slabs[copy.slab as usize].buffer(),
                copy.destination,
                copy.len,
            );
        }
    }

    /// A submission that may read the slabs or the ring went out as
    /// `index`.
    fn submitted(&mut self, index: wgpu::SubmissionIndex) {
        self.seq += 1;
        if let Some(ring) = self.staging.as_mut() {
            ring.submitted(self.seq, &index);
        }
        self.completion.submitted(self.seq, index);
    }

    /// The frame was submitted as `index`: the next frame runs its own
    /// completion check.
    pub(crate) fn end_frame(&mut self, index: wgpu::SubmissionIndex) {
        self.submitted(index);
        self.mode = Mode::Undecided;
        self.staged_this_frame = false;
    }

    /// Wait (bounded) until every submission so far is complete, outside
    /// the frame flow and uncounted: for measurement reads. Whether it is.
    /// It waits on either route: [`Self::end_frame`] notes every frame.
    pub(crate) fn settle(&mut self, shared: &DeviceShared) -> bool {
        self.completion.check(shared, WAIT_BOUND)
    }

    /// One zero-timeout completion check outside the frame flow: whether
    /// every submission so far is complete. Measured by the bench.
    pub(crate) fn poll_completion(&mut self, shared: &DeviceShared) -> bool {
        self.route == UploadRoute::QueueWrite || self.completion.check(shared, Duration::ZERO)
    }
}
