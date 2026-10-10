//! Per-pipeline retained GPU vertex/index buffers for cached
//! `RepaintBoundary` slices.
//!
//! Phase 4 GPU stable-slot allocator: each cache-miss snapshot retains
//! the boundary's tessellated vertex + index data in dedicated
//! "boundary" buffers; subsequent cache hits emit draw calls directly
//! against the retained GPU data — the CPU side never re-materializes
//! the vertex bytes.
//!
//! Architectural notes:
//!
//! - Boundary data lives in **separate GPU buffers** from the dynamic
//!   per-frame tessellation buffers. The draw loop binds either the
//!   dynamic or boundary buffer per geometry pipeline based on the
//!   batch's [`BufferSource`](super::support::BufferSource).
//! - One [`SlotAllocator`] per buffer manages byte ranges; allocations
//!   grow the underlying buffer on demand (doubling).
//! - A population takes its slots as [`BoundaryBlocks`]: one in the
//!   vertex buffer of each pipeline its slice appended to and one in the
//!   index buffer, whatever the number of segments it draws with.
//! - The bytes reach a block by a copy on the GPU, from the buffers of the
//!   frame that populates, which draw the slice in that frame
//!   ([`PopulationCopy`]). The render thread moves none of them.
//! - The index buffer holds a slice's indices as they were tessellated:
//!   each is the place of a vertex in its pipeline's buffer of that
//!   frame. The draw's `base_vertex` takes it to the vertex's place in
//!   the block (see [`BoundaryBlocks::base_vertex`]).
//! - Viewport or scale-factor changes invalidate the entire cache (UI
//!   handled by `boundary_cache::CacheVersion`), so this module
//!   exposes a `clear_all()` reset that drops every slot.

use std::time::Duration;

use wgpu::CommandEncoder;

use crate::interaction::ElementId;

use super::population_gate::Upload;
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

    /// How many slots the allocators have handed out. The tests that say
    /// what a population takes count them.
    #[cfg(test)]
    pub(super) slot_allocations: u64,
    /// How many copies into a block have been recorded.
    #[cfg(test)]
    pub(super) block_copies: u64,
}

/// The slots one population keeps its geometry in: a block in the vertex
/// buffer of each pipeline its slice appended to, and one in the index
/// buffer. A block holds a whole tail of the frame's geometry, the bytes
/// as the tessellation left them: the vertices the slice appended to that
/// pipeline's buffer, or the indices it appended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BoundaryBlocks {
    /// The block in each pipeline's vertex buffer, at the pipeline's
    /// [`GeometryPipeline::slot`]. Empty for a pipeline the slice appended
    /// nothing to: no slot is taken for it.
    pub(super) vertex: [SlotRange; GeometryPipeline::ALL.len()],
    /// The block in the index buffer.
    pub(super) index: SlotRange,
}

impl BoundaryBlocks {
    /// The blocks of a population that retains no geometry.
    pub(super) const EMPTY: Self = Self {
        vertex: [SlotRange::EMPTY; GeometryPipeline::ALL.len()],
        index: SlotRange::EMPTY,
    };

    /// The `base_vertex` every segment of `pipeline` draws with.
    ///
    /// The indices in the index block are those of the frame that
    /// populated it: each is the place of a vertex in the pipeline's
    /// vertex buffer of that frame, where the slice's vertices began at
    /// `pre_count`. In the boundary buffer they begin at the block, so
    /// the vertex an index `i` names sits at `block start + (i -
    /// pre_count)`, and the draw adds `block start - pre_count` to every
    /// index. That is negative whenever the frame held more of the
    /// pipeline's vertices before the slice than the boundary buffer
    /// holds before the block.
    ///
    /// Panics when the offset does not fit the `i32` a draw takes: no
    /// other value draws the segment's own vertices.
    pub(super) fn base_vertex(&self, pipeline: GeometryPipeline, pre_count: usize) -> i32 {
        let block_start = self.vertex[pipeline.slot()].start;
        let stride = pipeline.vertex_stride();
        debug_assert_eq!(
            block_start % stride,
            0,
            "a {pipeline:?} block starts on a whole vertex"
        );
        let base = (block_start / stride) as i64 - pre_count as i64;
        i32::try_from(base).expect("a boundary block's base vertex fits a draw's i32")
    }

    /// How many bytes the blocks hold between them.
    pub(super) fn bytes(&self) -> usize {
        let vertex: usize = self.vertex.iter().map(|block| block.len()).sum();
        vertex + self.index.len()
    }

    /// The place in the index buffer of the first index of the block.
    pub(super) fn first_index(&self) -> u32 {
        let index_size = std::mem::size_of::<u32>();
        debug_assert_eq!(
            self.index.start % index_size,
            0,
            "an index block starts on a whole index"
        );
        u32::try_from(self.index.start / index_size)
            .expect("a boundary index block starts within a draw's u32")
    }
}

/// The copies that fill one population's blocks: the bytes of its slice,
/// from where they lie in the vertex and index buffers of the frame that
/// tessellated it.
///
/// A population queues this while its frame is tessellated, and the frame
/// records the copies into its encoder once its own buffers are sized and
/// written ([`BoundaryBufferSet::copy_into_blocks`]). It names places, not
/// buffers: a buffer on either side may be replaced in between, and the
/// copies are between the buffers there are when they are recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PopulationCopy {
    /// The boundary whose entry owns `blocks`: whatever drops the entry
    /// before the copies are recorded drops them too.
    pub(super) boundary_id: ElementId,
    /// Where the bytes go. Each block is as long as what it is filled
    /// with.
    pub(super) blocks: BoundaryBlocks,
    /// Where the slice's vertices begin in the frame's vertex buffer of
    /// each pipeline, in bytes, at the pipeline's
    /// [`GeometryPipeline::slot`].
    pub(super) vertex_source: [usize; GeometryPipeline::ALL.len()],
    /// Where the slice's indices begin in the frame's index buffer, in
    /// bytes.
    pub(super) index_source: usize,
    /// What the population gate is told once the copies are recorded:
    /// what the population retains, and how long its blocks and segments
    /// took to prepare. The time the copies take to record is added to
    /// that. `None` for a population that is no sample of what one costs.
    pub(super) sample: Option<(Upload, Duration)>,
}

/// The blocks [`BoundaryBufferSet::allocate_blocks`] took for one
/// population.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BlockAllocation {
    pub(super) blocks: BoundaryBlocks,
    /// Whether a buffer had to grow for one of the blocks. Growth keeps
    /// every slot where it was (audit E8), so the blocks are used like any
    /// others. What it says is that taking them paid for a new buffer and
    /// a copy of the old one into it, once: no measure of what a
    /// population of this size costs.
    pub(super) grown: bool,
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
            #[cfg(test)]
            slot_allocations: 0,
            #[cfg(test)]
            block_copies: 0,
        }
    }

    /// Take the blocks of one population: `vertex_bytes` in each
    /// pipeline's vertex buffer (at the pipeline's
    /// [`GeometryPipeline::slot`]) and `index_bytes` in the index buffer.
    /// No slot is taken for a size of zero.
    ///
    /// All of them or none: `None` when a buffer is exhausted (growing it
    /// would exceed [`MAX_CAPACITY_BYTES`]), with every block this call
    /// had taken returned to its allocator. A population takes its blocks
    /// before it queues a copy into them, so an exhausted one has queued
    /// nothing.
    /// A buffer may grow for any of the blocks; growth keeps every slot,
    /// the earlier blocks of this call included, where it was
    /// ([`Self::allocate_vertex`]), and the allocation says that one did
    /// ([`BlockAllocation::grown`]).
    pub(super) fn allocate_blocks(
        &mut self,
        device: &Device,
        queue: &Queue,
        vertex_bytes: [usize; GeometryPipeline::ALL.len()],
        index_bytes: usize,
    ) -> Option<BlockAllocation> {
        let mut blocks = BoundaryBlocks::EMPTY;
        let mut grown = false;
        for pipeline in GeometryPipeline::ALL {
            let size_bytes = vertex_bytes[pipeline.slot()];
            if size_bytes == 0 {
                continue;
            }
            let Some(allocation) = self.allocate_vertex(device, queue, pipeline, size_bytes) else {
                self.free_blocks(&blocks);
                return None;
            };
            blocks.vertex[pipeline.slot()] = allocation.range;
            grown |= allocation.grown;
        }
        if index_bytes > 0 {
            let Some(allocation) = self.allocate_index(device, queue, index_bytes) else {
                self.free_blocks(&blocks);
                return None;
            };
            blocks.index = allocation.range;
            grown |= allocation.grown;
        }
        Some(BlockAllocation { blocks, grown })
    }

    /// Return the blocks of one population to their allocators: up to
    /// five slots.
    pub(super) fn free_blocks(&mut self, blocks: &BoundaryBlocks) {
        for pipeline in GeometryPipeline::ALL {
            self.free_vertex(pipeline, blocks.vertex[pipeline.slot()]);
        }
        self.free_index(blocks.index);
    }

    /// Record into `encoder` the copies that fill one population's blocks
    /// from the frame's own buffers: `frame_vertices` holds the vertex
    /// buffer of each pipeline at its [`GeometryPipeline::slot`], and
    /// `frame_indices` is the index buffer. One copy for each block that
    /// holds something: five at the most.
    ///
    /// This is the only place bytes enter a block, and it stages none of
    /// them: the GPU copies what the frame's own buffers hold when the
    /// encoder runs. So those buffers must hold the frame by then (they
    /// are written through the queue, which lands before any encoder of
    /// the same submission), and nothing may draw from the blocks ahead
    /// of these commands.
    ///
    /// Every offset and length is a whole number of vertices or indices,
    /// each a multiple of `wgpu::COPY_BUFFER_ALIGNMENT` bytes.
    pub(super) fn copy_into_blocks(
        &mut self,
        encoder: &mut CommandEncoder,
        copy: &PopulationCopy,
        frame_vertices: [&Buffer; GeometryPipeline::ALL.len()],
        frame_indices: &Buffer,
    ) {
        for pipeline in GeometryPipeline::ALL {
            let slot = pipeline.slot();
            let block = copy.blocks.vertex[slot];
            if block.is_empty() {
                continue;
            }
            encoder.copy_buffer_to_buffer(
                frame_vertices[slot],
                copy.vertex_source[slot] as u64,
                &self.pipeline(pipeline).buffer,
                block.start as u64,
                block.len() as u64,
            );
            #[cfg(test)]
            {
                self.block_copies += 1;
            }
        }
        if !copy.blocks.index.is_empty() {
            encoder.copy_buffer_to_buffer(
                frame_indices,
                copy.index_source as u64,
                &self.index_buffer,
                copy.blocks.index.start as u64,
                copy.blocks.index.len() as u64,
            );
            #[cfg(test)]
            {
                self.block_copies += 1;
            }
        }
    }

    /// Allocate a vertex slot in the given pipeline's buffer. Returns
    /// `None` if growing the buffer would exceed [`MAX_CAPACITY_BYTES`].
    /// Growth preserves every live slot: the old contents are copied
    /// into the replacement buffer at the same offsets and the
    /// allocator's capacity is extended in place (audit E8), so
    /// already-emitted draws against existing slots stay valid.
    fn allocate_vertex(
        &mut self,
        device: &Device,
        queue: &Queue,
        pipeline: GeometryPipeline,
        size_bytes: usize,
    ) -> Option<VertexAllocation> {
        let buf = self.pipeline_mut(pipeline);
        let allocation = if let Some(range) = buf.allocator.allocate(size_bytes) {
            Some(VertexAllocation {
                range,
                grown: false,
            })
        } else if Self::try_grow_pipeline(device, queue, buf, size_bytes, pipeline) {
            buf.allocator
                .allocate(size_bytes)
                .map(|range| VertexAllocation { range, grown: true })
        } else {
            None
        };
        #[cfg(test)]
        {
            self.slot_allocations += u64::from(allocation.is_some());
        }
        allocation
    }

    /// Allocate an index slot in the shared index buffer. Same
    /// contents-preserving growth contract as [`Self::allocate_vertex`].
    fn allocate_index(
        &mut self,
        device: &Device,
        queue: &Queue,
        size_bytes: usize,
    ) -> Option<IndexAllocation> {
        let allocation = if let Some(range) = self.index_allocator.allocate(size_bytes) {
            Some(IndexAllocation {
                range,
                grown: false,
            })
        } else if Self::try_grow_index(device, queue, self, size_bytes) {
            self.index_allocator
                .allocate(size_bytes)
                .map(|range| IndexAllocation { range, grown: true })
        } else {
            None
        };
        #[cfg(test)]
        {
            self.slot_allocations += u64::from(allocation.is_some());
        }
        allocation
    }

    /// Return a previously-allocated vertex slot.
    fn free_vertex(&mut self, pipeline: GeometryPipeline, range: SlotRange) {
        self.pipeline_mut(pipeline).allocator.free(range);
    }

    /// Return a previously-allocated index slot.
    fn free_index(&mut self, range: SlotRange) {
        self.index_allocator.free(range);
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
        for pipeline in GeometryPipeline::ALL {
            self.fill_vertex_for_test(pipeline);
        }
        self.fill_index_for_test();
    }

    /// [`Self::fill_for_test`] for one pipeline's vertex buffer: the others
    /// keep the room they have.
    #[cfg(test)]
    pub(super) fn fill_vertex_for_test(&mut self, pipeline: GeometryPipeline) {
        let buffer = self.pipeline_mut(pipeline);
        fill_allocator_for_test(&mut buffer.allocator);
        buffer.capacity_bytes = MAX_CAPACITY_BYTES;
    }

    /// [`Self::fill_for_test`] for the index buffer alone.
    #[cfg(test)]
    pub(super) fn fill_index_for_test(&mut self) {
        fill_allocator_for_test(&mut self.index_allocator);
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
    /// submit immediately. `old` holds every block filled by a frame
    /// before this one: those frames are submitted. The blocks populated
    /// earlier in this frame hold nothing yet, in either buffer: their
    /// copies are recorded later, into the frame's encoder, and name the
    /// buffer there is then, which is `new`. That encoder is submitted
    /// after this one and binds `new` for its draws too.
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

/// Take every free byte of `allocator`.
#[cfg(test)]
fn fill_allocator_for_test(allocator: &mut SlotAllocator) {
    loop {
        let free = allocator.largest_free();
        if free == 0 || allocator.allocate(free).is_none() {
            break;
        }
    }
}

/// Result of a successful vertex slot allocation. `grown == true`
/// means the underlying buffer was resized to satisfy the request.
/// Growth preserves contents and offsets of every live slot (audit
/// E8), so callers may use the new range like any other — the flag
/// says what the allocation cost, not what it returned.
#[derive(Clone, Copy, Debug)]
pub(super) struct VertexAllocation {
    pub(super) range: SlotRange,
    /// Whether the buffer grew for this slot: a population's blocks
    /// report it ([`BlockAllocation::grown`]).
    pub(super) grown: bool,
}

/// Same as [`VertexAllocation`] but for the index buffer.
#[derive(Clone, Copy, Debug)]
pub(super) struct IndexAllocation {
    pub(super) range: SlotRange,
    /// Whether the buffer grew for this slot: a population's blocks
    /// report it ([`BlockAllocation::grown`]).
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

    /// Put `bytes` at `range` of `buffer`, as a frame submitted earlier
    /// left them there.
    fn fill(fx: &TestGpuFixture, buffer: &Buffer, range: SlotRange, bytes: &[u8]) {
        assert_eq!(bytes.len(), range.len());
        fx.queue.write_buffer(buffer, range.start as u64, bytes);
    }

    /// A buffer of a frame's own geometry that holds `bytes`.
    fn frame_buffer(fx: &TestGpuFixture, bytes: &[u8]) -> Buffer {
        let buffer = fx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui boundary_buffers test frame buffer"),
            size: bytes.len().max(4) as u64,
            usage: BufferUsages::COPY_SRC | BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        fx.queue.write_buffer(&buffer, 0, bytes);
        buffer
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
        fill(
            &fx,
            &set.pipeline(GeometryPipeline::Unified).buffer,
            a.range,
            &payload,
        );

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
        fill(&fx, &set.index_buffer, a.range, &payload);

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

    /// The bytes allocated in the four vertex buffers and the index
    /// buffer.
    fn allocated(set: &BoundaryBufferSet) -> [usize; 5] {
        [
            set.unified.allocator.allocated(),
            set.rounded_rect.allocator.allocated(),
            set.line_aa.allocator.allocated(),
            set.path_aa.allocator.allocated(),
            set.index_allocator.allocated(),
        ]
    }

    /// A population's blocks: a slot for each pipeline it has vertices
    /// for and one for its indices, each of the size asked for, and none
    /// where it has nothing.
    #[test]
    fn a_population_s_blocks_are_one_slot_per_pipeline_with_bytes_and_one_for_the_indices() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 1024);
        // Something retained before it, so that no block starts at zero.
        let before = set
            .allocate_blocks(&fx.device, &fx.queue, [36, 100, 44, 32], 24)
            .expect("fits")
            .blocks;

        let blocks = set
            .allocate_blocks(&fx.device, &fx.queue, [144, 0, 88, 0], 48)
            .expect("fits")
            .blocks;
        assert_eq!(set.slot_allocations, 5 + 3);
        assert_eq!(
            blocks.vertex.map(SlotRange::len),
            [144, 0, 88, 0],
            "each block as long as its bytes"
        );
        assert_eq!(blocks.index.len(), 48);
        assert_eq!(
            blocks.vertex[GeometryPipeline::Unified.slot()].start,
            36,
            "after the block before it"
        );
        assert_eq!(blocks.vertex[GeometryPipeline::LineAA.slot()].start, 44);
        assert_eq!(blocks.index.start, 24);
        assert_eq!(allocated(&set), [36 + 144, 100, 44 + 88, 32, 24 + 48]);

        // Each block is filled by one copy, from where the slice lies in
        // the frame's buffer; a pipeline with no block has none.
        let unified = frame_buffer(&fx, &[[0; 36].as_slice(), &[1; 144]].concat());
        let lines = frame_buffer(&fx, &[[0; 44].as_slice(), &[2; 88], &[0; 44]].concat());
        let indices = frame_buffer(&fx, &[[0; 8].as_slice(), &[3; 48]].concat());
        let unused = frame_buffer(&fx, &[]);
        let copy = PopulationCopy {
            boundary_id: ElementId::next_unique(),
            blocks,
            vertex_source: [36, 0, 44, 0],
            index_source: 8,
            sample: None,
        };
        let mut encoder = fx
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui boundary_buffers test population"),
            });
        set.copy_into_blocks(
            &mut encoder,
            &copy,
            [&unified, &unused, &lines, &unused],
            &indices,
        );
        fx.queue.submit(std::iter::once(encoder.finish()));
        assert_eq!(set.block_copies, 3);
        assert_eq!(
            read_back(
                &fx,
                &set.pipeline(GeometryPipeline::Unified).buffer,
                blocks.vertex[GeometryPipeline::Unified.slot()],
            ),
            [1; 144]
        );
        assert_eq!(
            read_back(
                &fx,
                &set.pipeline(GeometryPipeline::LineAA).buffer,
                blocks.vertex[GeometryPipeline::LineAA.slot()],
            ),
            [2; 88]
        );
        assert_eq!(read_back(&fx, &set.index_buffer, blocks.index), [3; 48]);

        // Freeing the blocks returns exactly their bytes.
        set.free_blocks(&blocks);
        assert_eq!(allocated(&set), [36, 100, 44, 32, 24]);
        set.free_blocks(&before);
        assert_eq!(allocated(&set), [0; 5]);
    }

    /// Blocks are taken all or none. When a buffer is exhausted after
    /// some of a population's blocks were taken, those go back: nothing
    /// names them, so left allocated they would be lost.
    #[test]
    fn blocks_taken_before_an_exhausted_buffer_are_returned() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        for exhausted in ["the path buffer", "the index buffer"] {
            let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 1024);
            // Something retained before it: no allocator starts empty.
            set.allocate_blocks(&fx.device, &fx.queue, [36, 100, 44, 32], 24)
                .expect("fits");
            let (taken_before_it, filled) = if exhausted == "the path buffer" {
                set.fill_vertex_for_test(GeometryPipeline::PathAA);
                (3, 3)
            } else {
                set.fill_index_for_test();
                (4, 4)
            };
            let before = allocated(&set);
            assert_eq!(before[filled], 1024, "{exhausted} is full");
            let slots = set.slot_allocations;

            let blocks = set.allocate_blocks(&fx.device, &fx.queue, [36, 100, 44, 32], 24);
            assert_eq!(blocks, None, "{exhausted}");
            assert_eq!(
                set.slot_allocations - slots,
                taken_before_it,
                "{exhausted}: the blocks before it were taken"
            );
            assert_eq!(allocated(&set), before, "{exhausted}: and returned");
        }
    }

    /// A buffer that grows for one of a population's blocks keeps the
    /// blocks the population took before it, and those of the one
    /// before, where they were.
    #[test]
    fn a_buffer_that_grows_for_a_block_keeps_the_blocks_taken_before() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 256);
        let first = set
            .allocate_blocks(&fx.device, &fx.queue, [144, 0, 176, 0], 96)
            .expect("fits")
            .blocks;
        let payload: Vec<u8> = (0..176_u32).map(|i| (i * 5 % 251) as u8).collect();
        fill(
            &fx,
            &set.pipeline(GeometryPipeline::LineAA).buffer,
            first.vertex[GeometryPipeline::LineAA.slot()],
            &payload,
        );

        // The unified buffer does not hold a second block of 144 bytes,
        // nor the line buffer one of 176.
        let second = set
            .allocate_blocks(&fx.device, &fx.queue, [144, 0, 176, 0], 96)
            .expect("growth makes room below MAX_CAPACITY_BYTES")
            .blocks;
        assert!(set.unified.capacity_bytes > 256 && set.line_aa.capacity_bytes > 256);
        assert_eq!(set.index_capacity_bytes, 256, "the indices fit");
        for (block, other) in second.vertex.iter().zip(&first.vertex) {
            assert!(
                block.is_empty() || block.start >= other.end,
                "a block of the second population lies after the first's"
            );
        }
        assert_eq!(
            read_back(
                &fx,
                &set.pipeline(GeometryPipeline::LineAA).buffer,
                first.vertex[GeometryPipeline::LineAA.slot()],
            ),
            payload,
            "the first population's bytes survive the growth"
        );
    }

    /// A population is told when a buffer grew for one of its blocks,
    /// whichever buffer that was, and that none did when they all fitted.
    #[test]
    fn a_population_s_blocks_say_whether_a_buffer_grew_for_them() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        // What the second population takes, in buffers of 256 bytes of
        // which the first left 112, 156, 124 and 128 free for vertices and
        // 136 for indices. Where the unified buffer grows, the blocks taken
        // after it fit theirs.
        for (grows, vertex_bytes, index_bytes) in [
            ("no buffer", [36, 100, 44, 32], 24),
            ("the unified buffer", [144, 0, 0, 32], 24),
            ("the path buffer", [36, 0, 0, 160], 24),
            ("the index buffer", [36, 0, 0, 0], 144),
        ] {
            let mut set = BoundaryBufferSet::with_initial_capacity(&fx.device, 256);
            let first = set
                .allocate_blocks(&fx.device, &fx.queue, [144, 100, 132, 128], 120)
                .expect("fits");
            assert!(!first.grown, "{grows}: the first population fits");

            let second = set
                .allocate_blocks(&fx.device, &fx.queue, vertex_bytes, index_bytes)
                .expect("growth makes room below MAX_CAPACITY_BYTES");
            assert_eq!(second.grown, grows != "no buffer", "{grows}");
            let capacities = [
                set.unified.capacity_bytes,
                set.rounded_rect.capacity_bytes,
                set.line_aa.capacity_bytes,
                set.path_aa.capacity_bytes,
                set.index_capacity_bytes,
            ];
            let grew = |name: &str| if grows == name { 512 } else { 256 };
            assert_eq!(
                capacities,
                [
                    grew("the unified buffer"),
                    256,
                    256,
                    grew("the path buffer"),
                    grew("the index buffer"),
                ],
                "{grows}"
            );
        }
    }

    #[test]
    fn a_block_s_base_vertex_is_its_start_less_the_vertices_before_the_slice() {
        let mut blocks = BoundaryBlocks::EMPTY;
        for pipeline in GeometryPipeline::ALL {
            // Seven vertices into each buffer.
            let start = 7 * pipeline.vertex_stride();
            blocks.vertex[pipeline.slot()] = SlotRange::new(start, start + 4);
        }
        for pipeline in GeometryPipeline::ALL {
            assert_eq!(blocks.base_vertex(pipeline, 0), 7, "{pipeline:?}");
            assert_eq!(blocks.base_vertex(pipeline, 7), 0, "{pipeline:?}");
            assert_eq!(blocks.base_vertex(pipeline, 19), -12, "{pipeline:?}");
        }
        // A pipeline with no block has nothing to draw; its base is
        // still the one the rule gives.
        assert_eq!(
            BoundaryBlocks::EMPTY.base_vertex(GeometryPipeline::PathAA, 5),
            -5
        );
    }

    #[test]
    #[should_panic(expected = "fits a draw's i32")]
    fn a_base_vertex_that_does_not_fit_a_draw_is_not_drawn_with_another() {
        let _ = BoundaryBlocks::EMPTY.base_vertex(GeometryPipeline::Unified, (1 << 31) + 1);
    }

    #[test]
    fn an_index_block_s_first_index_is_its_start_in_indices() {
        let mut blocks = BoundaryBlocks::EMPTY;
        assert_eq!(blocks.first_index(), 0);
        blocks.index = SlotRange::new(96, 120);
        assert_eq!(blocks.first_index(), 24);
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
        fill(
            &fx,
            &set.pipeline(GeometryPipeline::Unified).buffer,
            a.range,
            &payload,
        );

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
