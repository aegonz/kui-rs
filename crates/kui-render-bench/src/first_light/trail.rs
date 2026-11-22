//! The trailing pass (`--trailing-pass`; F-11 arm b, a window arm, not the
//! product).
//!
//! After the copy onto the drawable, the frame ends with one more render
//! pass on the drawable: load and store, a 1-pixel draw that writes
//! nothing, and GPU timestamps at the pass's start and end. Loading the
//! drawable makes the pass wait for the copy, so its end is the frame's
//! GPU end. The window plan's reader checks each frame's GPU-sentinel end
//! (`submitted_ns + gpu_cost_ns`) against it, in a real window, as the
//! headless stand-in test does with a raw command buffer's end
//! (`kui-host`'s `gpu_completion::tests::stand_in`).
//!
//! The timestamps are resolved once, after the run, in a submission of
//! their own: on Metal, a resolve in the frame's own submission can read
//! a pass's end before the GPU wrote it. On Apple silicon they are host
//! nanoseconds (wgpu-hal's period there is 1), which one offset turns into
//! the run's stamps (ns since kui-frame's timing epoch).
//!
//! The pass costs every frame a load and a store of the whole drawable on
//! the GPU, and a texture view on the CPU (an allocation): the plan runs
//! the same cell without it to measure that.

use std::time::{Duration, Instant};

use kui_frame::timings::stamp_ns;
use kui_frame::vsync::macos::host_time::host_now_ns;
use kui_render::DeviceShared;

/// Frames per query set: two queries each, in wgpu's largest set.
const FRAMES_PER_SET: u32 = wgpu::QUERY_SET_MAX_QUERIES / 2;

/// Bytes per frame in the resolved buffer: two u64 timestamps.
const FRAME_BYTES: u64 = 16;

/// The longest the resolve may take.
const RESOLVE_WAIT: Duration = Duration::from_secs(5);

/// A full-screen triangle; the pipeline writes no channel.
const WGSL: &str = "
@vertex fn vs(@builtin(vertex_index) id: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((id << 1u) & 2u), f32(id & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(0.0);
}
";

/// One frame's trailing pass, on the run's stamp clock (ns since the
/// timing epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrailTimes {
    pub frame_id: u64,
    pub begin_ns: u64,
    pub end_ns: u64,
}

/// The run's trailing passes: the pipeline, query sets with room for the
/// run's frames, and the frame each slot was used by.
pub struct TrailingPass {
    pipeline: wgpu::RenderPipeline,
    sets: Vec<wgpu::QuerySet>,
    /// The frame each used slot belongs to, in slot order; its capacity is
    /// the sets' room, so a push never reallocates.
    frames: Vec<u64>,
    /// ns per timestamp tick.
    period: f64,
}

impl TrailingPass {
    /// Room for `frames` frames, drawing onto drawables of `format`. `None`
    /// when the device has no timestamp queries.
    pub fn new(shared: &DeviceShared, format: wgpu::TextureFormat, frames: u32) -> Option<Self> {
        let period = f64::from(shared.timestamp_period()?);
        let device = shared.device();
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("first_light_trailing_pass"),
            source: wgpu::ShaderSource::Wgsl(WGSL.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("first_light_trailing_pass"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::empty(),
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let sets = (0..frames.max(1).div_ceil(FRAMES_PER_SET))
            .map(|_| {
                device.create_query_set(&wgpu::QuerySetDescriptor {
                    label: Some("first_light_trailing_pass"),
                    ty: wgpu::QueryType::Timestamp,
                    count: wgpu::QUERY_SET_MAX_QUERIES,
                })
            })
            .collect::<Vec<_>>();
        let room = sets.len() * FRAMES_PER_SET as usize;
        Some(Self {
            pipeline,
            sets,
            frames: Vec::with_capacity(room),
            period,
        })
    }

    /// Encode frame `frame_id`'s pass onto `drawable`, after its copy. A run
    /// past the sets' room encodes nothing more.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        drawable: &wgpu::Texture,
        frame_id: u64,
    ) {
        let slot = u32::try_from(self.frames.len()).unwrap_or(u32::MAX);
        let Some(set) = self.sets.get((slot / FRAMES_PER_SET) as usize) else {
            return;
        };
        let index = 2 * (slot % FRAMES_PER_SET);
        let view = drawable.create_view(&wgpu::TextureViewDescriptor::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("first_light_trailing_pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
                depth_slice: None,
            })],
            depth_stencil_attachment: None,
            timestamp_writes: Some(wgpu::RenderPassTimestampWrites {
                query_set: set,
                beginning_of_pass_write_index: Some(index),
                end_of_pass_write_index: Some(index + 1),
            }),
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_scissor_rect(0, 0, 1, 1);
        pass.draw(0..3, 0..1);
        drop(pass);
        self.frames.push(frame_id);
    }

    /// Resolve every frame's timestamps in a submission of their own, wait
    /// for it, and return each frame's pass on the run's stamp clock. A
    /// frame whose GPU wrote no timestamp (a zero) is left out. Call it
    /// once, after the run's last frame was submitted.
    pub fn read(&self, shared: &DeviceShared) -> Result<Vec<TrailTimes>, String> {
        let used = u32::try_from(self.frames.len()).unwrap_or(u32::MAX);
        if used == 0 {
            return Ok(Vec::new());
        }
        let device = shared.device();
        let bytes = u64::from(used) * FRAME_BYTES;
        let buffer = |label, usage| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size: bytes,
                usage,
                mapped_at_creation: false,
            })
        };
        let resolved = buffer(
            "first_light_trailing_resolve",
            wgpu::BufferUsages::QUERY_RESOLVE | wgpu::BufferUsages::COPY_SRC,
        );
        let readback = buffer(
            "first_light_trailing_readback",
            wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        );
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("first_light_trailing_resolve"),
        });
        for (first, set) in (0..used).step_by(FRAMES_PER_SET as usize).zip(&self.sets) {
            let count = (used - first).min(FRAMES_PER_SET);
            // A set's offset, FRAMES_PER_SET × 16 bytes, is a multiple of
            // the resolve's 256-byte alignment.
            encoder.resolve_query_set(set, 0..2 * count, &resolved, u64::from(first) * FRAME_BYTES);
        }
        encoder.copy_buffer_to_buffer(&resolved, 0, &readback, 0, bytes);
        let index = shared.submit(encoder.finish());
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        shared
            .wait(&index, RESOLVE_WAIT)
            .map_err(|error| format!("the trailing pass's resolve: {error}"))?;
        let data = slice
            .get_mapped_range()
            .map_err(|error| format!("the trailing pass's readback: {error}"))?;
        // Both clocks are host ns: the offset from the GPU's to the run's
        // stamps, read now (two reads within a microsecond).
        let offset = host_now_ns().saturating_sub(stamp_ns(Instant::now()));
        let to_stamp = |ticks| stamp_of(ticks, self.period, offset);
        let times = data
            .chunks_exact(FRAME_BYTES as usize)
            .zip(&self.frames)
            .filter_map(|(pair, &frame_id)| {
                let (begin, end) = pair.split_at(8);
                let tick = |bytes: &[u8]| {
                    u64::from_le_bytes(bytes.try_into().expect("an 8-byte timestamp"))
                };
                Some(TrailTimes {
                    frame_id,
                    begin_ns: to_stamp(tick(begin))?,
                    end_ns: to_stamp(tick(end))?,
                })
            })
            .collect();
        Ok(times)
    }
}

/// A timestamp of `ticks` on the run's stamp clock: `period` ns a tick,
/// less `offset`, the host clock's lead over the stamps. `None` for a
/// timestamp the GPU never wrote (zero).
fn stamp_of(ticks: u64, period: f64, offset: u64) -> Option<u64> {
    (ticks != 0).then(|| ((ticks as f64 * period).round() as u64).saturating_sub(offset))
}

#[cfg(test)]
mod tests {
    use super::stamp_of;

    /// Ticks are scaled by the period before the offset moves them onto
    /// the run's clock. Apple silicon's period is 1, so the window test
    /// cannot tell a conversion that skips the scale; a 24 MHz clock
    /// (125/3 ns a tick) can.
    #[test]
    fn a_timestamp_is_scaled_by_the_period_then_moved_onto_the_run_clock() {
        let period = 125.0 / 3.0;
        assert_eq!(stamp_of(24_000_000, period, 0), Some(1_000_000_000));
        assert_eq!(stamp_of(24_000_000, period, 400_000_000), Some(600_000_000));
        assert_eq!(stamp_of(5, 1.0, 2), Some(3));
        assert_eq!(stamp_of(0, period, 0), None, "an unwritten timestamp");
    }
}
