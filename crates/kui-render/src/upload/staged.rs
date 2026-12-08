//! The staging ring: where a frame's writes go when the window's previous
//! frame may still read their range, and the route every texture upload
//! takes.
//!
//! Three regions of one mapped `COPY_SRC` buffer, each tagged with the
//! submission that last copied from it. A staged frame writes its bytes
//! into one region and encodes one copy per merged range at the start of
//! its command buffer: `copy_buffer_to_buffer` into a slab, or
//! `copy_buffer_to_texture` for texture rows. Metal orders those copies
//! after the earlier frames' reads of the same resource (wgpu-hal leaves
//! hazard tracking on). A region is reused only once its submission is
//! complete.

use std::time::{Duration, Instant};

use super::completion::Completion;
use super::mapped::{MappedSlab, MappedWindow};
use crate::device::{DeviceShared, LockWaits};

/// How many regions the ring has.
pub(crate) const REGIONS: usize = 3;

/// The longest the upload path waits for a busy region before going on.
pub(crate) const WAIT_BOUND: Duration = Duration::from_secs(5);

/// The ring.
pub(crate) struct StagingRing {
    slab: MappedSlab,
    region_bytes: u64,
    /// Each region's last user: (frame, submission).
    tags: [Option<(u64, wgpu::SubmissionIndex)>; REGIONS],
    /// The region this frame writes into and its next free byte (absolute).
    active: Option<(usize, u64)>,
}

/// What acquiring a region cost.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Acquired {
    /// The frame waited for a busy region.
    pub(crate) waited: bool,
    /// How long, in microseconds.
    pub(crate) wait_us: u64,
    /// The wait hit its bound: the region is reused while it may still be
    /// read.
    pub(crate) timed_out: bool,
}

impl StagingRing {
    /// A ring of three `region_bytes` regions, or `None` off Metal.
    pub(crate) fn new(device: &wgpu::Device, region_bytes: u64) -> Option<Self> {
        let region_bytes = region_bytes.next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        let slab = MappedSlab::new(
            device,
            "kui staging ring",
            region_bytes * REGIONS as u64,
            wgpu::BufferUsages::COPY_SRC,
        )?;
        Some(Self {
            slab,
            region_bytes,
            tags: [const { None }; REGIONS],
            active: None,
        })
    }

    /// The ring's buffer, the copies' source.
    pub(crate) fn buffer(&self) -> &wgpu::Buffer {
        self.slab.buffer()
    }

    /// Whether a region is active for this frame.
    pub(crate) const fn is_active(&self) -> bool {
        self.active.is_some()
    }

    /// Free bytes left in the active region (0 with none active).
    pub(crate) fn room(&self) -> u64 {
        self.active.map_or(0, |(region, cursor)| {
            (region as u64 + 1) * self.region_bytes - cursor
        })
    }

    /// The size of one region.
    pub(crate) const fn region_bytes(&self) -> u64 {
        self.region_bytes
    }

    /// Make a region active for `frame`: region `frame % 3`, after one more
    /// zero-timeout poll if its last user is not known complete, and a
    /// bounded, counted wait if it is still busy.
    pub(crate) fn acquire(
        &mut self,
        frame: u64,
        completion: &mut Completion,
        shared: &DeviceShared,
        waits: &mut LockWaits,
    ) -> Acquired {
        let region = (frame % REGIONS as u64) as usize;
        let mut acquired = Acquired::default();
        if let Some((used_by, index)) = &self.tags[region]
            && !completion.check_earlier(shared, *used_by, index, Duration::ZERO, waits)
        {
            let start = Instant::now();
            // Bounded: past it the region is reused anyway, so the caller
            // counts the timeout and asks for a resync.
            let done = completion.check_earlier(shared, *used_by, index, WAIT_BOUND, waits);
            acquired = Acquired {
                waited: true,
                wait_us: start.elapsed().as_micros() as u64,
                timed_out: !done,
            };
        }
        self.tags[region] = None;
        self.active = Some((region, region as u64 * self.region_bytes));
        acquired
    }

    /// Append `bytes` to the active region; the absolute source offset, or
    /// `None` when they do not fit (the caller checks [`Self::room`] first).
    pub(crate) fn push(
        window: &mut MappedWindow<'_>,
        cursor: &mut u64,
        end: u64,
        bytes: &[u8],
    ) -> Option<u64> {
        let len = (bytes.len() as u64).next_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT);
        if *cursor + len > end || !window.write(*cursor, bytes) {
            return None;
        }
        let at = *cursor;
        *cursor += len;
        Some(at)
    }

    /// Append `rows` rows of `row_bytes` each from `data` (packed) to the
    /// active region, each row starting `pitch` bytes after the last and
    /// the first at a multiple of `pitch`'s alignment: the layout
    /// `copy_buffer_to_texture` reads. The first row's absolute offset, or
    /// `None` when they do not fit.
    pub(crate) fn push_rows(
        window: &mut MappedWindow<'_>,
        cursor: &mut u64,
        end: u64,
        data: &[u8],
        row_bytes: u64,
        pitch: u64,
        rows: u64,
    ) -> Option<u64> {
        let at = cursor.next_multiple_of(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));
        let len = pitch * rows;
        if at + len > end || data.len() as u64 != row_bytes * rows {
            return None;
        }
        for (row, bytes) in data.chunks_exact(row_bytes as usize).enumerate() {
            if !window.write(at + row as u64 * pitch, bytes) {
                return None;
            }
        }
        *cursor = at + len;
        Some(at)
    }

    /// Run `write` with the active region's writer, its cursor and end;
    /// `None` when no region is active or the ring's buffer is gone.
    pub(crate) fn open<R>(
        &mut self,
        write: impl FnOnce(&mut MappedWindow<'_>, &mut u64, u64) -> R,
    ) -> Option<R> {
        let (region, cursor) = self.active.as_mut()?;
        let end = (*region as u64 + 1) * self.region_bytes;
        self.slab.open(|window| write(window, cursor, end))
    }

    /// The frame's copies were submitted as `index`: tag the active region
    /// and close it.
    pub(crate) fn submitted(&mut self, frame: u64, index: &wgpu::SubmissionIndex) {
        if let Some((region, _)) = self.active.take() {
            self.tags[region] = Some((frame, index.clone()));
        }
    }

    /// The copies were not submitted (the device is lost): close the active
    /// region untagged, since no GPU work reads it.
    pub(crate) fn not_submitted(&mut self) {
        self.active = None;
    }
}
