//! Per-pipeline retained GPU vertex/index buffers for cached
//! `RepaintBoundary` slices.
//!
//! Phase 4 GPU stable-slot allocator: each cache-miss snapshot writes
//! the boundary's tessellated vertex + index data into a dedicated
//! "boundary" buffer at a slot offset; subsequent cache hits emit
//! draw calls directly against the retained GPU data — the CPU side
//! never re-materializes the vertex bytes.
//!
//! Architectural notes:
//!
//! - Boundary data lives in **separate GPU buffers** from the dynamic
//!   per-frame tessellation buffers. The draw loop binds either the
//!   dynamic or boundary buffer per geometry pipeline based on the
//!   batch's [`BufferSource`](super::support::BufferSource).
//! - One [`SlotAllocator`] per buffer manages byte ranges; allocations
//!   grow the underlying buffer on demand (doubling).
//! - Index buffer slot indices store *absolute* vertex offsets into
//!   the boundary vertex buffer (no per-batch base offset needed at
//!   draw time).
//! - Viewport or scale-factor changes invalidate the entire cache (UI
//!   handled by `boundary_cache::CacheVersion`), so this module
//!   exposes a `clear_all()` reset that drops every slot.

use super::slot_allocator::{SlotAllocator, SlotRange};
use super::support::GeometryPipeline;
use super::{Buffer, BufferUsages, Device, Queue};

/// Initial byte capacity per boundary buffer. Picked to comfortably
/// hold the heavy stress example's working set (~24×16 boundaries × a
/// few hundred vertices each) without triggering growth. Growth is
/// contents-preserving (old slots are copied into the replacement
/// buffer at unchanged offsets — audit E8), but it still costs a
/// buffer allocation plus a copy submit mid-frame, so a generous
/// starting size pays off in steady-state performance.
const INITIAL_CAPACITY_BYTES: usize = 32 << 20; // 32 MiB

/// Cap the growth doubling-up loop so a runaway allocation request can't
/// silently exhaust GPU memory. ~64 MiB per buffer is far above any
/// realistic boundary working set.
const MAX_CAPACITY_BYTES: usize = 64 << 20;

/// One pipeline's worth of retained GPU vertex storage plus its slot
/// allocator. The index allocator is kept separately on
/// [`BoundaryBufferSet`] because indices are pipeline-agnostic.
pub(super) struct PipelineBuffer {
    pub(super) buffer: Buffer,
    pub(super) capacity_bytes: usize,
    pub(super) allocator: SlotAllocator,
}

impl PipelineBuffer {
    fn new(device: &Device, label: &str, capacity_bytes: usize) -> Self {
        let buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: capacity_bytes as u64,
            // COPY_SRC so growth can `copy_buffer_to_buffer` the live
            // slots into the replacement buffer (audit E8).
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self {
            buffer,
            capacity_bytes,
            allocator: SlotAllocator::new(capacity_bytes),
        }
    }
}

/// Retained per-boundary GPU storage for the four geometry pipelines
/// plus a shared index buffer.
pub(super) struct BoundaryBufferSet {
    pub(super) unified: PipelineBuffer,
    pub(super) rounded_rect: PipelineBuffer,
    pub(super) line_aa: PipelineBuffer,
    pub(super) path_aa: PipelineBuffer,

    pub(super) index_buffer: Buffer,
    pub(super) index_capacity_bytes: usize,
    pub(super) index_allocator: SlotAllocator,
}

impl BoundaryBufferSet {
    pub(super) fn new(device: &Device) -> Self {
        Self::with_initial_capacity(device, INITIAL_CAPACITY_BYTES)
    }

    /// [`Self::new`] with an explicit per-buffer starting capacity.
    /// Production uses [`INITIAL_CAPACITY_BYTES`]; tests use small
    /// capacities so growth paths can be exercised without multi-MiB
    /// GPU allocations.
    pub(super) fn with_initial_capacity(device: &Device, capacity_bytes: usize) -> Self {
        let index_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_boundary_index_buffer"),
            size: capacity_bytes as u64,
            // COPY_SRC so growth can `copy_buffer_to_buffer` the live
            // slots into the replacement buffer (audit E8).
            usage: BufferUsages::INDEX | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self {
            unified: PipelineBuffer::new(
                device,
                "kui_boundary_unified_vertex_buffer",
                capacity_bytes,
            ),
            rounded_rect: PipelineBuffer::new(
                device,
                "kui_boundary_rounded_rect_vertex_buffer",
                capacity_bytes,
            ),
            line_aa: PipelineBuffer::new(
                device,
                "kui_boundary_line_aa_vertex_buffer",
                capacity_bytes,
            ),
            path_aa: PipelineBuffer::new(
                device,
                "kui_boundary_path_aa_vertex_buffer",
                capacity_bytes,
            ),
            index_buffer,
            index_capacity_bytes: capacity_bytes,
            index_allocator: SlotAllocator::new(capacity_bytes),
        }
    }

    /// Allocate a vertex slot in the given pipeline's buffer. Returns
    /// `None` if growing the buffer would exceed [`MAX_CAPACITY_BYTES`].
    /// Growth preserves every live slot: the old contents are copied
    /// into the replacement buffer at the same offsets and the
    /// allocator's capacity is extended in place (audit E8), so
    /// already-emitted draws against existing slots stay valid.
    pub(super) fn allocate_vertex(
        &mut self,
        device: &Device,
        queue: &Queue,
        pipeline: GeometryPipeline,
        size_bytes: usize,
    ) -> Option<VertexAllocation> {
        let buf = self.pipeline_mut(pipeline);
        if let Some(range) = buf.allocator.allocate(size_bytes) {
            return Some(VertexAllocation {
                range,
                grown: false,
            });
        }
        if Self::try_grow_pipeline(device, queue, buf, size_bytes, pipeline) {
            buf.allocator
                .allocate(size_bytes)
                .map(|range| VertexAllocation { range, grown: true })
        } else {
            None
        }
    }

    /// Allocate an index slot in the shared index buffer. Same
    /// contents-preserving growth contract as [`Self::allocate_vertex`].
    pub(super) fn allocate_index(
        &mut self,
        device: &Device,
        queue: &Queue,
        size_bytes: usize,
    ) -> Option<IndexAllocation> {
        if let Some(range) = self.index_allocator.allocate(size_bytes) {
            return Some(IndexAllocation {
                range,
                grown: false,
            });
        }
        if Self::try_grow_index(device, queue, self, size_bytes) {
            self.index_allocator
                .allocate(size_bytes)
                .map(|range| IndexAllocation { range, grown: true })
        } else {
            None
        }
    }

    /// Return a previously-allocated vertex slot.
    pub(super) fn free_vertex(&mut self, pipeline: GeometryPipeline, range: SlotRange) {
        self.pipeline_mut(pipeline).allocator.free(range);
    }

    /// Return a previously-allocated index slot.
    pub(super) fn free_index(&mut self, range: SlotRange) {
        self.index_allocator.free(range);
    }

    /// Upload vertex bytes at the slot's offset. The caller is
    /// responsible for ensuring `bytes.len() == range.len()`.
    pub(super) fn write_vertex(
        &self,
        queue: &Queue,
        pipeline: GeometryPipeline,
        range: SlotRange,
        bytes: &[u8],
    ) {
        debug_assert_eq!(bytes.len(), range.len());
        queue.write_buffer(&self.pipeline(pipeline).buffer, range.start as u64, bytes);
    }

    /// Upload index bytes at the slot's offset.
    pub(super) fn write_index(&self, queue: &Queue, range: SlotRange, bytes: &[u8]) {
        debug_assert_eq!(bytes.len(), range.len());
        queue.write_buffer(&self.index_buffer, range.start as u64, bytes);
    }

    /// Drop every slot and return all bytes to the free list. Used
    /// when the entire cache is being invalidated (viewport / scale
    /// change).
    pub(super) fn clear_all(&mut self) {
        self.unified.allocator.clear();
        self.rounded_rect.allocator.clear();
        self.line_aa.allocator.clear();
        self.path_aa.allocator.clear();
        self.index_allocator.clear();
    }

    /// Leave every allocator without a free byte and every buffer unable
    /// to grow, as when the retained working set has reached
    /// [`MAX_CAPACITY_BYTES`]: the next allocation finds the buffers
    /// exhausted. The GPU buffers stay as small as they are.
    #[cfg(test)]
    pub(super) fn fill_for_test(&mut self) {
        fn fill(allocator: &mut SlotAllocator) {
            loop {
                let free = allocator.largest_free();
                if free == 0 || allocator.allocate(free).is_none() {
                    break;
                }
            }
        }
        for pipeline in [
            &mut self.unified,
            &mut self.rounded_rect,
            &mut self.line_aa,
            &mut self.path_aa,
        ] {
            fill(&mut pipeline.allocator);
            pipeline.capacity_bytes = MAX_CAPACITY_BYTES;
        }
        fill(&mut self.index_allocator);
        self.index_capacity_bytes = MAX_CAPACITY_BYTES;
    }

    pub(super) fn pipeline(&self, pipeline: GeometryPipeline) -> &PipelineBuffer {
        match pipeline {
            GeometryPipeline::Unified => &self.unified,
            GeometryPipeline::RoundedRect => &self.rounded_rect,
            GeometryPipeline::LineAA => &self.line_aa,
            GeometryPipeline::PathAA => &self.path_aa,
        }
    }

    pub(super) fn pipeline_mut(&mut self, pipeline: GeometryPipeline) -> &mut PipelineBuffer {
        match pipeline {
            GeometryPipeline::Unified => &mut self.unified,
            GeometryPipeline::RoundedRect => &mut self.rounded_rect,
            GeometryPipeline::LineAA => &mut self.line_aa,
            GeometryPipeline::PathAA => &mut self.path_aa,
        }
    }

    /// Pick the doubled capacity that adds at least `size_bytes` of
    /// fresh space on top of `current` (the failed allocation may be
    /// blocked by occupancy/fragmentation, not by total capacity — the
    /// pre-E8 condition `new_capacity < size_bytes` only ever grew for
    /// requests larger than the whole buffer, so realistic growth
    /// never fired). Returns `None` when the result would exceed
    /// [`MAX_CAPACITY_BYTES`].
    fn grown_capacity(current: usize, size_bytes: usize) -> Option<usize> {
        let needed = current.saturating_add(size_bytes);
        let mut new_capacity = current;
        while new_capacity < needed {
            new_capacity = new_capacity.saturating_mul(2).max(needed);
            if new_capacity > MAX_CAPACITY_BYTES {
                return None;
            }
        }
        (new_capacity > current).then_some(new_capacity)
    }

    /// Copy the full `old` contents into `new` (offsets unchanged) and
    /// submit immediately. Pending `queue.write_buffer` stagings flush
    /// ahead of this submit, so every slot byte written earlier this
    /// frame lands in `old` before the copy reads it; the frame's draw
    /// encoder is submitted later and binds the replacement buffer.
    fn copy_old_into_new(
        device: &Device,
        queue: &Queue,
        old: &Buffer,
        new: &Buffer,
        old_capacity: usize,
    ) {
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui_boundary_buffer_growth_copy"),
        });
        encoder.copy_buffer_to_buffer(old, 0, new, 0, old_capacity as u64);
        queue.submit(std::iter::once(encoder.finish()));
    }

    /// Attempt to grow `buf`'s underlying buffer so an extra
    /// `size_bytes` fits, doubling capacity up to
    /// [`MAX_CAPACITY_BYTES`]. On success the old contents are copied
    /// into the replacement buffer at the same offsets and the
    /// allocator capacity is extended in place — **every
    /// previously-issued slot stays valid** (audit E8; the pre-E8 swap
    /// left already-emitted `BoundaryGeometry` batches pointing at
    /// zeroed memory for one frame).
    fn try_grow_pipeline(
        device: &Device,
        queue: &Queue,
        buf: &mut PipelineBuffer,
        size_bytes: usize,
        pipeline: GeometryPipeline,
    ) -> bool {
        let Some(new_capacity) = Self::grown_capacity(buf.capacity_bytes, size_bytes) else {
            return false;
        };
        let label = match pipeline {
            GeometryPipeline::Unified => "kui_boundary_unified_vertex_buffer",
            GeometryPipeline::RoundedRect => "kui_boundary_rounded_rect_vertex_buffer",
            GeometryPipeline::LineAA => "kui_boundary_line_aa_vertex_buffer",
            GeometryPipeline::PathAA => "kui_boundary_path_aa_vertex_buffer",
        };
        let new_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: new_capacity as u64,
            usage: BufferUsages::VERTEX | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self::copy_old_into_new(device, queue, &buf.buffer, &new_buffer, buf.capacity_bytes);
        buf.buffer = new_buffer;
        buf.capacity_bytes = new_capacity;
        // Live slot offsets remain valid — only add the fresh tail.
        buf.allocator.grow(new_capacity);
        tracing::debug!(
            ?pipeline,
            new_capacity,
            "kui boundary vertex buffer grew (contents preserved); consider \
             raising INITIAL_CAPACITY_BYTES if this fires often"
        );
        true
    }

    /// Index-buffer twin of [`Self::try_grow_pipeline`] — same
    /// contents-preserving copy + in-place allocator growth.
    fn try_grow_index(device: &Device, queue: &Queue, set: &mut Self, size_bytes: usize) -> bool {
        let Some(new_capacity) = Self::grown_capacity(set.index_capacity_bytes, size_bytes) else {
            return false;
        };
        let new_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_boundary_index_buffer"),
            size: new_capacity as u64,
            usage: BufferUsages::INDEX | BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        });
        Self::copy_old_into_new(
            device,
            queue,
            &set.index_buffer,
            &new_buffer,
            set.index_capacity_bytes,
        );
        set.index_buffer = new_buffer;
        set.index_capacity_bytes = new_capacity;
        set.index_allocator.grow(new_capacity);
        tracing::debug!(
            new_capacity,
            "kui boundary index buffer grew (contents preserved); consider \
             raising INITIAL_CAPACITY_BYTES if this fires often"
        );
        true
    }
}

/// Result of a successful vertex slot allocation. `grown == true`
/// means the underlying buffer was resized to satisfy the request.
/// Growth preserves contents and offsets of every live slot (audit
/// E8), so callers may use the new range like any other — the flag is
/// informational (telemetry / capacity tuning).
#[derive(Clone, Copy, Debug)]
pub(super) struct VertexAllocation {
    pub(super) range: SlotRange,
    /// Read by the growth-contract tests; production treats grown and
    /// non-grown allocations identically since growth preserves slots.
    #[allow(dead_code, reason = "informational; asserted by growth-contract tests")]
    pub(super) grown: bool,
}

/// Same as [`VertexAllocation`] but for the index buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct IndexAllocation {
    pub(super) range: SlotRange,
    /// Read by the growth-contract tests; production treats grown and
    /// non-grown allocations identically since growth preserves slots.
    #[allow(dead_code, reason = "informational; asserted by growth-contract tests")]
    pub(super) grown: bool,
}

#[cfg(test)]
mod tests {
    use super::super::test_gpu_fixture::TestGpuFixture;
    use super::*;

    #[test]
    fn slot_allocation_round_trips_through_boundary_pipeline_buffer() {
        // Pure-CPU smoke test: the slot allocator inside the boundary
        // pipeline buffer behaves the same as the standalone
        // allocator. We can't actually create a wgpu::Buffer in unit
        // tests without a device, so we exercise the allocator side
        // only via the standalone `SlotAllocator::new(...)` path.
        let mut alloc = SlotAllocator::new(INITIAL_CAPACITY_BYTES);
        let a = alloc.allocate(1024).unwrap();
        let b = alloc.allocate(2048).unwrap();
        assert!(a.end <= b.start || b.end <= a.start);
        alloc.free(a);
        let c = alloc.allocate(512).unwrap();
        // Best-fit picks the freed 1024-byte hole.
        assert_eq!(c.start, a.start);
    }

    /// Blocking readback of `range` from `buffer` through a staging
    /// buffer. Test-only helper; mirrors `kui-test`'s pixels readback.
    fn read_back(fx: &TestGpuFixture, buffer: &Buffer, range: SlotRange) -> Vec<u8> {
        let staging = fx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui boundary_buffers test staging"),
            size: range.len() as u64,
            usage: BufferUsages::MAP_READ | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = fx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui boundary_buffers test readback"),
            });
        encoder.copy_buffer_to_buffer(buffer, range.start as u64, &staging, 0, range.len() as u64);
        fx.queue.submit(std::iter::once(encoder.finish()));

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |result| {
            let _ = tx.send(result);
        });
        let _ = fx.device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv()
            .expect("map_async channel closed")
            .expect("staging buffer map failed");
        let bytes = slice
            .get_mapped_range()
            .expect("staging buffer mapped range unavailable")
            .to_vec();
        staging.unmap();
        bytes
    }

    /// Audit E8(b): growing a pipeline buffer mid-frame must preserve
    /// the contents and offsets of every live slot. Already-emitted
    /// `BoundaryGeometry` batches reference the pre-growth layout — a
    /// zero-filled replacement renders one frame of degenerate
    /// boundaries (and the reset allocator can hand the same range to
    /// a different boundary within the frame).
    #[test]
    fn vertex_buffer_growth_preserves_existing_slot_contents() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 1024);

        let a = set
            .allocate_vertex(&fx.device, &fx.queue, GeometryPipeline::Unified, 768)
            .expect("first allocation fits initial capacity");
        assert!(!a.grown);
        let payload: Vec<u8> = (0..768_u32).map(|i| (i * 7 % 251) as u8).collect();
        set.write_vertex(&fx.queue, GeometryPipeline::Unified, a.range, &payload);

        // 768 of 1024 bytes used — a 512-byte request forces growth.
        let b = set
            .allocate_vertex(&fx.device, &fx.queue, GeometryPipeline::Unified, 512)
            .expect("growth must satisfy the request below MAX_CAPACITY_BYTES");
        assert!(b.grown, "second allocation must have grown the buffer");
        assert!(
            b.range.end <= a.range.start || b.range.start >= a.range.end,
            "post-growth allocation must not overlap the live slot \
             (allocator must grow, not reset): a={:?} b={:?}",
            a.range,
            b.range
        );

        let bytes = read_back(
            &fx,
            &set.pipeline(GeometryPipeline::Unified).buffer,
            a.range,
        );
        assert_eq!(
            bytes, payload,
            "old slot contents must survive buffer growth (copy old → new)"
        );
    }

    /// Same contract for the shared index buffer.
    #[test]
    fn index_buffer_growth_preserves_existing_slot_contents() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 1024);

        let a = set
            .allocate_index(&fx.device, &fx.queue, 768)
            .expect("first allocation fits initial capacity");
        assert!(!a.grown);
        let payload: Vec<u8> = (0..768_u32).map(|i| (i * 13 % 251) as u8).collect();
        set.write_index(&fx.queue, a.range, &payload);

        let b = set
            .allocate_index(&fx.device, &fx.queue, 512)
            .expect("growth must satisfy the request below MAX_CAPACITY_BYTES");
        assert!(b.grown, "second allocation must have grown the buffer");
        assert!(
            b.range.end <= a.range.start || b.range.start >= a.range.end,
            "post-growth allocation must not overlap the live slot: a={:?} b={:?}",
            a.range,
            b.range
        );

        let bytes = read_back(&fx, &set.index_buffer, a.range);
        assert_eq!(
            bytes, payload,
            "old slot contents must survive index buffer growth"
        );
    }

    /// Exhaustion (growth would exceed [`MAX_CAPACITY_BYTES`]) still
    /// returns `None` and leaves the existing buffer and slots intact.
    #[test]
    fn vertex_allocation_beyond_max_capacity_fails_without_touching_live_slots() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 1024);
        let a = set
            .allocate_vertex(&fx.device, &fx.queue, GeometryPipeline::Unified, 768)
            .expect("fits");
        let payload: Vec<u8> = (0..768_u32).map(|i| (i * 3 % 251) as u8).collect();
        set.write_vertex(&fx.queue, GeometryPipeline::Unified, a.range, &payload);

        let oversized = MAX_CAPACITY_BYTES + 4;
        assert!(
            set.allocate_vertex(&fx.device, &fx.queue, GeometryPipeline::Unified, oversized)
                .is_none(),
            "an allocation beyond MAX_CAPACITY_BYTES must fail"
        );
        let bytes = read_back(
            &fx,
            &set.pipeline(GeometryPipeline::Unified).buffer,
            a.range,
        );
        assert_eq!(bytes, payload, "failed growth must not disturb live slots");
    }
}
