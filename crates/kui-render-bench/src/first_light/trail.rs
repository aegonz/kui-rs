//! The trailing pass (`--trailing-pass`: a window arm, not the product).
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
//! The timestamps are resolved once, after the run and after every frame's
//! GPU work is done, in a submission of their own: on Metal, a resolve can
//! read a pass's end before the GPU wrote it. On Apple silicon they are
//! host nanoseconds (wgpu-hal's period there is 1), which one offset turns
//! into the run's stamps (ns since kui-frame's timing epoch).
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

/// The longest the resolve may take, and the run's last frames before it.
const RESOLVE_WAIT: Duration = Duration::from_secs(5);

/// The sleep between two zero-timeout polls while the last frames finish.
const WAIT_STEP: Duration = Duration::from_micros(50);

/// A full-screen triangle scissored to pixel (0, 0), whose fragment is
/// [`MARKER`]; the window arm's pipeline writes no channel of it.
const WGSL: &str = "
@vertex fn vs(@builtin(vertex_index) id: u32) -> @builtin(position) vec4<f32> {
    let p = vec2<f32>(f32((id << 1u) & 2u), f32(id & 2u));
    return vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
}

@fragment fn fs() -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 0.0, 1.0, 1.0);
}
";

/// The colour the pass's draw makes at pixel (0, 0) when its pipeline
/// writes it (a test's pass only), as 8-bit R, G, B, A.
pub const MARKER: [u8; 4] = [255, 0, 255, 255];

/// One frame's trailing pass, on the run's stamp clock (ns since the
/// timing epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrailTimes {
    /// The index of the frame's record, as given to
    /// [`TrailingPass::encode`].
    pub record: usize,
    pub begin_ns: u64,
    pub end_ns: u64,
}

/// What [`TrailingPass::read`] found: every frame's pass with times, and
/// how many frames have none, by cause.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TrailRead {
    pub times: Vec<TrailTimes>,
    /// Frames with a timestamp that is not a time: zero (not written when
    /// resolved), Metal's error value, or one at or before the stamps'
    /// epoch.
    pub unwritten: usize,
    /// Frames whose pass ends before it begins, which Apple GPUs report
    /// under load.
    pub reversed: usize,
}

/// Why a frame's pass has no times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NoTimes {
    Unwritten,
    Reversed,
}

/// The run's trailing passes: the pipeline, query sets with room for the
/// run's frames, and the frame record each slot was used by.
pub struct TrailingPass {
    pipeline: wgpu::RenderPipeline,
    sets: Vec<wgpu::QuerySet>,
    /// The record each used slot belongs to, in slot order; its capacity
    /// is the sets' room, so a push never reallocates.
    records: Vec<usize>,
    /// ns per timestamp tick.
    period: f64,
}

impl TrailingPass {
    /// Room for `frames` frames, drawing onto drawables of `format`: the
    /// window arm's pass, whose draw writes nothing. `None` when the device
    /// has no timestamp queries.
    pub fn new(shared: &DeviceShared, format: wgpu::TextureFormat, frames: u32) -> Option<Self> {
        Self::writing(shared, format, frames, wgpu::ColorWrites::empty())
    }

    /// As [`Self::new`], but the draw writes [`MARKER`] at pixel (0, 0), so
    /// a test can see that the pass ran after the copy (tests).
    #[cfg(test)]
    pub(crate) fn writing_its_marker(
        shared: &DeviceShared,
        format: wgpu::TextureFormat,
        frames: u32,
    ) -> Option<Self> {
        Self::writing(shared, format, frames, wgpu::ColorWrites::ALL)
    }

    fn writing(
        shared: &DeviceShared,
        format: wgpu::TextureFormat,
        frames: u32,
        writes: wgpu::ColorWrites,
    ) -> Option<Self> {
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
                    write_mask: writes,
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
            records: Vec::with_capacity(room),
            period,
        })
    }

    /// Encode the pass of the frame whose record is at index `record` onto
    /// `drawable`, after its copy. A run past the sets' room encodes
    /// nothing more.
    pub fn encode(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        drawable: &wgpu::Texture,
        record: usize,
    ) {
        let slot = u32::try_from(self.records.len()).unwrap_or(u32::MAX);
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
        self.records.push(record);
    }

    /// Wait for every frame's GPU work, resolve every frame's timestamps in
    /// a submission of their own, wait for it, and return each frame's pass
    /// on the run's stamp clock. A frame with a timestamp that is not a
    /// time, or a pass that ends before it begins, is left out and counted
    /// ([`TrailRead`]). Call it once, after the run's last frame was
    /// submitted.
    pub fn read(&self, shared: &DeviceShared) -> Result<TrailRead, String> {
        let used = u32::try_from(self.records.len()).unwrap_or(u32::MAX);
        if used == 0 {
            return Ok(TrailRead::default());
        }
        // A resolve shares no tracked resource with the frames, so Metal
        // may run it beside the last ones: wait for them first.
        last_frames_done(shared)?;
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
        let index = shared
            .submit(encoder.finish())
            .ok_or("the trailing pass's resolve: the device is lost")?;
        let slice = readback.slice(..);
        slice.map_async(wgpu::MapMode::Read, |_| {});
        shared
            .wait(&index, RESOLVE_WAIT)
            .map_err(|error| format!("the trailing pass's resolve: {error}"))?;
        let data = slice
            .get_mapped_range()
            .map_err(|error| format!("the trailing pass's readback: {error}"))?;
        // Both clocks are host ns: the offset from the GPU's to the run's
        // stamps, read now.
        let offset = host_lead_over_stamps();
        let mut read = TrailRead::default();
        for (pair, &record) in data.chunks_exact(FRAME_BYTES as usize).zip(&self.records) {
            let (begin, end) = pair.split_at(8);
            let tick =
                |bytes: &[u8]| u64::from_le_bytes(bytes.try_into().expect("an 8-byte timestamp"));
            match trail_times(record, (tick(begin), tick(end)), self.period, offset) {
                Ok(times) => read.times.push(times),
                Err(NoTimes::Unwritten) => read.unwritten += 1,
                Err(NoTimes::Reversed) => read.reversed += 1,
            }
        }
        Ok(read)
    }
}

/// Block until the queue's last submission is done, at most
/// [`RESOLVE_WAIT`]: zero-timeout polls through the device's maintain lock,
/// with a short sleep between them, as [`DeviceShared::wait`] does.
///
/// That the earlier frames are done too rests on Metal completing one
/// queue's command buffers in the order they were committed: wgpu-hal's
/// Metal fence takes the largest value whose submit's last buffer has
/// completed (its completed handler, `wgpu-hal-31.0.1/src/metal/mod.rs:788-809`),
/// and Metal may run buffers that share nothing side by side. First light's frames share
/// the retained target, so each one's passes wait for the last's. The
/// test that reads straight after unwaited frames makes the last frame
/// the long one in half its runs and a middle one in the other half.
fn last_frames_done(shared: &DeviceShared) -> Result<(), String> {
    let start = Instant::now();
    loop {
        let poll = wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(Duration::ZERO),
        };
        match shared.poll(poll) {
            Ok(_) => return Ok(()),
            Err(wgpu::PollError::Timeout) if start.elapsed() < RESOLVE_WAIT => {
                std::thread::sleep(WAIT_STEP);
            }
            Err(error) => return Err(format!("the run's last frames: {error}")),
        }
    }
}

/// The frame at `record`'s pass from its (begin, end) `ticks`, on the run's
/// stamp clock; no times if either timestamp is not one (see [`stamp_of`])
/// or the pass ends before it begins.
fn trail_times(
    record: usize,
    ticks: (u64, u64),
    period: f64,
    offset: u64,
) -> Result<TrailTimes, NoTimes> {
    let (Some(begin_ns), Some(end_ns)) = (
        stamp_of(ticks.0, period, offset),
        stamp_of(ticks.1, period, offset),
    ) else {
        return Err(NoTimes::Unwritten);
    };
    if end_ns < begin_ns {
        return Err(NoTimes::Reversed);
    }
    Ok(TrailTimes {
        record,
        begin_ns,
        end_ns,
    })
}

/// The host clock's lead over the run's stamps, ns: of eight reads of the
/// host clock, each between two stamps, the one whose stamps are closest,
/// against their midpoint. A preemption inside one read widens its bracket
/// and loses it, instead of shifting the whole run.
fn host_lead_over_stamps() -> u64 {
    let mut best: Option<(u64, u64)> = None;
    for _ in 0..8 {
        let before = stamp_ns(Instant::now());
        let host = host_now_ns();
        let after = stamp_ns(Instant::now());
        let width = after.saturating_sub(before);
        let lead = host.saturating_sub(before + width / 2);
        if best.is_none_or(|(narrowest, _)| width < narrowest) {
            best = Some((width, lead));
        }
    }
    best.map_or(0, |(_, lead)| lead)
}

/// A timestamp of `ticks` on the run's stamp clock: `period` ns a tick,
/// less `offset`, the host clock's lead over the stamps. `None` for a
/// timestamp the GPU did not write: zero, Metal's error value (all ones),
/// or one at or before the stamps' epoch.
///
/// A period of exactly 1 keeps the ticks as integers: an f64 holds host
/// ns exactly only up to 2^53 (104 days of uptime).
fn stamp_of(ticks: u64, period: f64, offset: u64) -> Option<u64> {
    if ticks == 0 || ticks == u64::MAX {
        return None;
    }
    let host_ns = if period == 1.0 {
        ticks
    } else {
        (ticks as f64 * period).round() as u64
    };
    host_ns.checked_sub(offset).filter(|&ns| ns > 0)
}

#[cfg(test)]
mod tests {
    use super::{NoTimes, TrailTimes, stamp_of, trail_times};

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
        assert_eq!(stamp_of(u64::MAX, 1.0, 0), None, "Metal's error value");
        assert_eq!(stamp_of(5, 1.0, 5), None, "at the epoch");
        assert_eq!(stamp_of(5, 1.0, 9), None, "before the epoch");
        let late = (1_u64 << 53) + 1;
        assert_eq!(stamp_of(late, 1.0, 0), Some(late), "past 2^53 ns, exact");
    }

    /// A pass is kept only when both its timestamps are times and it ends
    /// no earlier than it begins.
    #[test]
    fn a_pass_with_a_bad_or_reversed_timestamp_is_left_out() {
        let times = |begin_ns, end_ns| TrailTimes {
            record: 7,
            begin_ns,
            end_ns,
        };
        assert_eq!(trail_times(7, (10, 30), 1.0, 4), Ok(times(6, 26)));
        assert_eq!(trail_times(7, (10, 10), 1.0, 4), Ok(times(6, 6)));
        assert_eq!(trail_times(7, (30, 10), 1.0, 4), Err(NoTimes::Reversed));
        let unwritten = Err(NoTimes::Unwritten);
        assert_eq!(trail_times(7, (0, 30), 1.0, 4), unwritten, "no begin");
        assert_eq!(
            trail_times(7, (10, u64::MAX), 1.0, 4),
            unwritten,
            "an error end"
        );
        assert_eq!(
            trail_times(7, (3, 30), 1.0, 4),
            unwritten,
            "before the epoch"
        );
    }
}
