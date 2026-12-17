//! How a window's bytes reach its GPU slabs and textures.
//!
//! - **Mapped** (the product route): slabs are persistently mapped shared
//!   buffers. At the start of each frame one zero-timeout completion check
//!   asks whether the window's last submission is done. If it is, the
//!   frame's writes are copied in place. If not, the frame is **staged**:
//!   its writes into ranges an unfinished submission may read go into the
//!   staging ring, and one copy per merged range is encoded ahead of the
//!   frame's draws, counted. Writes into fresh blocks (ones the store
//!   handed out from space no unfinished submission reads,
//!   [`Uploader::batch_fresh`]) still go in place. A frame takes a ring
//!   region only at its first staged write, so one whose writes are all
//!   fresh never waits. No frame-path write waits for the GPU while it is
//!   fewer than three submissions behind; past that the ring's wait is
//!   back-pressure, counted as `ring_waits`.
//! - **Textures** always take the staging ring ([`Uploader::stage_texture`]),
//!   whatever the frame's mode: one `copy_buffer_to_texture` per write.
//! - **QueueWrite** (degraded, reported): no mappable buffers, a device
//!   that is not Metal (the noop backend in tests), or forced. One
//!   `queue.write_buffer` or `queue.write_texture` per write; each
//!   allocates inside wgpu. On wgpu 31 a submit that follows a queue write
//!   also commits one more Metal command buffer, which holds the writes'
//!   barriers.

pub(crate) mod completion;
pub(crate) mod mapped;
mod staged;

use std::time::{Duration, Instant};

use completion::Completion;
use mapped::{MappedSlab, MappedWindow};
use staged::StagingRing;
pub(crate) use staged::WAIT_BOUND;

use crate::device::{DeviceShared, LockWaits};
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
    Lines = 4,
    Dashes = 5,
    /// The order ring (`encode`).
    Order = 6,
    Glyphs = 7,
    /// The slot table (`atlas`).
    Slots = 8,
    /// Overlay-band emitter records (`KindId::Emitter`).
    Emitters = 9,
    /// Overlay-band planned-time uniform (`EmitterGlobals`).
    EmitterGlobals = 10,
    /// Series range points (`store::RangeStore`).
    Points = 11,
    /// Series range headers, 16 bytes a range index.
    RangeHeaders = 12,
    /// Series-draw records (`KindId::SeriesDraw`).
    SeriesDraws = 13,
}

impl SlabId {
    /// Every slab (a simulated content loss garbles them all).
    #[cfg(feature = "testing")]
    pub(crate) const ALL: [Self; SLABS] = [
        Self::Globals,
        Self::Rows,
        Self::Palette,
        Self::Quads,
        Self::Lines,
        Self::Dashes,
        Self::Order,
        Self::Glyphs,
        Self::Slots,
        Self::Emitters,
        Self::EmitterGlobals,
        Self::Points,
        Self::RangeHeaders,
        Self::SeriesDraws,
    ];
}

pub(crate) const SLABS: usize = 14;

/// A slab: mapped on the product route, plain on the degraded one, or
/// unallocated for lazy slabs until first use.
enum Slab {
    Mapped(MappedSlab),
    Plain(wgpu::Buffer),
    Unallocated,
}

impl Slab {
    fn buffer(&self) -> &wgpu::Buffer {
        match self {
            Self::Mapped(slab) => slab.buffer(),
            Self::Plain(buffer) => buffer,
            Self::Unallocated => panic!("lazy slab used before allocation"),
        }
    }
}

/// One slab's size, usage, and whether it is allocated lazily on first use.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SlabSpec {
    pub(crate) label: &'static str,
    pub(crate) size: u64,
    pub(crate) usage: wgpu::BufferUsages,
    pub(crate) lazy: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The completion check has not run for this frame.
    Undecided,
    /// Writes go straight into the slabs.
    InPlace,
    /// Writes into ranges that may still be read go into the staging ring.
    Staged,
}

/// The smallest write the window makes: every record kind, resolved row,
/// palette entry and the frame globals are whole multiples of 16 bytes. It
/// bounds a region's staged copies at `region_bytes / 16`.
const MIN_STAGED_WRITE: u64 = 16;

/// Texture copies one frame can stage.
const TEXTURE_COPIES: usize = 256;

/// One copy from the staging ring into a slab.
#[derive(Debug, Clone, Copy)]
struct StagedCopy {
    source: u64,
    slab: SlabId,
    destination: u64,
    len: u64,
}

/// One copy of staged rows into a texture.
#[derive(Debug, Clone)]
struct TextureCopy {
    source: u64,
    pitch: u32,
    rows: u32,
    texture: wgpu::Texture,
    mip_level: u32,
    origin: wgpu::Origin3d,
    size: wgpu::Extent3d,
}

/// A texture write: where in which texture, and the bytes, packed rows of
/// `size.width` texels.
#[derive(Debug, Clone, Copy)]
pub struct TextureWrite<'a> {
    /// The texture; it needs `COPY_DST` usage.
    pub texture: &'a wgpu::Texture,
    /// Its mip level.
    pub mip_level: u32,
    /// The texel the write starts at (depth 0 for a 2D texture).
    pub origin: wgpu::Origin3d,
    /// Texels written (depth 1 for a 2D texture).
    pub size: wgpu::Extent3d,
    /// `size.height` rows of `size.width` texels, packed, in the texture's
    /// format (an uncompressed, single-aspect colour format).
    pub data: &'a [u8],
}

/// Cumulative upload counters.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct UploadStats {
    /// Frames that staged a write.
    pub frames_staged: u64,
    /// Bytes copied straight into mapped slabs.
    pub bytes_in_place: u64,
    /// Of those, bytes written into fresh blocks of a staged frame.
    pub bytes_fresh: u64,
    /// Bytes written into the staging ring for slabs.
    pub bytes_staged: u64,
    /// Bytes handed to `queue.write_buffer` or `queue.write_texture`.
    pub bytes_queue_written: u64,
    /// Copies encoded from the staging ring: buffer and texture copies.
    /// Each costs about one wgpu allocation (advisory; never gated).
    pub staged_copies: u64,
    /// Texture writes made, and their bytes (rows as given, without the
    /// ring's row padding).
    pub texture_writes: u64,
    /// Bytes of those writes.
    pub texture_bytes: u64,
    /// Times the upload path waited for the GPU other than for a ring
    /// region: a frame's writes too large for any region, a full free
    /// queue.
    pub upload_waits: u64,
    /// Microseconds spent in those waits.
    pub upload_wait_us: u64,
    /// Times a staged write waited for its ring region, whose last
    /// submission was still running: the GPU three submissions behind.
    /// Back-pressure on a frame loop that outruns the GPU, not a write
    /// fence.
    pub ring_waits: u64,
    /// Microseconds spent in those waits.
    pub ring_wait_us: u64,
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
    /// Frames that began while a composite's overlay-band draws had not
    /// been noted (`WindowRenderer::note_band_submission`): a host that
    /// skipped the note. A debug build panics there; a release build
    /// waits for every submission so far (counted in
    /// [`Self::upload_waits`] too) instead of writing unfenced.
    pub unnoted_band_waits: u64,
}

/// Where one batch of writes goes; the window's code writes through it.
pub(crate) trait Sink {
    /// Write `bytes` at `offset` in the batch's slab.
    fn write(&mut self, offset: u64, bytes: &[u8]);
}

/// A batch of writes specialized over the concrete [`Sink`] (in-place, staged,
/// queue-written, or refused) so hot record-upload loops devirtualize
/// `sink.write` and hoist mapped buffer bounds out of the inner loop.
pub(crate) trait WriteBatch {
    type Output;
    fn write<S: Sink>(self, sink: &mut S) -> Self::Output;
}

struct FnBatch<F>(F);

impl<R, F: FnOnce(&mut dyn Sink) -> R> WriteBatch for FnBatch<F> {
    type Output = R;

    #[inline]
    fn write<S: Sink>(self, sink: &mut S) -> R {
        (self.0)(sink)
    }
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
    #[inline]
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
    #[inline]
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
            // The room `reserve` noted was taken before the batch; this is
            // a bug guard.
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

/// Which submissions are done, for the store's retirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct Fence {
    /// Every submission up to this one is complete.
    pub(crate) done: u64,
    /// The last submission made; the frame being built goes out as the next.
    pub(crate) last: u64,
}

impl Fence {
    /// The submission the frame being built will go out as.
    pub(crate) const fn open(self) -> u64 {
        self.last + 1
    }
}

/// How a batch routes its writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Route {
    /// By the frame's mode.
    Frame,
    /// In place whatever the mode: the ranges are fresh.
    Fresh,
}

/// The window's slabs, its completion check and its staging ring.
pub(crate) struct Uploader {
    route: UploadRoute,
    slabs: [Slab; SLABS],
    /// Each slab's label and usage, for a growth.
    specs: [SlabSpec; SLABS],
    staging: Option<StagingRing>,
    completion: Completion,
    mode: Mode,
    copies: Vec<StagedCopy>,
    textures: Vec<TextureCopy>,
    /// Bytes [`Self::reserve`] noted for staged writes, not yet taken.
    reserved: u64,
    /// Submissions so far; the last one's number is `seq`.
    seq: u64,
    staged_this_frame: bool,
    lost: bool,
    /// A wait timed out since the last [`Self::take_resync`].
    resync: bool,
    lock: LockWaits,
    stats: UploadStats,
}

impl Uploader {
    /// Create the slabs on `route`; falls back to [`UploadRoute::QueueWrite`]
    /// when a slab cannot be mapped.
    pub(crate) fn new(
        device: &wgpu::Device,
        route: UploadRoute,
        specs: &[SlabSpec; SLABS],
        staging_region_bytes: u64,
    ) -> Self {
        let mapped = (route == UploadRoute::Mapped)
            .then(|| {
                let mut slabs = Vec::with_capacity(SLABS);
                for spec in specs {
                    if spec.lazy {
                        slabs.push(Slab::Unallocated);
                        continue;
                    }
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
                    if spec.lazy {
                        Slab::Unallocated
                    } else {
                        Slab::Plain(device.create_buffer(&wgpu::BufferDescriptor {
                            label: Some(spec.label),
                            size: spec.size,
                            usage: spec.usage | wgpu::BufferUsages::COPY_DST,
                            mapped_at_creation: false,
                        }))
                    }
                }),
                None,
            ),
        };
        Self {
            route,
            slabs,
            specs: *specs,
            staging,
            completion: Completion::default(),
            mode: Mode::Undecided,
            // Every flush drains it and one region holds at most this many
            // writes, so it never grows.
            copies: Vec::with_capacity((staging_region_bytes / MIN_STAGED_WRITE) as usize),
            textures: Vec::with_capacity(TEXTURE_COPIES),
            reserved: 0,
            seq: 0,
            staged_this_frame: false,
            lost: false,
            resync: false,
            lock: LockWaits::default(),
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

    /// Whether `slab` has been allocated on the GPU.
    pub(crate) fn has_slab(&self, slab: SlabId) -> bool {
        !matches!(self.slabs[slab as usize], Slab::Unallocated)
    }

    /// Allocate a lazy slab on first use; returns whether it was newly created.
    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_slab(&mut self, device: &wgpu::Device, slab: SlabId) -> bool {
        self.ensure_slab_of(device, slab, 0)
    }

    /// [`Self::ensure_slab`] of at least `size` bytes: a lazy slab whose
    /// first use already needs more than its first size is made at that
    /// size, with no growth (no wait, no copy) after it. A slab already
    /// made is left as it is.
    #[cold]
    #[inline(never)]
    pub(crate) fn ensure_slab_of(
        &mut self,
        device: &wgpu::Device,
        slab: SlabId,
        size: u64,
    ) -> bool {
        if !matches!(self.slabs[slab as usize], Slab::Unallocated) {
            return false;
        }
        let spec = &mut self.specs[slab as usize];
        spec.size = spec.size.max(size);
        let spec = *spec;
        let usage = spec.usage | wgpu::BufferUsages::COPY_DST;
        let created = if self.route == UploadRoute::Mapped {
            MappedSlab::new(device, spec.label, spec.size, usage).map(Slab::Mapped)
        } else {
            None
        }
        .unwrap_or_else(|| {
            Slab::Plain(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(spec.label),
                size: spec.size,
                usage,
                mapped_at_creation: false,
            }))
        });
        self.slabs[slab as usize] = created;
        true
    }

    /// The counters, the completion check's included.
    pub(crate) fn stats(&self) -> UploadStats {
        UploadStats {
            poll_errors: self.completion.poll_errors,
            polls: self.completion.polls,
            ..self.stats
        }
    }

    /// The window's waits for the device's maintain lock.
    pub(crate) const fn lock_waits(&self) -> LockWaits {
        self.lock
    }

    /// Which submissions are done.
    pub(crate) const fn fence(&self) -> Fence {
        Fence {
            done: self.completion.done_through(),
            last: self.seq,
        }
    }

    /// Whether the frame writes everything in place.
    pub(crate) fn in_place(&self) -> bool {
        self.mode != Mode::Staged
    }

    /// Whether a wait timed out since the last call: the window then asks
    /// for a resync.
    pub(crate) const fn take_resync(&mut self) -> bool {
        let resync = self.resync;
        self.resync = false;
        resync
    }

    /// Whether a wait timed out since the last [`Self::take_resync`]: a
    /// buffer or region may have been reused while the GPU read it, so the
    /// target a frame drew is not trusted.
    pub(crate) const fn resync_pending(&self) -> bool {
        self.resync
    }

    fn timed_out(&mut self) {
        self.stats.upload_wait_timeouts += 1;
        self.resync = true;
    }

    /// A wait timed out, as if the GPU had stalled past the bound. For
    /// tests.
    #[cfg(feature = "testing")]
    pub(crate) fn time_out(&mut self) {
        self.timed_out();
    }

    /// From now on every write is refused: the device is lost.
    pub(crate) fn set_lost(&mut self) {
        self.lost = true;
    }

    /// Note an external submission (`index`, e.g. the caller's composite pass
    /// drawing overlay-band records from this window's slabs) so subsequent
    /// completion checks, in-place write gates, and block retirements wait
    /// for it.
    pub(crate) fn note_external_submission(&mut self, index: wgpu::SubmissionIndex) {
        self.seq += 1;
        self.completion.submitted(self.seq, index);
        if self.mode == Mode::InPlace {
            self.mode = Mode::Undecided;
        }
    }

    /// A composite read this window's slabs in a submission the host never
    /// noted ([`Self::note_external_submission`]): submit an empty command
    /// buffer, which the queue orders after every submission so far (the
    /// composite's included), note it as the window's own and wait for it
    /// (bounded, counted). Every later in-place write and block retirement
    /// then follows the composite's completion, as if it had been noted.
    /// Called between frames only (the mode is undecided there).
    #[cold]
    #[inline(never)]
    pub(crate) fn fence_unnoted(&mut self, shared: &DeviceShared) {
        self.stats.unnoted_band_waits += 1;
        if self.lost || shared.is_lost() {
            // A lost device runs nothing more: no composite to wait for, and
            // no submit (wgpu would report it as an error).
            return;
        }
        let encoder = gpu::encoder(shared.device());
        // `None`: nothing was submitted, the device is lost (it was not a
        // moment ago): no composite runs on it to wait for.
        let Some(index) = gpu::submit(shared, encoder, &mut self.lock) else {
            return;
        };
        self.note_external_submission(index);
        self.wait_idle(shared);
    }

    /// Run the frame's completion check if it has not run: whether the
    /// frame writes in place.
    pub(crate) fn begin_frame(&mut self, shared: &DeviceShared) -> bool {
        if self.mode == Mode::Undecided {
            let done = self.route == UploadRoute::QueueWrite
                || self
                    .completion
                    .check(shared, Duration::ZERO, &mut self.lock);
            self.mode = if done { Mode::InPlace } else { Mode::Staged };
        }
        self.mode == Mode::InPlace
    }

    /// Before writes of at most `bound` bytes, any of which may be staged:
    /// note the room, which covers the batches that follow until the next
    /// call or the frame's submit. Nothing is taken here. The first batch
    /// that stages ([`Self::batch`] on a staged frame) takes it
    /// ([`Self::take_reserved`]), so a frame whose writes are all fresh, or
    /// in place, never takes a ring region and never waits for one.
    pub(crate) const fn reserve(&mut self, bound: u64) {
        self.reserved = bound;
    }

    /// Make a region of the ring active with the room [`Self::reserve`]
    /// noted. When the active region is too full but a region holds the
    /// bound, its copies are submitted on their own and the next region
    /// taken: free for a frame's first flush, while a second comes back to
    /// the running frame's region and waits for it when that frame staged
    /// (bounded, counted as a ring wait). When no region holds the bound,
    /// the frame's staged copies are submitted, the GPU waited for
    /// (bounded, counted) and the rest of the frame written in place.
    fn take_reserved(&mut self, shared: &DeviceShared) {
        let bound = std::mem::take(&mut self.reserved);
        if bound == 0 || self.mode != Mode::Staged || self.lost {
            return;
        }
        if self.activate(shared, bound) {
            return;
        }
        if self
            .staging
            .as_ref()
            .is_some_and(|ring| ring.is_active() && bound <= ring.region_bytes())
        {
            // The active region is too full: send its copies now and take
            // the next region.
            self.flush_copies(shared);
            if self.activate(shared, bound) {
                return;
            }
        }
        self.wait_idle(shared);
    }

    /// Make a region active with `bound` bytes of room if one can hold
    /// them: whether one does.
    fn activate(&mut self, shared: &DeviceShared, bound: u64) -> bool {
        let Some(ring) = self.staging.as_mut() else {
            return false;
        };
        if !ring.is_active() && bound <= ring.region_bytes() {
            let acquired = ring.acquire(self.seq + 1, &mut self.completion, shared, &mut self.lock);
            if acquired.waited {
                // Back-pressure: the GPU is three submissions behind.
                self.stats.ring_waits += 1;
                self.stats.ring_wait_us += acquired.wait_us;
            }
            if acquired.timed_out {
                self.stats.upload_wait_timeouts += 1;
                self.resync = true;
            }
        }
        ring.room() >= bound
    }

    /// Submit the staged copies so far on their own and wait for the
    /// window's last submission (bounded, counted); the rest of the frame
    /// writes in place, and every freed block can be retired.
    pub(crate) fn wait_idle(&mut self, shared: &DeviceShared) {
        let start = Instant::now();
        if !self.copies.is_empty() || !self.textures.is_empty() {
            let mut encoder = gpu::encoder(shared.device());
            self.encode_copies(&mut encoder);
            let index = gpu::submit(shared, encoder, &mut self.lock);
            self.submitted(index);
        }
        let done = self.completion.check(shared, WAIT_BOUND, &mut self.lock);
        self.stats.upload_waits += 1;
        self.stats.upload_wait_us += start.elapsed().as_micros() as u64;
        if !done {
            self.timed_out();
        }
        if self.mode != Mode::Undecided {
            self.mode = Mode::InPlace;
        }
    }

    /// Replace `slab` with one of `size` bytes holding the old one's first
    /// `keep` bytes: a slab growth, a transition frame. The staged copies
    /// so far land first and the GPU is waited for (bounded, counted as an
    /// upload wait), the old bytes are copied on the GPU and waited for
    /// again, and the rest of the frame writes in place. The window's bind
    /// group names the old buffer until it is made again.
    pub(crate) fn grow(&mut self, shared: &DeviceShared, slab: SlabId, size: u64, keep: u64) {
        if self.lost {
            return;
        }
        if matches!(self.slabs[slab as usize], Slab::Unallocated) {
            self.ensure_slab(shared.device(), slab);
        }
        self.wait_idle(shared);
        let SlabSpec { label, usage, .. } = self.specs[slab as usize];
        let device = shared.device();
        let old = &self.slabs[slab as usize];
        let size = size.max(old.buffer().size());
        let new = match old {
            Slab::Mapped(_) => {
                MappedSlab::new(device, label, size, usage | wgpu::BufferUsages::COPY_DST)
                    .map(Slab::Mapped)
            }
            Slab::Plain(_) | Slab::Unallocated => None,
        };
        let new = new.unwrap_or_else(|| {
            Slab::Plain(device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }))
        });
        let keep = keep.min(old.buffer().size()) & !(wgpu::COPY_BUFFER_ALIGNMENT - 1);
        if keep > 0 {
            let mut encoder = gpu::encoder(device);
            gpu::copy_buffer(&mut encoder, old.buffer(), 0, new.buffer(), 0, keep);
            let index = gpu::submit(shared, encoder, &mut self.lock);
            self.submitted(index);
            if !self.completion.check(shared, WAIT_BOUND, &mut self.lock) {
                self.timed_out();
            }
        }
        self.specs[slab as usize].size = size;
        self.slabs[slab as usize] = new;
    }

    /// Run `write` against `slab` on the frame's route. The completion
    /// check must have run ([`Self::begin_frame`]), and a staged frame must
    /// have noted its room ([`Self::reserve`]); a staged batch takes it
    /// first, so the caller opens one only when it writes something.
    pub(crate) fn batch<R>(
        &mut self,
        shared: &DeviceShared,
        slab: SlabId,
        write: impl FnOnce(&mut dyn Sink) -> R,
    ) -> R {
        self.batch_on(shared, slab, Route::Frame, FnBatch(write))
    }

    /// Run `write` against `slab` on the frame's route, monomorphized over the
    /// concrete [`Sink`] for hot multi-record upload passes.
    pub(crate) fn batch_with<W: WriteBatch>(
        &mut self,
        shared: &DeviceShared,
        slab: SlabId,
        write: W,
    ) -> W::Output {
        self.batch_on(shared, slab, Route::Frame, write)
    }

    /// Run `write` against `slab` in place, whatever the frame's mode: for
    /// fresh blocks, which no submission made so far reads. Their writes
    /// cannot race the GPU, so they need no staging and take no region.
    pub(crate) fn batch_fresh<R>(
        &mut self,
        shared: &DeviceShared,
        slab: SlabId,
        write: impl FnOnce(&mut dyn Sink) -> R,
    ) -> R {
        self.batch_on(shared, slab, Route::Fresh, FnBatch(write))
    }

    /// Run `write` against `slab` in place, monomorphized over the concrete
    /// [`Sink`], for hot fresh-block multi-record upload passes.
    pub(crate) fn batch_fresh_with<W: WriteBatch>(
        &mut self,
        shared: &DeviceShared,
        slab: SlabId,
        write: W,
    ) -> W::Output {
        self.batch_on(shared, slab, Route::Fresh, write)
    }

    #[cold]
    #[inline(never)]
    fn write_queued<W: WriteBatch>(
        queue: &wgpu::Queue,
        buffer: &wgpu::Buffer,
        write: W,
    ) -> (W::Output, Tally) {
        let mut sink = Queued {
            queue,
            buffer,
            tally: Tally::default(),
        };
        let result = write.write(&mut sink);
        (result, sink.tally)
    }

    #[cold]
    #[inline(never)]
    fn write_refused<W: WriteBatch>(write: W) -> (W::Output, u64) {
        let mut refused = Refused(Tally::default());
        let result = write.write(&mut refused);
        (result, refused.0.refused)
    }

    fn batch_on<W: WriteBatch>(
        &mut self,
        shared: &DeviceShared,
        slab: SlabId,
        route: Route,
        write: W,
    ) -> W::Output {
        debug_assert!(self.mode != Mode::Undecided, "begin_frame runs first");
        if route == Route::Frame && matches!(self.slabs[slab as usize], Slab::Mapped(_)) {
            // The frame's first staged write: take its region now (or, when
            // none holds the bound, wait for the GPU and go in place).
            self.take_reserved(shared);
        }
        let queue = shared.queue();
        let mut write = Some(write);
        let mut tally = Tally::default();
        let mut staged = false;
        let in_place = self.mode == Mode::InPlace || route == Route::Fresh;
        let result = if self.lost {
            None
        } else {
            match &mut self.slabs[slab as usize] {
                Slab::Plain(buffer) => {
                    let (result, queued_tally) =
                        Self::write_queued(queue, buffer, write.take().expect("runs once"));
                    self.stats.bytes_queue_written += queued_tally.written;
                    tally = queued_tally;
                    Some(result)
                }
                Slab::Mapped(mapped) if in_place => mapped.open(|window| {
                    let mut sink = InPlace {
                        window,
                        tally: Tally::default(),
                    };
                    let result = write.take().expect("runs once").write(&mut sink);
                    tally = sink.tally;
                    result
                }),
                Slab::Mapped(mapped) => {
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
                            let result = write.take().expect("runs once").write(&mut sink);
                            tally = sink.tally;
                            staged = true;
                            result
                        })
                    })
                }
                Slab::Unallocated => None,
            }
        };
        let result = result.unwrap_or_else(|| {
            let (result, refused) = Self::write_refused(write.take().expect("runs once"));
            tally.refused += refused;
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
            if self.mode == Mode::Staged {
                self.stats.bytes_fresh += tally.written;
            }
        }
        self.stats.writes_refused += tally.refused;
        result
    }

    /// Stage a texture write: its rows go into the staging ring, whatever
    /// the frame's mode, and one `copy_buffer_to_texture` is encoded ahead
    /// of the frame's draws (a full copy list or region is submitted first,
    /// on its own, which waits as [`Self::take_reserved`]'s flush does). On the
    /// degraded route it is a `queue.write_texture`.
    /// Whether it was taken: a write refused (too large for a region, a
    /// lost device, a malformed write) is counted in `writes_refused`.
    pub(crate) fn stage_texture(
        &mut self,
        shared: &DeviceShared,
        write: &TextureWrite<'_>,
    ) -> bool {
        debug_assert!(self.mode != Mode::Undecided, "begin_frame runs first");
        let taken = self.stage_texture_inner(shared, write);
        if taken {
            self.stats.texture_writes += 1;
            self.stats.texture_bytes += write.data.len() as u64;
        } else {
            self.stats.writes_refused += 1;
        }
        taken
    }

    fn stage_texture_inner(&mut self, shared: &DeviceShared, write: &TextureWrite<'_>) -> bool {
        let texel = write.texture.format().block_copy_size(None);
        let (Some(texel), false) = (texel, self.lost) else {
            return false;
        };
        let rows = u64::from(write.size.height) * u64::from(write.size.depth_or_array_layers);
        let row_bytes = u64::from(write.size.width) * u64::from(texel);
        if row_bytes == 0 || rows == 0 || write.data.len() as u64 != row_bytes * rows {
            return false;
        }
        if self.route == UploadRoute::QueueWrite {
            gpu::write_texture(
                shared.queue(),
                wgpu::TexelCopyTextureInfo {
                    texture: write.texture,
                    mip_level: write.mip_level,
                    origin: write.origin,
                    aspect: wgpu::TextureAspect::All,
                },
                write.data,
                wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row_bytes as u32),
                    rows_per_image: Some(write.size.height),
                },
                write.size,
            );
            self.stats.bytes_queue_written += write.data.len() as u64;
            return true;
        }
        let pitch = row_bytes.next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
        // Room for the rows and the alignment of their start.
        let bound = pitch * rows + u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        if self.textures.len() == self.textures.capacity() {
            // The list is full: send what it holds now.
            self.flush_copies(shared);
        }
        if !self.activate(shared, bound) {
            // The active region is too full: send its copies now, so the
            // write takes the next region.
            if self
                .staging
                .as_ref()
                .is_none_or(|ring| bound > ring.region_bytes())
            {
                return false;
            }
            self.flush_copies(shared);
            if !self.activate(shared, bound) {
                return false;
            }
        }
        let Some(ring) = self.staging.as_mut() else {
            return false;
        };
        let source = ring
            .open(|window, cursor, end| {
                StagingRing::push_rows(window, cursor, end, write.data, row_bytes, pitch, rows)
            })
            .flatten();
        let Some(source) = source else {
            return false;
        };
        self.textures.push(TextureCopy {
            source,
            pitch: pitch as u32,
            rows: write.size.height,
            texture: write.texture.clone(),
            mip_level: write.mip_level,
            origin: write.origin,
            size: write.size,
        });
        true
    }

    /// For a frame that draws nothing: submit the copies staged so far,
    /// if any, or drop them on a lost device.
    pub(crate) fn flush_pending(&mut self, shared: &DeviceShared) {
        if self.lost {
            self.copies.clear();
            self.textures.clear();
        } else if !self.copies.is_empty() || !self.textures.is_empty() {
            self.flush_copies(shared);
        }
    }

    /// End a frame that submits no frame (an identical composite): its
    /// staged copies, if any, are submitted on their own (whether they
    /// were), and the next frame runs its own completion check.
    pub(crate) fn end_unsubmitted(&mut self, shared: &DeviceShared) -> bool {
        let alone = !self.lost && (!self.copies.is_empty() || !self.textures.is_empty());
        self.flush_pending(shared);
        self.mode = Mode::Undecided;
        self.staged_this_frame = false;
        self.reserved = 0;
        alone
    }

    /// Submit the copies staged so far on their own, closing the active
    /// region.
    fn flush_copies(&mut self, shared: &DeviceShared) {
        let mut encoder = gpu::encoder(shared.device());
        self.encode_copies(&mut encoder);
        let index = gpu::submit(shared, encoder, &mut self.lock);
        self.submitted(index);
    }

    /// Encode the frame's staged copies, in write order: the buffer copies,
    /// then the texture copies.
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
            self.stats.staged_copies += 1;
        }
        for copy in self.textures.drain(..) {
            gpu::copy_to_texture(
                encoder,
                wgpu::TexelCopyBufferInfo {
                    buffer: ring.buffer(),
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: copy.source,
                        bytes_per_row: Some(copy.pitch),
                        rows_per_image: Some(copy.rows),
                    },
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &copy.texture,
                    mip_level: copy.mip_level,
                    origin: copy.origin,
                    aspect: wgpu::TextureAspect::All,
                },
                copy.size,
            );
            self.stats.staged_copies += 1;
        }
    }

    /// A submission that may read the slabs or the ring went out as
    /// `index`.
    ///
    /// `None`: nothing was submitted, because the device is lost
    /// ([`DeviceShared::submit`]). The GPU reads nothing for it, so no
    /// completion check waits for it and the active ring region closes
    /// free; but the staged copies it carried never land, so the slabs no
    /// longer hold what the window wrote, and a resync is asked for (a lost
    /// window writes nothing more anyway).
    fn submitted(&mut self, index: Option<wgpu::SubmissionIndex>) {
        let Some(index) = index else {
            if let Some(ring) = self.staging.as_mut() {
                ring.not_submitted();
            }
            self.resync = true;
            return;
        };
        self.seq += 1;
        if let Some(ring) = self.staging.as_mut() {
            ring.submitted(self.seq, &index);
        }
        self.completion.submitted(self.seq, index);
    }

    /// Submit the frame's `encoder` (its copies already encoded): the next
    /// frame runs its own completion check. `None` when nothing was
    /// submitted (the device is lost; [`Self::submitted`]).
    pub(crate) fn submit_frame(
        &mut self,
        shared: &DeviceShared,
        encoder: wgpu::CommandEncoder,
    ) -> Option<wgpu::SubmissionIndex> {
        let index = gpu::submit(shared, encoder, &mut self.lock);
        self.submitted(index.clone());
        self.mode = Mode::Undecided;
        self.staged_this_frame = false;
        self.reserved = 0;
        index
    }

    /// Wait (bounded) until every submission so far is complete, outside
    /// the frame flow and uncounted: for measurement reads. Whether it is.
    /// It waits on either route: [`Self::submitted`] notes every submission.
    pub(crate) fn settle(&mut self, shared: &DeviceShared) -> bool {
        self.completion.check(shared, WAIT_BOUND, &mut self.lock)
    }

    /// One zero-timeout completion check outside the frame flow: whether
    /// every submission so far is complete. Measured by the bench.
    pub(crate) fn poll_completion(&mut self, shared: &DeviceShared) -> bool {
        self.route == UploadRoute::QueueWrite
            || self
                .completion
                .check(shared, Duration::ZERO, &mut self.lock)
    }
}
