//! 4-frame fence-free ring of bump-allocated GPU buffer arenas.
//!
//! Architecture (mirrors Flutter Impeller's `HostBuffer`,
//! `flutter/impeller/core/host_buffer.cc`):
//!
//! - Each frame writes into the arena at index `frame_index % 4`.
//! - On `begin_frame`, we advance the index modulo 4 and reset that
//!   arena's bump cursor to zero.
//! - By the time the index wraps (4 frames later), the GPU has long
//!   since retired the buffer — no fence needed.
//! - Each arena holds a `Vec` of 1 MB `wgpu::Buffer`s; the bump
//!   allocator either fits the request into the current block or
//!   spills to a new block.
//!
//! Why this works without fences: wgpu submissions are serialized on
//! the queue; a 4-frame retirement window is well beyond any GPU
//! pipeline depth on consumer hardware. Impeller uses the same
//! constant.
//!
//! # Usage flags
//!
//! v1 uses a single union of all per-frame usage flags on every arena
//! block. Different call sites (uniform, vertex, index) share the
//! same block, which slightly wastes memory (a block that only
//! holds uniforms still carries `VERTEX | INDEX` capability flags) but
//! simplifies the bookkeeping. If a future profile shows the mixed-
//! usage flags forcing GPU memory into a less-optimal heap, we can
//! introduce separate pools per usage class.
//!
//! # Alignment
//!
//! Each `alloc` rounds the bump cursor up to the required alignment
//! before reserving its slice. Uniform buffers require
//! `device.limits().min_uniform_buffer_offset_alignment` (typically
//! 256 bytes on Apple Silicon); vertex/index buffers require 4-byte
//! alignment. Callers pass the required alignment via
//! [`BufferPool::alloc_aligned`]; [`BufferPool::alloc`] uses 4 by
//! default. Failing to align would trigger a wgpu validation error
//! at draw time.

use std::sync::Arc;

use wgpu::{Buffer, BufferUsages, Device};

/// Size of the ring. After this many frames the GPU has retired the
/// buffer that frame N % `RING_SIZE` wrote to.
pub(super) const RING_SIZE: usize = 4;

/// Size of each arena block in bytes.
pub(super) const BLOCK_SIZE: u64 = 1_024 * 1_024; // 1 MB

/// Union of all per-frame usage flags. Arena blocks are created with
/// this union so a single block can back uniform, vertex, and index
/// allocations within the same frame.
fn pool_block_usage() -> BufferUsages {
    BufferUsages::UNIFORM
        | BufferUsages::VERTEX
        | BufferUsages::INDEX
        | BufferUsages::COPY_DST
        | BufferUsages::COPY_SRC
}

/// 4-frame ring of bump-allocated GPU buffer arenas. See module
/// docs.
pub(super) struct BufferPool {
    device: Arc<Device>,
    arenas: [BufferArena; RING_SIZE],
    frame_index: usize,
    /// Cached `device.limits().min_uniform_buffer_offset_alignment`
    /// so callers don't refetch on every uniform alloc. Apple Silicon
    /// reports 256; downlevel webgl2 reports 256; modern desktop GPUs
    /// also report 256.
    uniform_alignment: u64,
    /// Uniforms [`Self::alloc_uniform_write`] wrote since
    /// [`Self::take_frame_counts`] last ran.
    frame_uniform_writes: u64,
    /// Bind groups [`Self::alloc_uniform_bind_group`] made since
    /// [`Self::take_frame_counts`] last ran.
    frame_bind_groups_created: u64,
}

struct BufferArena {
    /// 1 MB blocks owned by this arena. Grows on spill; never
    /// shrinks (the high-water mark per arena is the steady-state
    /// per-frame allocation volume).
    blocks: Vec<Buffer>,
    /// Byte offset within `blocks[current_block]` where the next
    /// allocation starts.
    cursor: u64,
    /// Index into `blocks` of the block the cursor refers to.
    current_block: usize,
}

/// Opaque handle to a sub-slice of a pooled buffer. Use
/// [`BufferPool::get_buffer`] to recover the underlying
/// `wgpu::Buffer`, then pair with `offset` + `size` for the wgpu
/// `BufferBinding`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct BufferSlice {
    /// Arena index 0..`RING_SIZE`. The arena is recycled when
    /// `frame_index` wraps back to this value; callers must not
    /// hold a `BufferSlice` across `begin_frame` calls.
    pub(super) buffer_arena: usize,
    /// Index of the block within the arena. Multiple blocks form
    /// the spill chain when an allocation doesn't fit the current
    /// block.
    pub(super) block: usize,
    /// Byte offset of the slice within the block.
    pub(super) offset: u64,
    /// Byte size of the slice.
    pub(super) size: u64,
}

impl BufferPool {
    pub(super) fn new(device: Arc<Device>) -> Self {
        let uniform_alignment = device.limits().min_uniform_buffer_offset_alignment as u64;
        Self {
            device,
            arenas: std::array::from_fn(|_| BufferArena {
                blocks: Vec::new(),
                cursor: 0,
                current_block: 0,
            }),
            // First `begin_frame` advances this to 0, so we start at
            // RING_SIZE - 1 to land on arena 0 on the first frame.
            frame_index: RING_SIZE - 1,
            uniform_alignment,
            frame_uniform_writes: 0,
            frame_bind_groups_created: 0,
        }
    }

    /// Cached uniform alignment from device limits. Use when sizing
    /// uniform allocations.
    pub(super) fn uniform_alignment(&self) -> u64 {
        self.uniform_alignment
    }

    /// Allocate space for a uniform of `data.len()` bytes, write
    /// `data` into the GPU buffer via `queue.write_buffer`, and
    /// return the slice so the caller can build a `BindGroup`.
    pub(super) fn alloc_uniform_write(&mut self, queue: &wgpu::Queue, data: &[u8]) -> BufferSlice {
        let size = data.len() as u64;
        let slice = self.alloc_aligned(size, self.uniform_alignment);
        queue.write_buffer(self.get_buffer(slice), slice.offset, data);
        self.frame_uniform_writes += 1;
        slice
    }

    /// One-shot helper: pool-allocate a uniform buffer slot, upload
    /// `data` into it, and return a single-entry `BindGroup` against
    /// `layout` at binding 0. Equivalent to the old idiom
    /// `device.create_buffer_init_uniform(label, data)` →
    /// `device.create_bind_group({ binding 0 → as_entire_binding() })`
    /// but reuses pooled GPU memory across frames.
    ///
    /// `label` is forwarded as the bind group label. The underlying
    /// arena block label is fixed (see [`BufferPool::new`]).
    pub(super) fn alloc_uniform_bind_group(
        &mut self,
        queue: &wgpu::Queue,
        layout: &wgpu::BindGroupLayout,
        label: Option<&str>,
        data: &[u8],
    ) -> wgpu::BindGroup {
        let slice = self.alloc_uniform_write(queue, data);
        let size = std::num::NonZeroU64::new(slice.size)
            .expect("uniform bind group requires non-empty payload");
        self.frame_bind_groups_created += 1;
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label,
            layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: self.get_buffer(slice),
                    offset: slice.offset,
                    size: Some(size),
                }),
            }],
        })
    }

    /// Advance the ring. Call once at the top of every frame, before
    /// any `alloc`.
    pub(super) fn begin_frame(&mut self) {
        self.frame_index = (self.frame_index + 1) % RING_SIZE;
        let arena = &mut self.arenas[self.frame_index];
        arena.cursor = 0;
        arena.current_block = 0;
    }

    /// Bump-allocate `size` bytes from the current frame's arena
    /// with the caller-specified alignment in bytes. For uniforms,
    /// pass [`Self::uniform_alignment`]; for vertex/index, pass 4.
    ///
    /// The arena rounds the cursor up to a multiple of `alignment`
    /// before reserving the slice. Failing to align would trigger a
    /// wgpu validation error at draw time.
    pub(super) fn alloc_aligned(&mut self, size: u64, alignment: u64) -> BufferSlice {
        assert!(
            size <= BLOCK_SIZE,
            "allocation of {size} bytes too large for arena block of {BLOCK_SIZE} bytes"
        );
        debug_assert!(
            alignment.is_power_of_two() && alignment > 0,
            "alignment must be a non-zero power of two; got {alignment}"
        );

        let frame_index = self.frame_index;
        let arena = &mut self.arenas[frame_index];

        let aligned_cursor = align_up(arena.cursor, alignment);

        // Fast path: current block has room.
        if arena.current_block < arena.blocks.len() && aligned_cursor + size <= BLOCK_SIZE {
            arena.cursor = aligned_cursor + size;
            return BufferSlice {
                buffer_arena: frame_index,
                block: arena.current_block,
                offset: aligned_cursor,
                size,
            };
        }

        // Spill to a new block (or allocate the first block).
        if arena.current_block < arena.blocks.len() {
            // Current block exhausted — advance to the next slot.
            arena.current_block += 1;
            arena.cursor = 0;
        }

        // Acquire a block at `current_block`. If we haven't created
        // it yet (first time we hit this index in any frame), build
        // a fresh `wgpu::Buffer`. Subsequent frames that wrap to
        // this arena reuse the same buffers — the bump cursor reset
        // in `begin_frame` is what makes the reuse correct.
        if arena.current_block >= arena.blocks.len() {
            let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui_frame_arena_block"),
                size: BLOCK_SIZE,
                usage: pool_block_usage(),
                mapped_at_creation: false,
            });
            arena.blocks.push(buffer);
        }

        let aligned_cursor = align_up(arena.cursor, alignment);
        debug_assert!(
            aligned_cursor + size <= BLOCK_SIZE,
            "fresh block cannot fit aligned {size}-byte allocation"
        );
        arena.cursor = aligned_cursor + size;
        BufferSlice {
            buffer_arena: frame_index,
            block: arena.current_block,
            offset: aligned_cursor,
            size,
        }
    }

    /// Recover the `wgpu::Buffer` backing a slice. Used by callers
    /// to build wgpu `BufferBinding`s (paired with `slice.offset` +
    /// `slice.size`).
    pub(super) fn get_buffer(&self, slice: BufferSlice) -> &Buffer {
        &self.arenas[slice.buffer_arena].blocks[slice.block]
    }

    /// Snapshot of per-arena block counts for tests.
    #[cfg(test)]
    pub(super) fn block_counts(&self) -> [usize; RING_SIZE] {
        std::array::from_fn(|i| self.arenas[i].blocks.len())
    }

    /// Current frame slot. Tests assert that allocations from
    /// successive frames land in the expected arena.
    #[cfg(test)]
    pub(super) fn frame_index(&self) -> usize {
        self.frame_index
    }

    /// The active arena's bump cursor: the byte of its current block
    /// where the next allocation starts, before alignment. The uniform
    /// ring reads it before reserving a slot, to tell whether anything
    /// was allocated after its last slot.
    pub(super) fn current_cursor(&self) -> u64 {
        self.arenas[self.frame_index].cursor
    }

    /// (uniform writes, bind groups created) by [`Self::alloc_uniform_write`]
    /// and [`Self::alloc_uniform_bind_group`] since the last call.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "no frame records the arena's counts yet")
    )]
    pub(super) fn take_frame_counts(&mut self) -> (u64, u64) {
        (
            std::mem::take(&mut self.frame_uniform_writes),
            std::mem::take(&mut self.frame_bind_groups_created),
        )
    }
}

#[inline]
fn align_up(offset: u64, alignment: u64) -> u64 {
    debug_assert!(alignment.is_power_of_two());
    (offset + alignment - 1) & !(alignment - 1)
}

#[cfg(test)]
mod tests {
    use super::super::super::types::Uniforms;
    use super::super::init::layouts::SharedLayouts;
    use super::super::test_gpu_fixture::TestGpuFixture;
    use super::*;

    /// Convenience: returns `None` when no GPU adapter is available
    /// (CI hosts without a real GPU + no fallback). Tests then
    /// short-circuit pass — production wgpu validation still runs in
    /// developer / nightly builds with a real device.
    fn try_pool() -> Option<BufferPool> {
        let fx = TestGpuFixture::try_new()?;
        Some(BufferPool::new(fx.device.clone()))
    }

    #[test]
    fn ring_wraps_after_four_frames_and_reuses_arenas() {
        let Some(mut pool) = try_pool() else {
            return;
        };

        // First 4 frames: each populates a fresh arena.
        let mut slice_per_frame = Vec::new();
        for _ in 0..RING_SIZE {
            pool.begin_frame();
            let s = pool.alloc_aligned(256, pool.uniform_alignment());
            slice_per_frame.push(s);
        }
        assert_eq!(
            pool.block_counts(),
            [1, 1, 1, 1],
            "after RING_SIZE frames each arena should have 1 block"
        );
        // Each slice landed in a distinct arena (one per frame).
        let arenas: Vec<usize> = slice_per_frame.iter().map(|s| s.buffer_arena).collect();
        assert_eq!(arenas, vec![0, 1, 2, 3]);

        // Frame 5 wraps the ring back to arena 0. begin_frame must
        // reset the cursor in that slot — the existing 1 MB block
        // is reused; no fresh allocation happens.
        pool.begin_frame();
        let slice5 = pool.alloc_aligned(256, pool.uniform_alignment());
        assert_eq!(
            pool.block_counts(),
            [1, 1, 1, 1],
            "frame 5 reuses arena 0's existing block, does not allocate a new one"
        );
        assert_eq!(
            slice5.buffer_arena, slice_per_frame[0].buffer_arena,
            "frame 5 should land in the same arena as frame 1"
        );
    }

    #[test]
    fn large_alloc_spills_to_new_block() {
        let Some(mut pool) = try_pool() else {
            return;
        };
        pool.begin_frame();

        // Fits comfortably in block 0.
        let a = pool.alloc_aligned(600 * 1024, 4);
        assert_eq!(a.block, 0);

        // Doesn't fit in the remaining ~424 KB of block 0 — must
        // spill to a fresh block.
        let b = pool.alloc_aligned(500 * 1024, 4);
        assert_eq!(b.block, 1);
        assert_eq!(
            pool.block_counts()[pool.frame_index()],
            2,
            "active arena should now hold 2 blocks"
        );
    }

    #[test]
    fn bump_cursor_resets_between_frames() {
        let Some(mut pool) = try_pool() else {
            return;
        };
        pool.begin_frame();
        let _ = pool.alloc_aligned(64, pool.uniform_alignment());
        let _ = pool.alloc_aligned(64, pool.uniform_alignment());
        assert!(pool.current_cursor() >= 128);

        // Advance into another arena; later, wrap back to the first.
        // After wrapping, the cursor for that arena must be zero
        // before the first allocation.
        for _ in 0..RING_SIZE {
            pool.begin_frame();
        }
        assert_eq!(
            pool.current_cursor(),
            0,
            "cursor must reset to 0 on begin_frame() entering the slot"
        );
    }

    #[test]
    fn slice_size_matches_request() {
        let Some(mut pool) = try_pool() else {
            return;
        };
        pool.begin_frame();
        let slice = pool.alloc_aligned(123, 4);
        assert_eq!(slice.size, 123, "slice size matches the request");
        // 4-byte-aligned: cursor must advance by at least 123.
        assert!(pool.current_cursor() >= slice.offset + slice.size);
    }

    #[test]
    fn alloc_aligned_rounds_offset_up_to_uniform_alignment() {
        let Some(mut pool) = try_pool() else {
            return;
        };
        pool.begin_frame();

        // Burn a non-aligned amount first so the cursor lands at
        // a sub-256-byte position.
        let first = pool.alloc_aligned(7, 4);
        assert_eq!(first.offset, 0);

        let second = pool.alloc_aligned(64, 256);
        assert!(
            second.offset >= 8 && second.offset.is_multiple_of(256),
            "uniform-aligned alloc must land on a 256-byte boundary; got {}",
            second.offset
        );
    }

    /// Each uniform the pool writes and each bind group it makes counts
    /// once, a bind group's own write included, until the counts are taken.
    #[test]
    fn uniform_writes_and_bind_groups_are_counted_until_taken() {
        let Some(fx) = TestGpuFixture::try_new() else {
            return;
        };
        let mut pool = BufferPool::new(fx.device.clone());
        let layouts = SharedLayouts::new(&fx.device);
        let uniforms = Uniforms {
            viewport_size: [400.0, 300.0],
            origin_offset: [0.0, 0.0],
        };
        pool.begin_frame();

        pool.alloc_uniform_write(&fx.queue, bytemuck::bytes_of(&uniforms));
        let _group = pool.alloc_uniform_bind_group(
            &fx.queue,
            &layouts.unified_uniform,
            None,
            bytemuck::bytes_of(&uniforms),
        );
        assert_eq!(
            pool.take_frame_counts(),
            (2, 1),
            "a write, then a bind group over a write of its own"
        );
        assert_eq!(pool.take_frame_counts(), (0, 0), "taking starts them over");

        let _ = pool.alloc_aligned(16, 4);
        assert_eq!(
            pool.take_frame_counts(),
            (0, 0),
            "a plain allocation writes nothing and makes no bind group"
        );
    }

    #[test]
    fn align_up_helper_matches_documented_contract() {
        assert_eq!(align_up(0, 256), 0);
        assert_eq!(align_up(1, 256), 256);
        assert_eq!(align_up(255, 256), 256);
        assert_eq!(align_up(256, 256), 256);
        assert_eq!(align_up(257, 256), 512);
        assert_eq!(align_up(0, 4), 0);
        assert_eq!(align_up(3, 4), 4);
        assert_eq!(align_up(13, 4), 16);
    }
}
