use super::{
    Buffer, BufferUsages, Device, LineAAVertex, PathAAVertex, PooledBuffer, RoundedRectVertex,
    UnifiedRenderer, UnifiedVertex,
};

/// What every buffer of a frame's own geometry is used for besides being
/// drawn from: it is written through the queue, and a population's blocks
/// are filled by copies out of it
/// ([`PopulationCopy`](super::boundary_buffers::PopulationCopy)).
const TRANSIENT_USAGES: BufferUsages = BufferUsages::COPY_DST.union(BufferUsages::COPY_SRC);

impl UnifiedRenderer {
    pub(super) fn create_vertex_buffer(device: &Device, capacity: usize) -> Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_unified_vertex_buffer"),
            size: (capacity * std::mem::size_of::<UnifiedVertex>()) as u64,
            usage: TRANSIENT_USAGES | BufferUsages::VERTEX,
            mapped_at_creation: false,
        })
    }

    pub(super) fn create_rounded_rect_vertex_buffer(device: &Device, capacity: usize) -> Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_rounded_rect_vertex_buffer"),
            size: (capacity * std::mem::size_of::<RoundedRectVertex>()) as u64,
            usage: TRANSIENT_USAGES | BufferUsages::VERTEX,
            mapped_at_creation: false,
        })
    }

    pub(super) fn create_index_buffer(device: &Device, capacity: usize) -> Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_unified_index_buffer"),
            size: (capacity * std::mem::size_of::<u32>()) as u64,
            usage: TRANSIENT_USAGES | BufferUsages::INDEX,
            mapped_at_creation: false,
        })
    }

    pub(super) fn create_line_aa_vertex_buffer(device: &Device, capacity: usize) -> Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_line_aa_vertex_buffer"),
            size: (capacity * std::mem::size_of::<LineAAVertex>()) as u64,
            usage: TRANSIENT_USAGES | BufferUsages::VERTEX,
            mapped_at_creation: false,
        })
    }

    pub(super) fn create_path_aa_vertex_buffer(device: &Device, capacity: usize) -> Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("kui_path_aa_vertex_buffer"),
            size: (capacity * std::mem::size_of::<PathAAVertex>()) as u64,
            usage: TRANSIENT_USAGES | BufferUsages::VERTEX,
            mapped_at_creation: false,
        })
    }

    pub(super) fn best_capacity_index(
        capacities: impl IntoIterator<Item = (usize, usize)>,
        required: usize,
    ) -> Option<usize> {
        capacities
            .into_iter()
            .filter(|(_, capacity)| *capacity >= required)
            .min_by_key(|(_, capacity)| *capacity)
            .map(|(index, _)| index)
    }

    pub(super) fn take_pooled_buffer(
        pool: &mut Vec<PooledBuffer>,
        required: usize,
    ) -> Option<PooledBuffer> {
        let index = Self::best_capacity_index(
            pool.iter()
                .enumerate()
                .map(|(index, pooled)| (index, pooled.capacity)),
            required,
        )?;
        Some(pool.remove(index))
    }

    pub(super) fn push_pooled_buffer(pool: &mut Vec<PooledBuffer>, pooled: PooledBuffer) {
        pool.push(pooled);
        if pool.len() > Self::BUFFER_POOL_LIMIT {
            pool.remove(0);
        }
    }

    /// Ensure vertex buffer has enough capacity.
    pub(super) fn ensure_vertex_capacity(&mut self, required: usize) {
        if required > self.vertex_capacity {
            let new_capacity = required.next_power_of_two();
            let replacement = Self::take_pooled_buffer(&mut self.vertex_buffer_pool, new_capacity)
                .unwrap_or_else(|| PooledBuffer {
                    buffer: Self::create_vertex_buffer(&self.device, new_capacity),
                    capacity: new_capacity,
                });

            let old_buffer = std::mem::replace(&mut self.vertex_buffer, replacement.buffer);
            let old_capacity = std::mem::replace(&mut self.vertex_capacity, replacement.capacity);
            Self::push_pooled_buffer(
                &mut self.vertex_buffer_pool,
                PooledBuffer {
                    buffer: old_buffer,
                    capacity: old_capacity,
                },
            );
            // The GPU buffer was swapped out; the new buffer's contents
            // are undefined until the next `write_buffer`, so the
            // upload-cache mirror is now stale.
            self.upload_cache.vertices.clear();
        }
    }

    /// Ensure path-AA vertex buffer has enough capacity.
    pub(super) fn ensure_path_aa_vertex_capacity(&mut self, required: usize) {
        if required > self.path_aa_vertex_capacity {
            let new_capacity = required.next_power_of_two();
            let replacement =
                Self::take_pooled_buffer(&mut self.path_aa_vertex_buffer_pool, new_capacity)
                    .unwrap_or_else(|| PooledBuffer {
                        buffer: Self::create_path_aa_vertex_buffer(&self.device, new_capacity),
                        capacity: new_capacity,
                    });

            let old_buffer = std::mem::replace(&mut self.path_aa_vertex_buffer, replacement.buffer);
            let old_capacity =
                std::mem::replace(&mut self.path_aa_vertex_capacity, replacement.capacity);
            Self::push_pooled_buffer(
                &mut self.path_aa_vertex_buffer_pool,
                PooledBuffer {
                    buffer: old_buffer,
                    capacity: old_capacity,
                },
            );
            self.upload_cache.path_aa_vertices.clear();
        }
    }

    /// Ensure line-AA vertex buffer has enough capacity.
    pub(super) fn ensure_line_aa_vertex_capacity(&mut self, required: usize) {
        if required > self.line_aa_vertex_capacity {
            let new_capacity = required.next_power_of_two();
            let replacement =
                Self::take_pooled_buffer(&mut self.line_aa_vertex_buffer_pool, new_capacity)
                    .unwrap_or_else(|| PooledBuffer {
                        buffer: Self::create_line_aa_vertex_buffer(&self.device, new_capacity),
                        capacity: new_capacity,
                    });

            let old_buffer = std::mem::replace(&mut self.line_aa_vertex_buffer, replacement.buffer);
            let old_capacity =
                std::mem::replace(&mut self.line_aa_vertex_capacity, replacement.capacity);
            Self::push_pooled_buffer(
                &mut self.line_aa_vertex_buffer_pool,
                PooledBuffer {
                    buffer: old_buffer,
                    capacity: old_capacity,
                },
            );
            self.upload_cache.line_aa_vertices.clear();
        }
    }

    /// Ensure rounded-rect vertex buffer has enough capacity.
    pub(super) fn ensure_rounded_rect_vertex_capacity(&mut self, required: usize) {
        if required > self.rounded_rect_vertex_capacity {
            let new_capacity = required.next_power_of_two();
            let replacement =
                Self::take_pooled_buffer(&mut self.rounded_rect_vertex_buffer_pool, new_capacity)
                    .unwrap_or_else(|| PooledBuffer {
                        buffer: Self::create_rounded_rect_vertex_buffer(&self.device, new_capacity),
                        capacity: new_capacity,
                    });

            let old_buffer =
                std::mem::replace(&mut self.rounded_rect_vertex_buffer, replacement.buffer);
            let old_capacity =
                std::mem::replace(&mut self.rounded_rect_vertex_capacity, replacement.capacity);
            Self::push_pooled_buffer(
                &mut self.rounded_rect_vertex_buffer_pool,
                PooledBuffer {
                    buffer: old_buffer,
                    capacity: old_capacity,
                },
            );
            self.upload_cache.rounded_rect_vertices.clear();
        }
    }

    /// Ensure index buffer has enough capacity.
    pub(super) fn ensure_index_capacity(&mut self, required: usize) {
        if required > self.index_capacity {
            let new_capacity = required.next_power_of_two();
            let replacement = Self::take_pooled_buffer(&mut self.index_buffer_pool, new_capacity)
                .unwrap_or_else(|| PooledBuffer {
                    buffer: Self::create_index_buffer(&self.device, new_capacity),
                    capacity: new_capacity,
                });

            let old_buffer = std::mem::replace(&mut self.index_buffer, replacement.buffer);
            let old_capacity = std::mem::replace(&mut self.index_capacity, replacement.capacity);
            Self::push_pooled_buffer(
                &mut self.index_buffer_pool,
                PooledBuffer {
                    buffer: old_buffer,
                    capacity: old_capacity,
                },
            );
            self.upload_cache.indices.clear();
        }
    }
}
