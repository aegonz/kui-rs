//! Encoding a full redraw, and the optional pass timestamps.
//!
//! A full redraw clears the retained target and draws each range of the
//! draw list directly: one instanced 4-vertex strip per range. With one
//! kind and contiguous blocks that is one draw however many segments there
//! are.

use crate::device::DeviceShared;
use crate::gpu::Pass;
use crate::regions::AllocRegion;
use crate::store::DrawRange;

/// Encode one full redraw of `draws` into `view`; returns the instances
/// drawn.
pub(crate) fn full_redraw(
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    clear: wgpu::Color,
    pipeline: &wgpu::RenderPipeline,
    group: &wgpu::BindGroup,
    draws: &[DrawRange],
    timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
) -> u32 {
    let mut pass = Pass::begin(
        encoder,
        &wgpu::RenderPassDescriptor {
            label: Some("kui full redraw"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps,
            occlusion_query_set: None,
            multiview_mask: None,
        },
    );
    let mut instances = 0;
    if !draws.is_empty() {
        pass.bind(pipeline, group);
        for draw in draws {
            pass.draw_strips(draw.first..draw.first + draw.count);
            instances += draw.count;
        }
    }
    instances
}

/// Pass timestamps for the last `capacity` frames, read on demand.
///
/// The frame only writes its two timestamps; nothing is resolved on the
/// frame path. `read` resolves the whole set in its own submission once the
/// frames are done.
pub(crate) struct GpuTimer {
    set: wgpu::QuerySet,
    resolved: wgpu::Buffer,
    readback: wgpu::Buffer,
    capacity: u32,
    period_ns: f32,
    /// The first frame not yet read.
    unread: u64,
}

impl GpuTimer {
    /// A timer for frames numbered from 1.
    pub(crate) fn new(device: &wgpu::Device, capacity: u32, period_ns: f32) -> Self {
        let capacity = capacity.clamp(1, 2048);
        let bytes = u64::from(capacity) * 2 * 8;
        Self {
            set: device.create_query_set(&wgpu::QuerySetDescriptor {
                label: Some("kui pass timestamps"),
                ty: wgpu::QueryType::Timestamp,
                count: capacity * 2,
            }),
            resolved: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui pass timestamps resolved"),
                size: bytes,
                usage: wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            }),
            readback: device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("kui pass timestamps readback"),
                size: bytes,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            capacity,
            period_ns,
            unread: 1,
        }
    }

    /// `frame`'s first query: frames take turns through the set.
    fn slot(&self, frame: u64) -> u32 {
        (frame % u64::from(self.capacity)) as u32 * 2
    }

    /// The pass's timestamp writes for `frame`.
    pub(crate) fn writes(&self, frame: u64) -> wgpu::RenderPassTimestampWrites<'_> {
        let slot = self.slot(frame);
        wgpu::RenderPassTimestampWrites {
            query_set: &self.set,
            beginning_of_pass_write_index: Some(slot),
            end_of_pass_write_index: Some(slot + 1),
        }
    }

    /// Wait for the GPU and append each unread frame's pass time in
    /// milliseconds to `out`, oldest first: the frames before `next_frame`,
    /// at most the last `capacity`. Measurement only: it allocates and
    /// blocks.
    pub(crate) fn read(&mut self, shared: &DeviceShared, next_frame: u64, out: &mut Vec<f64>) {
        let _measure = AllocRegion::Measure.enter();
        let first = self
            .unread
            .max(next_frame.saturating_sub(u64::from(self.capacity)));
        self.unread = next_frame;
        if first >= next_frame {
            return;
        }
        let mut encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        encoder.resolve_query_set(&self.set, 0..self.capacity * 2, &self.resolved, 0);
        encoder.copy_buffer_to_buffer(&self.resolved, 0, &self.readback, 0, self.resolved.size());
        let index = shared.submit(encoder.finish());
        let slice = self.readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        shared
            .wait(&index, std::time::Duration::from_secs(10))
            .expect("the timestamp copy completes");
        {
            let data = slice.get_mapped_range().expect("a mapped readback");
            let ticks: &[u64] = bytemuck::cast_slice(&data);
            for frame in first..next_frame {
                let at = self.slot(frame) as usize;
                let elapsed = ticks[at + 1].wrapping_sub(ticks[at]);
                out.push(elapsed as f64 * f64::from(self.period_ns) / 1e6);
            }
        }
        self.readback.unmap();
    }
}
