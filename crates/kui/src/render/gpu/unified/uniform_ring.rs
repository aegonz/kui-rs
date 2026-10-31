//! A ring of per-frame uniform slots in the frame arena, bound with dynamic
//! offsets.
//!
//! [`UniformRing::push`] reserves an aligned slot in the frame's arena
//! block, exactly where `BufferPool::alloc_uniform_write` would put the
//! uniform, and stages its bytes on the CPU. [`UniformRing::flush`] writes
//! them once per frame, after the passes have encoded, with one
//! `queue.write_buffer` per run of contiguous ring slots. Queue writes land
//! at the start of the next `queue.submit`, before its command buffers run,
//! and a renderer's encoder is submitted before it renders again, so a flush
//! after encoding is in time for the frame's own passes. A frame that
//! encodes no pass reads none of its slots, so [`UniformRing::discard`]
//! drops them unwritten. Either way the next frame starts with nothing
//! staged.
//!
//! A bind group is created once per (arena, block, layout), by the push that
//! makes the key's first slot, over the block at offset 0. A draw binds it
//! through [`UniformRing::bind`] with the slot's offset as the dynamic
//! offset. A frame whose slots land in blocks and layouts its arena has
//! already held creates no bind group, and its pushes and binds allocate
//! nothing.
//!
//! A run never covers a byte the ring did not stage: a slot extends the
//! previous run only when the pool's cursor still sat at that run's end
//! before the slot was reserved. So an allocation made between two ring
//! slots (a uniform that does not use the ring) ends the run, and the flush
//! never writes over it.
//!
//! The frame arena never frees or replaces a block, so a cached bind group
//! lives as long as the block it binds.

use std::collections::hash_map::Entry;
use std::num::NonZeroU64;

use rustc_hash::FxHashMap;
use wgpu::{BindGroup, BindGroupLayout, Device, Queue};

use super::super::types::{
    BlurUniforms, LineAAUniforms, ShaderEngineUniforms, StaticGraphicUniforms, Uniforms,
};
use super::frame_arena_pool::{BufferPool, BufferSlice};
use super::init::layouts::SharedLayouts;

/// The uniform bind-group layouts the ring binds, one per uniform layout of
/// the device's `SharedLayouts`. Each fixes its binding size, except
/// `ShaderUser`, whose size comes from the shader's schema and is part of
/// the key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum UniformLayout {
    /// `Uniforms`: blur and shader-effect inner passes.
    Unified,
    /// `LineAAUniforms`: the same users as `Unified`.
    LineAa,
    /// `BlurUniforms`: blur passes, blur composites, backdrop composites.
    Blur,
    /// `StaticGraphicUniforms`: static-graphic composites.
    StaticGraphic,
    /// `ShaderEngineUniforms`: group 0 of shader paint and shader effects.
    ShaderEngine,
    /// A user shader's own uniforms, group 1: bytes per the shader's schema,
    /// padded to 16 (`ShaderLayout::total_size`).
    ShaderUser { size: u32 },
}

impl UniformLayout {
    /// The bytes one slot of this layout holds, which is also the size its
    /// bind groups bind.
    const fn binding_size(self) -> u64 {
        match self {
            Self::Unified => size_of::<Uniforms>() as u64,
            Self::LineAa => size_of::<LineAAUniforms>() as u64,
            Self::Blur => size_of::<BlurUniforms>() as u64,
            Self::StaticGraphic => size_of::<StaticGraphicUniforms>() as u64,
            Self::ShaderEngine => size_of::<ShaderEngineUniforms>() as u64,
            Self::ShaderUser { size } => size as u64,
        }
    }

    /// This layout's bind-group layout on the device.
    fn bind_group_layout(self, layouts: &SharedLayouts) -> &BindGroupLayout {
        match self {
            Self::Unified => &layouts.unified_uniform,
            Self::LineAa => &layouts.line_aa_uniform,
            Self::Blur => &layouts.blur_uniform,
            Self::StaticGraphic => &layouts.static_graphic_uniform,
            Self::ShaderEngine => &layouts.shader_engine,
            Self::ShaderUser { .. } => &layouts.shader_user,
        }
    }
}

/// A uniform staged on the ring this frame: where it sits in the frame
/// arena, and the layout it binds through. Valid until the frame's flush
/// or discard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct UniformSlot {
    arena: u8,
    block: u16,
    offset: u32,
    layout: UniformLayout,
}

/// One contiguous run of ring slots in one arena block. `Copy`, so the run
/// list never owns a heap buffer of its own.
#[derive(Clone, Copy, Debug)]
struct StagedRun {
    arena: u8,
    block: u16,
    /// Byte range in the block, `[start, end)`.
    start: u32,
    end: u32,
    /// The run's first byte in `UniformRing::staged`. The padding between
    /// its slots is staged as zeroes, so its bytes are `end - start` long.
    staged: u32,
}

/// The per-frame uniforms staged for one flush, and the bind groups their
/// slots bind through.
#[derive(Default)]
pub(super) struct UniformRing {
    /// Every run's bytes, back to back. Cleared after each flush; capacity
    /// kept.
    staged: Vec<u8>,
    /// Contiguous runs of ring slots this frame. Cleared after each flush;
    /// capacity kept.
    runs: Vec<StagedRun>,
    /// Created once per (arena, block, layout), by the `push` that makes the
    /// key's first slot.
    bind_groups: FxHashMap<(u8, u16, UniformLayout), BindGroup>,
    frame_writes: u64,
    frame_bind_groups_created: u64,
}

impl UniformRing {
    /// Reserves an aligned slot in the frame's arena block and stages
    /// `value` (no GPU write yet). On the first slot of an
    /// (arena, block, layout) it also creates that key's bind group.
    pub(super) fn push<T: bytemuck::Pod>(
        &mut self,
        device: &Device,
        pool: &mut BufferPool,
        layouts: &SharedLayouts,
        layout: UniformLayout,
        value: &T,
    ) -> UniformSlot {
        self.push_bytes(device, pool, layouts, layout, bytemuck::bytes_of(value))
    }

    /// [`Self::push`] for a byte payload (a user shader's schema bytes).
    /// `bytes` is exactly `layout`'s binding size.
    pub(super) fn push_bytes(
        &mut self,
        device: &Device,
        pool: &mut BufferPool,
        layouts: &SharedLayouts,
        layout: UniformLayout,
        bytes: &[u8],
    ) -> UniformSlot {
        let size = layout.binding_size();
        assert_eq!(
            bytes.len() as u64,
            size,
            "{layout:?} uniform of the wrong size"
        );
        debug_assert!(
            size.is_multiple_of(wgpu::COPY_BUFFER_ALIGNMENT),
            "a run's write must stay a multiple of COPY_BUFFER_ALIGNMENT"
        );
        // Read before reserving: if the cursor still sits at the end of the
        // last run, nothing has been allocated after that run's last slot.
        let cursor = pool.current_cursor();
        let slice = pool.alloc_aligned(size, pool.uniform_alignment());
        let slot = UniformSlot {
            arena: slice.buffer_arena as u8,
            block: slice.block as u16,
            offset: slice.offset as u32,
            layout,
        };
        debug_assert!(
            self.runs.last().is_none_or(|run| run.arena == slot.arena),
            "the ring was not flushed before the frame arena turned over"
        );
        let end = slot.offset + size as u32;
        match self.runs.last_mut() {
            Some(run)
                if run.arena == slot.arena
                    && run.block == slot.block
                    && u64::from(run.end) == cursor =>
            {
                // The gap up to the slot is alignment padding no one holds.
                let padding = (slot.offset - run.end) as usize;
                self.staged.resize(self.staged.len() + padding, 0);
                self.staged.extend_from_slice(bytes);
                run.end = end;
            }
            _ => {
                self.runs.push(StagedRun {
                    arena: slot.arena,
                    block: slot.block,
                    start: slot.offset,
                    end,
                    staged: self.staged.len() as u32,
                });
                self.staged.extend_from_slice(bytes);
            }
        }

        // A lookup of a key that exists reserves nothing; only a new key's
        // first slot creates a group.
        if let Entry::Vacant(vacant) = self.bind_groups.entry((slot.arena, slot.block, layout)) {
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kui_uniform_ring"),
                layout: layout.bind_group_layout(layouts),
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: pool.get_buffer(slice),
                        offset: 0,
                        // One slot long, never the whole block: the dynamic
                        // offset moves this window to each slot.
                        size: Some(
                            NonZeroU64::new(size).expect("a uniform slot holds at least one byte"),
                        ),
                    }),
                }],
            });
            vacant.insert(group);
            self.frame_bind_groups_created += 1;
        }
        slot
    }

    /// Rewrites a staged slot with `value`. Valid until the frame's flush or
    /// discard; creates nothing.
    pub(super) fn patch<T: bytemuck::Pod>(&mut self, slot: UniformSlot, value: &T) {
        let bytes = bytemuck::bytes_of(value);
        assert_eq!(
            bytes.len() as u64,
            slot.layout.binding_size(),
            "{:?} uniform of the wrong size",
            slot.layout
        );
        let range = self
            .staged_range(slot)
            .expect("uniform slot patched after its frame's flush or discard");
        self.staged[range].copy_from_slice(bytes);
    }

    /// Writes every run staged this frame, one `queue.write_buffer` per run,
    /// and starts the next frame's staging empty. A frame with no push
    /// writes nothing.
    pub(super) fn flush(&mut self, queue: &Queue, pool: &BufferPool) {
        for run in &self.runs {
            let len = run.end - run.start;
            let block = pool.get_buffer(BufferSlice {
                buffer_arena: run.arena as usize,
                block: run.block as usize,
                offset: u64::from(run.start),
                size: u64::from(len),
            });
            let staged = run.staged as usize..(run.staged + len) as usize;
            queue.write_buffer(block, u64::from(run.start), &self.staged[staged]);
        }
        self.frame_writes += self.runs.len() as u64;
        self.runs.clear();
        self.staged.clear();
    }

    /// Drops every run staged this frame without writing it, for a frame
    /// that encodes no pass to read them, and starts the next frame's
    /// staging empty. The bind groups stay: they bind the arena's blocks,
    /// not the dropped bytes.
    pub(super) fn discard(&mut self) {
        self.runs.clear();
        self.staged.clear();
    }

    /// The bind group `slot` binds through and its dynamic offset. A lookup:
    /// the push that made `slot` created the group, so this never misses
    /// and creates nothing.
    pub(super) fn bind(&self, slot: UniformSlot) -> (&BindGroup, u32) {
        let group = self
            .bind_groups
            .get(&(slot.arena, slot.block, slot.layout))
            .expect("uniform slot pushed without a bind group");
        (group, slot.offset)
    }

    /// (uniform writes, bind groups created) since the last call.
    pub(super) fn take_frame_counts(&mut self) -> (u64, u64) {
        (
            std::mem::take(&mut self.frame_writes),
            std::mem::take(&mut self.frame_bind_groups_created),
        )
    }

    /// Where `slot`'s bytes sit in `staged`, while its run is staged.
    fn staged_range(&self, slot: UniformSlot) -> Option<std::ops::Range<usize>> {
        let run = self.runs.iter().rev().find(|run| {
            run.arena == slot.arena
                && run.block == slot.block
                && (run.start..run.end).contains(&slot.offset)
        })?;
        let start = (run.staged + (slot.offset - run.start)) as usize;
        Some(start..start + slot.layout.binding_size() as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame_arena_pool::BLOCK_SIZE;
    use super::super::test_gpu_fixture::TestGpuFixture;
    use super::*;
    use crate::alloc_counter::AllocSnapshot;

    struct Rig {
        fx: TestGpuFixture,
        pool: BufferPool,
        layouts: SharedLayouts,
        ring: UniformRing,
    }

    /// `None` when no GPU adapter is available; the test then passes
    /// without running, as the arena's own tests do.
    fn rig() -> Option<Rig> {
        let fx = TestGpuFixture::try_new()?;
        let pool = BufferPool::new(fx.device.clone());
        let layouts = SharedLayouts::new(&fx.device);
        Some(Rig {
            fx,
            pool,
            layouts,
            ring: UniformRing::default(),
        })
    }

    impl Rig {
        fn push<T: bytemuck::Pod>(&mut self, layout: UniformLayout, value: &T) -> UniformSlot {
            self.ring.push(
                &self.fx.device,
                &mut self.pool,
                &self.layouts,
                layout,
                value,
            )
        }

        fn push_bytes(&mut self, layout: UniformLayout, bytes: &[u8]) -> UniformSlot {
            self.ring.push_bytes(
                &self.fx.device,
                &mut self.pool,
                &self.layouts,
                layout,
                bytes,
            )
        }

        fn flush(&mut self) {
            self.ring.flush(&self.fx.queue, &self.pool);
        }

        /// The `i`th push of a frame that cycles through every layout.
        fn push_nth(&mut self, i: usize) -> UniformSlot {
            let seed = i as f32;
            match i % 6 {
                0 => self.push(UniformLayout::Unified, &filled::<Uniforms>(seed)),
                1 => self.push(UniformLayout::LineAa, &filled::<LineAAUniforms>(seed)),
                2 => self.push(UniformLayout::Blur, &filled::<BlurUniforms>(seed)),
                3 => self.push(
                    UniformLayout::StaticGraphic,
                    &filled::<StaticGraphicUniforms>(seed),
                ),
                4 => self.push(
                    UniformLayout::ShaderEngine,
                    &filled::<ShaderEngineUniforms>(seed),
                ),
                _ => self.push_bytes(UniformLayout::ShaderUser { size: 32 }, &[i as u8; 32]),
            }
        }

        /// Blocking readback of `len` bytes at `offset` of `buffer`.
        fn read_back(&self, buffer: &wgpu::Buffer, offset: u64, len: u64) -> Vec<u8> {
            let device = &self.fx.device;
            let staging = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui uniform_ring test staging"),
                size: len,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui uniform_ring test readback"),
            });
            encoder.copy_buffer_to_buffer(buffer, offset, &staging, 0, len);
            self.fx.queue.submit(std::iter::once(encoder.finish()));

            let slice = staging.slice(..);
            let (tx, rx) = std::sync::mpsc::channel();
            slice.map_async(wgpu::MapMode::Read, move |result| {
                let _ = tx.send(result);
            });
            let _ = device.poll(wgpu::PollType::wait_indefinitely());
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

        /// The bytes the GPU holds for `slot`.
        fn read_slot(&self, slot: UniformSlot) -> Vec<u8> {
            let size = slot.layout.binding_size();
            let buffer = self.pool.get_buffer(BufferSlice {
                buffer_arena: slot.arena as usize,
                block: slot.block as usize,
                offset: u64::from(slot.offset),
                size,
            });
            self.read_back(buffer, u64::from(slot.offset), size)
        }

        /// The bytes the GPU holds for a slice the pool handed out.
        fn read_slice(&self, slice: BufferSlice) -> Vec<u8> {
            self.read_back(self.pool.get_buffer(slice), slice.offset, slice.size)
        }
    }

    /// A `T` whose consecutive 4-byte lanes hold `seed`, `seed + 1`, ...
    fn filled<T: bytemuck::Pod>(seed: f32) -> T {
        let mut value = T::zeroed();
        for (i, lane) in bytemuck::bytes_of_mut(&mut value)
            .chunks_exact_mut(4)
            .enumerate()
        {
            lane.copy_from_slice(&(seed + i as f32).to_ne_bytes());
        }
        value
    }

    #[test]
    fn push_aligns_every_slot_to_the_uniform_offset_alignment() {
        let Some(mut rig) = rig() else {
            return;
        };
        rig.pool.begin_frame();
        let alignment = rig.pool.uniform_alignment();
        // Leave the cursor off any alignment first.
        let mut taken_end = rig.pool.alloc_aligned(7, 4).size;
        let mut slots = Vec::new();
        for i in 0..6 {
            if i == 3 {
                let foreign = rig.pool.alloc_aligned(4, 4);
                assert!(foreign.offset >= taken_end);
                taken_end = foreign.offset + foreign.size;
            }
            let slot = match i {
                5 => rig.push_bytes(UniformLayout::ShaderUser { size: 64 }, &[5; 64]),
                _ => rig.push_nth(i),
            };
            slots.push(slot);
            let size = slot.layout.binding_size();
            let offset = u64::from(slot.offset);
            assert_eq!(
                offset % alignment,
                0,
                "{:?} slot at {offset} is not aligned to {alignment}",
                slot.layout
            );
            assert!(
                offset >= taken_end,
                "{:?} slot at {offset} overlaps bytes taken up to {taken_end}",
                slot.layout
            );
            assert!(offset + size <= BLOCK_SIZE);
            taken_end = offset + size;
        }
        assert_eq!(
            slots.iter().map(|slot| slot.layout).collect::<Vec<_>>(),
            [
                UniformLayout::Unified,
                UniformLayout::LineAa,
                UniformLayout::Blur,
                UniformLayout::StaticGraphic,
                UniformLayout::ShaderEngine,
                UniformLayout::ShaderUser { size: 64 },
            ]
        );
        rig.flush();
    }

    #[test]
    fn adjacent_slots_share_one_run_and_a_foreign_allocation_splits_it() {
        let Some(mut rig) = rig() else {
            return;
        };

        // Two pushes with nothing between them: one run, one write.
        rig.pool.begin_frame();
        rig.push(UniformLayout::Unified, &filled::<Uniforms>(1.0));
        rig.push(UniformLayout::Unified, &filled::<Uniforms>(2.0));
        assert_eq!(rig.ring.runs.len(), 1);
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts().0, 1);

        // A uniform that does not use the ring, between two ring slots.
        rig.pool.begin_frame();
        let a = rig.push(UniformLayout::Unified, &filled::<Uniforms>(3.0));
        let foreign_bytes = [0xab; 16];
        let foreign = rig.pool.alloc_uniform_write(&rig.fx.queue, &foreign_bytes);
        let b = rig.push(UniformLayout::Unified, &filled::<Uniforms>(4.0));
        assert_eq!(rig.ring.runs.len(), 2);
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts().0, 2);
        assert_eq!(rig.read_slice(foreign), foreign_bytes);
        assert_eq!(
            rig.read_slot(a),
            bytemuck::bytes_of(&filled::<Uniforms>(3.0))
        );
        assert_eq!(
            rig.read_slot(b),
            bytemuck::bytes_of(&filled::<Uniforms>(4.0))
        );

        // Four bytes inside the alignment padding after a ring slot (a
        // vertex upload, say). The next slot lands on the aligned offset a
        // run would have reached anyway, so only the cursor shows that
        // something sits between them.
        rig.pool.begin_frame();
        let c = rig.push(UniformLayout::Unified, &filled::<Uniforms>(5.0));
        let tucked = rig.pool.alloc_aligned(4, 4);
        assert_eq!(
            tucked.offset,
            u64::from(c.offset) + 16,
            "inside the padding"
        );
        let tucked_bytes = [0xcd; 4];
        rig.fx
            .queue
            .write_buffer(rig.pool.get_buffer(tucked), tucked.offset, &tucked_bytes);
        let d = rig.push(UniformLayout::Unified, &filled::<Uniforms>(6.0));
        assert_eq!(
            u64::from(d.offset),
            u64::from(c.offset) + rig.pool.uniform_alignment(),
            "the next aligned offset"
        );
        assert_eq!(rig.ring.runs.len(), 2);
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts().0, 2);
        assert_eq!(rig.read_slice(tucked), tucked_bytes);
        assert_eq!(
            rig.read_slot(d),
            bytemuck::bytes_of(&filled::<Uniforms>(6.0))
        );
    }

    #[test]
    fn patch_rewrites_staged_bytes_before_flush() {
        let Some(mut rig) = rig() else {
            return;
        };
        rig.pool.begin_frame();
        // A first run, and a foreign allocation, so the patched run starts
        // neither at byte 0 of the block nor at byte 0 of the staging.
        rig.push(UniformLayout::Unified, &filled::<Uniforms>(0.0));
        rig.pool.alloc_uniform_write(&rig.fx.queue, &[0; 16]);
        let engine = |depth: f32| ShaderEngineUniforms {
            dest_rect_ndc: [-1.0, 1.0, 1.0, -1.0],
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            depth,
            _padding: [0.0; 3],
        };
        let first = rig.push(UniformLayout::ShaderEngine, &engine(0.125));
        let middle = rig.push(UniformLayout::ShaderEngine, &engine(0.25));
        let last = rig.push(UniformLayout::ShaderEngine, &engine(0.5));
        assert_eq!(rig.ring.runs.len(), 2);

        rig.ring.patch(middle, &engine(0.75));

        let staged = |rig: &Rig, slot| {
            let range = rig.ring.staged_range(slot).expect("staged");
            rig.ring.staged[range].to_vec()
        };
        assert_eq!(staged(&rig, first), bytemuck::bytes_of(&engine(0.125)));
        assert_eq!(staged(&rig, middle), bytemuck::bytes_of(&engine(0.75)));
        assert_eq!(staged(&rig, last), bytemuck::bytes_of(&engine(0.5)));
        rig.flush();
        assert_eq!(rig.read_slot(first), bytemuck::bytes_of(&engine(0.125)));
        assert_eq!(rig.read_slot(middle), bytemuck::bytes_of(&engine(0.75)));
        assert_eq!(rig.read_slot(last), bytemuck::bytes_of(&engine(0.5)));
        // Two runs written; the two layouts' groups, none from the patch.
        assert_eq!(rig.ring.take_frame_counts(), (2, 2));
    }

    #[test]
    fn flush_writes_once_per_run() {
        let Some(mut rig) = rig() else {
            return;
        };
        rig.pool.begin_frame();
        let a = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(1.0));
        let b = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(100.0));
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts().0, 1);
        assert_eq!(
            rig.read_slot(a),
            bytemuck::bytes_of(&filled::<BlurUniforms>(1.0))
        );
        assert_eq!(
            rig.read_slot(b),
            bytemuck::bytes_of(&filled::<BlurUniforms>(100.0))
        );

        // Nothing staged: nothing written.
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts().0, 0);
    }

    #[test]
    fn discard_drops_the_staged_runs_without_writing_them() {
        let Some(mut rig) = rig() else {
            return;
        };
        rig.pool.begin_frame();
        let dropped = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(1.0));
        rig.ring.discard();
        // No write; the push's group stays made, and counted.
        assert_eq!(rig.ring.take_frame_counts(), (0, 1));

        // A slot staged after the discard starts a run of its own, so the
        // flush writes it alone and the dropped bytes never reach the GPU.
        let kept = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(100.0));
        rig.flush();
        assert_eq!(rig.ring.take_frame_counts(), (1, 0));
        assert_eq!(
            rig.read_slot(dropped),
            vec![0; std::mem::size_of::<BlurUniforms>()]
        );
        assert_eq!(
            rig.read_slot(kept),
            bytemuck::bytes_of(&filled::<BlurUniforms>(100.0))
        );
    }

    #[test]
    fn push_creates_one_bind_group_per_block_and_layout() {
        let Some(mut rig) = rig() else {
            return;
        };
        rig.pool.begin_frame();
        let a = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(1.0));
        let b = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(2.0));
        assert_eq!(rig.ring.bind_groups.len(), 1, "one layout in one block");
        let c = rig.push(
            UniformLayout::StaticGraphic,
            &filled::<StaticGraphicUniforms>(3.0),
        );
        assert_eq!(rig.ring.bind_groups.len(), 2, "a second layout");

        let (group_a, offset_a) = rig.ring.bind(a);
        let (group_b, offset_b) = rig.ring.bind(b);
        let (group_c, offset_c) = rig.ring.bind(c);
        assert_eq!(
            (offset_a, offset_b, offset_c),
            (a.offset, b.offset, c.offset)
        );
        assert!(std::ptr::eq(group_a, group_b), "one group per key");
        assert!(!std::ptr::eq(group_a, group_c));
        assert_eq!(rig.ring.take_frame_counts().1, 2, "binding created nothing");

        // A slot that spills into the arena's next block gets that block's
        // group.
        let rest = BLOCK_SIZE - rig.pool.current_cursor() - 8;
        rig.pool.alloc_aligned(rest, 4);
        let spilled = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(4.0));
        assert_eq!(spilled.block, a.block + 1);
        assert_eq!(rig.ring.take_frame_counts().1, 1);
        assert!(!std::ptr::eq(rig.ring.bind(spilled).0, rig.ring.bind(a).0));

        // One group per user-shader size, the first time that size lands.
        rig.push_bytes(UniformLayout::ShaderUser { size: 16 }, &[1; 16]);
        rig.push_bytes(UniformLayout::ShaderUser { size: 32 }, &[2; 32]);
        rig.push_bytes(UniformLayout::ShaderUser { size: 16 }, &[3; 16]);
        assert_eq!(rig.ring.take_frame_counts().1, 2);
        rig.flush();

        // The next arena builds its own.
        rig.pool.begin_frame();
        let other_arena = rig.push(UniformLayout::Blur, &filled::<BlurUniforms>(5.0));
        assert_ne!(other_arena.arena, a.arena);
        assert_eq!(rig.ring.take_frame_counts().1, 1);
        rig.flush();
    }

    /// The flush stays outside the allocation bracket: on native, every
    /// `queue.write_buffer` allocates its staging memory ("the staging
    /// memory will be a new allocation", wgpu's `Queue::write_buffer`).
    #[test]
    fn a_warm_push_and_bind_allocate_nothing_and_flush_writes_once() {
        const PUSHES: usize = 100;
        let Some(mut rig) = rig() else {
            return;
        };
        // Warm all four arenas.
        for _ in 0..4 {
            rig.pool.begin_frame();
            for i in 0..PUSHES {
                rig.push_nth(i);
            }
            rig.flush();
        }
        rig.ring.take_frame_counts();

        rig.pool.begin_frame();
        let before = AllocSnapshot::current_thread();
        let slots: [UniformSlot; PUSHES] = std::array::from_fn(|i| rig.push_nth(i));
        let mut offsets = 0_u64;
        for slot in slots {
            let (group, offset) = rig.ring.bind(slot);
            std::hint::black_box(group);
            offsets += u64::from(offset);
        }
        let delta = AllocSnapshot::current_thread().delta_since(before);
        std::hint::black_box(offsets);
        assert_eq!(
            delta.allocs, 0,
            "a warm frame's pushes and binds allocated: {delta:?}"
        );

        rig.flush();
        assert_eq!(
            rig.ring.take_frame_counts(),
            (1, 0),
            "one write for the frame's one run, and no bind group"
        );
    }
}
