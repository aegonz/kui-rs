//! Opt-in main-pass GPU timing (`gpu-timing`, KUI v2 V0).
//!
//! This wraps wgpu-profiler 0.28 (wgpu 30), using only pass-level timestamp
//! writes (`Features::TIMESTAMP_QUERY`). Encoder-level timestamps
//! (`TIMESTAMP_QUERY_INSIDE_ENCODERS`) blanked the swap chain on macOS Metal
//! the last time this wrapper existed (removed in a972c519). Each timed pass
//! is labelled with its KUI frame id, so results that arrive frames later
//! are matched back to the right FrameTimings record. Without
//! `TIMESTAMP_QUERY` the timer is inert, and passes run untimed.
//!
//! # Deferred resolve
//!
//! A timed frame's queries are resolved only after the GPU has completed
//! the frame. This is one code path on every backend. The reason is Apple
//! Metal: there wgpu-hal resolves timestamp queries with a blit
//! `resolveCounters`. If that blit is recorded in the frame's own command
//! buffer, it races the pass's end-of-fragment sample and reads a stale end
//! value, so `end < begin`. A resolve submitted in a separate command buffer
//! straight after the frame was stale too. With the in-frame resolve, the
//! Task 13 review measured 0 valid frames out of 40 on an Apple M4 Pro.
//! Resolving after the frame's work has completed gives valid durations
//! that grow with the draw count.
//!
//! Each timed frame goes through these steps:
//! 1. `begin_frame` tags the frame, and its main passes carry timestamp
//!    writes.
//! 2. `end_frame`, which `finalize_frame` calls after the submit, registers
//!    `Queue::on_submitted_work_done`. The callback sets a flag.
//! 3. A later `end_frame` finds the flag set. It records
//!    `GpuProfiler::resolve_queries` on a small dedicated encoder, submits
//!    it, and ends the profiler frame, which maps the frame's read buffer.
//! 4. A later `end_frame` collects the mapped results for `drain_finished`.
//!
//! The render thread never blocks on the GPU: `end_frame` polls with
//! `PollType::Poll` only. [`GpuPassTimer::flush`] is the one blocking call,
//! and it is for headless callers.
//!
//! # Sampling
//!
//! At most one timed frame is in flight. While a timed frame is recorded,
//! or submitted but not yet resolved, `begin_frame` leaves the next frames
//! untimed. How many frames are timed therefore depends on how soon the GPU
//! completes each one. Measured on an Apple M4 Pro:
//! - Paced frames (the GPU finishes each frame before the next one is
//!   produced): 1 frame in 2.
//! - Unpaced frames with a bounded number in flight, as a swapchain allows
//!   (two or three): roughly 1 in 3 (0.29 to 0.43 per frame).
//! - Unbounded bursts that submit faster than the GPU runs them: far fewer,
//!   because the timer waits out the GPU's backlog (3 of 120 light frames).
//!
//! Consumers compute GPU p50/p95 over the timed subset, the FrameTimings
//! records whose `gpu` is `Some`.
//!
//! Pass times also depend on pacing. A pass that starts while the GPU is
//! still busy with earlier frames overlaps that work. In the same
//! measurements, such passes mostly read 2 to 4 times their paced time for
//! identical content, and occasionally more. GPU budget readings (K8″,
//! AT-15) should therefore come from paced runs.
//!
//! Resolved frames whose readback has not been collected yet stay below
//! `MAX_PENDING_FRAMES`, because `begin_frame` starts no timed frame at
//! that bound. wgpu-profiler's `end_frame` therefore never reaches its
//! pending-frame limit, where it would drop the newest pending frame.
//!
//! A timed frame's result lands about two frames after its submit, and only
//! when later frames run `finalize_frame`. An idle window therefore holds
//! its last result until it renders again. A headless caller, such as the
//! kui-canary T2 runner, calls `UnifiedRenderer::flush_gpu_timing` after its
//! last frame.
//!
//! # Allocation
//!
//! An active timer allocates on the render thread in every timed frame:
//! - each pass label is a `String`;
//! - wgpu-profiler keeps per-query and per-frame bookkeeping (the
//!   closed-query channel, the pending frame's query map, boxed buffer-map
//!   callbacks);
//! - the work-done callback is boxed;
//! - the resolve encoder is a separate submission;
//! - every finished frame comes back as a `Vec` of results.
//!
//! Unlike the `metrics` FrameTimings path, this is not allocation-free.
//! **Allocation-gated windowed runs (steady-state allocation budgets,
//! `alloc_counter` baselines) must not enable `gpu-timing`.** An inert
//! timer, or one with nothing tagged or outstanding, allocates nothing per
//! frame.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::Duration;

use kui_frame::timings::GpuFrameTiming;
use wgpu::{CommandEncoder, Device, Queue, RenderPass, RenderPassDescriptor};

use crate::metrics::{
    GpuTimingStatus, gpu_pass_label, parse_gpu_pass_label, summarize_pass_ranges,
};

/// wgpu-profiler's pending-frame limit. It drops the newest pending frame
/// when `end_frame` reaches it. `begin_frame` starts no timed frame while
/// this many readbacks are uncollected, so the limit is never reached.
const MAX_PENDING_FRAMES: usize = 4;
/// Finished frame summaries buffered between render-loop drains. Overflow is
/// dropped: those records simply stay without `gpu`.
const FINISHED_CAPACITY: usize = 8;
/// Bound on each GPU wait in [`GpuPassTimer::flush`]. It turns a stuck
/// driver into a logged warning instead of a hung headless run.
const FLUSH_TIMEOUT: Duration = Duration::from_secs(10);

/// Where the one timed frame the timer allows in flight is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TimedFrame {
    /// No timed frame is in flight. The next `begin_frame` is timed, unless
    /// readbacks are at `MAX_PENDING_FRAMES`.
    Idle,
    /// `frame_id`'s main passes carry timestamp writes until `end_frame`.
    Recording { frame_id: u64 },
    /// Submitted. `GpuPassTimer::work_done` flips once the GPU has completed
    /// the submission.
    Executing,
}

/// Main-pass GPU timer owned by one `UnifiedRenderer`.
pub(crate) struct GpuPassTimer {
    profiler: Option<wgpu_profiler::GpuProfiler>,
    status: GpuTimingStatus,
    timed: TimedFrame,
    next_pass: AtomicU32,
    /// Set by `Queue::on_submitted_work_done` once the executing frame's
    /// submission has completed. One flag is reused, because at most one
    /// callback is outstanding.
    work_done: Arc<AtomicBool>,
    /// Profiler frames ended (queries resolved) whose results are not yet
    /// collected.
    readbacks_pending: usize,
    finished: Vec<GpuFrameTiming>,
}

impl GpuPassTimer {
    /// A timer for `device`. It is inert (status `Unsupported`) without
    /// `TIMESTAMP_QUERY`, and inert (status `InitFailed`) if wgpu-profiler
    /// rejects its settings.
    pub(crate) fn new(device: &Device) -> Self {
        if !device.features().contains(wgpu::Features::TIMESTAMP_QUERY) {
            return Self::inert(GpuTimingStatus::Unsupported);
        }
        let settings = wgpu_profiler::GpuProfilerSettings {
            enable_timer_queries: true,
            enable_debug_groups: false,
            max_num_pending_frames: MAX_PENDING_FRAMES,
        };
        match wgpu_profiler::GpuProfiler::new(device, settings) {
            Ok(profiler) => Self {
                profiler: Some(profiler),
                ..Self::inert(GpuTimingStatus::Active)
            },
            Err(err) => {
                tracing::warn!(?err, "wgpu-profiler init failed; GPU pass timing disabled");
                Self::inert(GpuTimingStatus::InitFailed)
            }
        }
    }

    fn inert(status: GpuTimingStatus) -> Self {
        Self {
            profiler: None,
            status,
            timed: TimedFrame::Idle,
            next_pass: AtomicU32::new(0),
            work_done: Arc::new(AtomicBool::new(false)),
            readbacks_pending: 0,
            finished: Vec::with_capacity(FINISHED_CAPACITY),
        }
    }

    /// Whether passes are being timed.
    pub(crate) const fn status(&self) -> GpuTimingStatus {
        self.status
    }

    /// Time the passes recorded until [`Self::end_frame`] as frame
    /// `frame_id`, unless a timed frame is still in flight. In that case
    /// this frame runs untimed (see the module docs on sampling).
    pub(crate) fn begin_frame(&mut self, frame_id: u64) {
        if self.profiler.is_none() {
            return;
        }
        match self.timed {
            TimedFrame::Idle if self.readbacks_pending < MAX_PENDING_FRAMES => {
                self.timed = TimedFrame::Recording { frame_id };
                *self.next_pass.get_mut() = 0;
            }
            // Tagged but never ended. `Compositor::composite` cancels the tag
            // of a frame the surface skipped at acquire, so only a caller
            // that renders without `finalize_frame` gets here. Pass indices
            // keep counting, so labels stay distinct.
            TimedFrame::Recording { .. } => self.timed = TimedFrame::Recording { frame_id },
            TimedFrame::Idle | TimedFrame::Executing => {}
        }
    }

    /// Drop the tag of a frame that recorded no timed pass, such as one the
    /// surface skipped at acquire. A later untagged render is then not timed
    /// under its id.
    pub(crate) fn cancel_frame(&mut self) {
        if matches!(self.timed, TimedFrame::Recording { .. }) && *self.next_pass.get_mut() == 0 {
            self.timed = TimedFrame::Idle;
        }
    }

    /// Begin a render pass from `descriptor`, with begin and end timestamp
    /// writes when a frame is tagged, and run `record` on it.
    pub(crate) fn scoped_render_pass<F>(
        &self,
        encoder: &mut CommandEncoder,
        descriptor: RenderPassDescriptor<'_>,
        record: F,
    ) where
        F: FnOnce(&mut RenderPass<'_>),
    {
        let (Some(profiler), TimedFrame::Recording { frame_id }) =
            (self.profiler.as_ref(), self.timed)
        else {
            let mut pass = encoder.begin_render_pass(&descriptor);
            record(&mut pass);
            return;
        };
        let pass_index = self.next_pass.fetch_add(1, Ordering::Relaxed);
        let query = profiler.begin_pass_query(gpu_pass_label(frame_id, pass_index), encoder);
        {
            let mut timed = descriptor;
            timed.timestamp_writes = query.render_pass_timestamp_writes();
            let mut pass = encoder.begin_render_pass(&timed);
            record(&mut pass);
        }
        profiler.end_query(encoder, query);
    }

    /// Advance the timed frame after a submit (`finalize_frame`). It never
    /// blocks: it polls with `PollType::Poll` only.
    /// - A frame tagged since `begin_frame` that recorded timed passes starts
    ///   executing. The timer asks the queue to flag its completion.
    /// - An executing frame whose completion is flagged has its queries
    ///   resolved on a dedicated submission, and its profiler frame ends.
    /// - Readbacks that have landed are summarised for `drain_finished`.
    ///   This runs before a profiler frame ends as well as after, so a
    ///   landed readback is collected first.
    pub(crate) fn end_frame(&mut self, device: &Device, queue: &Queue) {
        if self.profiler.is_none() {
            return;
        }
        self.poll_and_collect(device, queue);
        match self.timed {
            TimedFrame::Recording { .. } if *self.next_pass.get_mut() > 0 => {
                self.work_done.store(false, Ordering::Relaxed);
                let work_done = Arc::clone(&self.work_done);
                queue.on_submitted_work_done(move || work_done.store(true, Ordering::Release));
                self.timed = TimedFrame::Executing;
            }
            // Tagged, but the frame recorded no main pass (nothing to draw).
            TimedFrame::Recording { .. } => self.timed = TimedFrame::Idle,
            TimedFrame::Executing => {
                if self.resolve_completed_frame(device, queue) {
                    self.poll_and_collect(device, queue);
                }
            }
            TimedFrame::Idle => {}
        }
    }

    /// Wait for the timed frame in flight, resolve its queries, and wait for
    /// every readback, so all results are drainable. This blocks on the GPU,
    /// with each wait bounded by `FLUSH_TIMEOUT`. It is for headless callers
    /// only, never the windowed render thread. A frame tagged but not yet
    /// ended (no `finalize_frame` since its render) is left alone.
    pub(crate) fn flush(&mut self, device: &Device, queue: &Queue) {
        if self.profiler.is_none() {
            return;
        }
        if self.timed == TimedFrame::Executing {
            if !wait_for_gpu(device) {
                return;
            }
            self.resolve_completed_frame(device, queue);
        }
        if self.readbacks_pending > 0 && wait_for_gpu(device) {
            self.collect_finished(queue);
        }
    }

    /// Move finished summaries into `out`.
    pub(crate) fn drain_finished(&mut self, out: &mut Vec<GpuFrameTiming>) {
        out.append(&mut self.finished);
    }

    /// Resolve the executing frame if the GPU has completed it, and end its
    /// profiler frame. Returns whether a profiler frame ended.
    fn resolve_completed_frame(&mut self, device: &Device, queue: &Queue) -> bool {
        if self.timed != TimedFrame::Executing || !self.work_done.load(Ordering::Acquire) {
            return false;
        }
        let Some(profiler) = self.profiler.as_mut() else {
            return false;
        };
        self.timed = TimedFrame::Idle;
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui gpu pass timer resolve"),
        });
        profiler.resolve_queries(&mut encoder);
        queue.submit(std::iter::once(encoder.finish()));
        match profiler.end_frame() {
            Ok(()) => {
                self.readbacks_pending += 1;
                true
            }
            Err(err) => {
                tracing::warn!(?err, "gpu pass timer end_frame failed");
                false
            }
        }
    }

    /// Poll without blocking and collect landed readbacks, if anything is
    /// outstanding.
    fn poll_and_collect(&mut self, device: &Device, queue: &Queue) {
        if self.timed != TimedFrame::Executing && self.readbacks_pending == 0 {
            return;
        }
        if let Err(err) = device.poll(wgpu::PollType::Poll) {
            tracing::warn!(?err, "device.poll failed while collecting GPU pass timings");
        }
        self.collect_finished(queue);
    }

    /// Summarise every profiler frame whose readback has landed.
    fn collect_finished(&mut self, queue: &Queue) {
        let Some(profiler) = self.profiler.as_mut() else {
            return;
        };
        let period = queue.get_timestamp_period();
        while let Some(results) = profiler.process_finished_frame(period) {
            self.readbacks_pending = self.readbacks_pending.saturating_sub(1);
            if let Some((frame_id, _)) = results
                .iter()
                .find_map(|result| parse_gpu_pass_label(&result.label))
                && self.finished.len() < FINISHED_CAPACITY
            {
                self.finished.push(summarize_pass_ranges(
                    frame_id,
                    results.into_iter().map(|result| result.time),
                ));
            }
        }
    }
}

/// Block until the GPU has completed every submission so far, bounded by
/// `FLUSH_TIMEOUT`. Returns whether the wait succeeded.
fn wait_for_gpu(device: &Device) -> bool {
    match device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: Some(FLUSH_TIMEOUT),
    }) {
        Ok(_) => true,
        Err(err) => {
            tracing::warn!(
                ?err,
                "device.poll(Wait) failed while flushing GPU pass timings"
            );
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Mutex;

    use super::*;
    use crate::layout::{Rect, Size};
    use crate::metrics::GpuTimingStatus;
    use crate::render::{Primitive, ShaderRegistry, TestGpuFixture, UnifiedRenderer};
    use crate::style::Color;
    use crate::text::TextSystem;

    /// Bound on each wait for a paced frame. A frame of a few thousand rects
    /// finishes in milliseconds, lavapipe included. The bound turns a stuck
    /// driver into a failure instead of a hung CI job.
    const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

    /// A `TIMESTAMP_QUERY` device on the first Vulkan or Metal adapter (the
    /// backends `GraphicsContext::new` uses) that exposes the feature.
    ///
    /// Whether a test runs or skips depends only on the machine, never on
    /// the run. Adapter enumeration order is fixed, the choice depends only
    /// on adapter features, and nothing here depends on timing. `Err`
    /// carries the skip reason. Each test prints the adapter it ran on, or
    /// why it skipped, on stderr (`--nocapture`).
    /// - On the owner's Mac, the Metal adapter runs the tests.
    /// - The CI Linux job installs `mesa-vulkan-drivers` (lavapipe).
    ///   wgpu-hal 30 exposes `TIMESTAMP_QUERY` on Vulkan when the queue's
    ///   `timestampValidBits` is at least 36, which lavapipe is expected to
    ///   meet. The tests are therefore expected to run there.
    /// - The CI macOS job runs them if its virtual Apple GPU supports
    ///   stage-boundary counter sampling.
    ///
    /// Neither CI case has been confirmed from a CI log yet.
    fn timestamp_device() -> Result<(Device, Queue, wgpu::AdapterInfo), String> {
        let backends = wgpu::Backends::VULKAN | wgpu::Backends::METAL;
        let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = backends;
        let instance = wgpu::Instance::new(descriptor);
        let adapters = pollster::block_on(instance.enumerate_adapters(backends));
        let adapter_count = adapters.len();
        let adapter = adapters
            .into_iter()
            .find(|adapter| adapter.features().contains(wgpu::Features::TIMESTAMP_QUERY))
            .ok_or_else(|| {
                format!("none of {adapter_count} Vulkan/Metal adapters exposes TIMESTAMP_QUERY")
            })?;
        let info = adapter.get_info();
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("kui gpu_pass_timer test"),
            required_features: wgpu::Features::TIMESTAMP_QUERY,
            required_limits: adapter.limits(),
            memory_hints: wgpu::MemoryHints::default(),
            trace: wgpu::Trace::Off,
            experimental_features: wgpu::ExperimentalFeatures::default(),
        }))
        .map_err(|err| format!("request_device failed on {}: {err}", info.name))?;
        Ok((device, queue, info))
    }

    /// Block until every submission so far has completed.
    fn wait_for_frame(device: &Device) {
        device
            .poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: Some(FRAME_TIMEOUT),
            })
            .expect("the submitted frame completes");
    }

    fn target_view(device: &Device) -> wgpu::TextureView {
        device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("gpu_pass_timer_target"),
                size: wgpu::Extent3d {
                    width: 64,
                    height: 64,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            })
            .create_view(&wgpu::TextureViewDescriptor::default())
    }

    fn cleared_attachment(
        view: &wgpu::TextureView,
    ) -> [Option<wgpu::RenderPassColorAttachment<'_>>; 1] {
        [Some(wgpu::RenderPassColorAttachment {
            view,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                store: wgpu::StoreOp::Store,
            },
            depth_slice: None,
        })]
    }

    fn cleared_pass<'a>(
        attachments: &'a [Option<wgpu::RenderPassColorAttachment<'a>>],
    ) -> RenderPassDescriptor<'a> {
        RenderPassDescriptor {
            label: Some("gpu_pass_timer_pass"),
            color_attachments: attachments,
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        }
    }

    /// Tag, record one cleared pass, submit and end frame `frame_id` on a
    /// bare timer. Returns whether the frame was timed.
    fn timer_frame(
        timer: &mut GpuPassTimer,
        device: &Device,
        queue: &Queue,
        view: &wgpu::TextureView,
        frame_id: u64,
    ) -> bool {
        timer.begin_frame(frame_id);
        let tagged = timer.timed == TimedFrame::Recording { frame_id };
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("gpu_pass_timer_frame"),
        });
        let attachments = cleared_attachment(view);
        timer.scoped_render_pass(&mut encoder, cleared_pass(&attachments), |_pass| {});
        queue.submit(std::iter::once(encoder.finish()));
        timer.end_frame(device, queue);
        tagged
    }

    /// A `UnifiedRenderer` on a `TIMESTAMP_QUERY` device, drawing into an
    /// offscreen target the way a headless T2 runner would.
    struct OffscreenRenderer {
        device: Arc<Device>,
        queue: Arc<Queue>,
        renderer: UnifiedRenderer,
        texture: wgpu::Texture,
        view: wgpu::TextureView,
        viewport: Size,
    }

    impl OffscreenRenderer {
        fn new(device: Device, queue: Queue, size: u32) -> Self {
            let device = Arc::new(device);
            let queue = Arc::new(queue);
            let format = wgpu::TextureFormat::Rgba8UnormSrgb;
            let renderer = UnifiedRenderer::new(
                Arc::clone(&device),
                Arc::clone(&queue),
                format,
                Arc::new(Mutex::new(TextSystem::new())),
                &ShaderRegistry::new(),
                crate::graphics::GpuErrorCount::default(),
            );
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("offscreen_gpu_timing_target"),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            Self {
                device,
                queue,
                renderer,
                texture,
                view,
                viewport: Size::new(size as f32, size as f32),
            }
        }

        /// Render `content` as one frame (tagged `frame_id` when given),
        /// submit it, and finalize it.
        fn frame(&mut self, frame_id: Option<u64>, content: &[Primitive]) {
            if let Some(frame_id) = frame_id {
                self.renderer.begin_gpu_timing_frame(frame_id);
            }
            let mut encoder = self
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("offscreen_gpu_timing_frame"),
                });
            self.renderer.render(
                &mut encoder,
                &self.view,
                &self.texture,
                content,
                self.viewport,
                1.0,
                None,
                &[],
            );
            self.queue.submit(std::iter::once(encoder.finish()));
            self.renderer.finalize_frame();
        }

        /// Flush GPU timing, then drain every result into `out`.
        fn flush_into(&mut self, out: &mut Vec<GpuFrameTiming>) {
            self.renderer.flush_gpu_timing(&self.device);
            self.renderer.drain_gpu_frame_timings(out);
        }
    }

    /// `count` overlapping, half-transparent rects: real fragment work.
    fn overlapping_rects(count: u16) -> Vec<Primitive> {
        (0..count)
            .map(|index| {
                Primitive::filled_rect(
                    Rect::from_xywh(
                        f32::from(index % 40) * 25.0,
                        f32::from((index / 40) % 40) * 25.0,
                        40.0,
                        40.0,
                    ),
                    Color::rgba(200, 100, (index % 256) as u8, 128),
                )
            })
            .collect()
    }

    #[test]
    fn devices_without_timestamp_query_leave_the_timer_inert() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            return; // no adapter available (CI) — skip
        };
        let timer = GpuPassTimer::new(&fixture.device);
        assert_eq!(
            timer.status(),
            GpuTimingStatus::Unsupported,
            "the fixture device requests no features"
        );
    }

    #[test]
    fn an_inert_timer_still_records_the_pass_and_reports_nothing() {
        let Some(fixture) = TestGpuFixture::try_new() else {
            return; // no adapter available (CI) — skip
        };
        let mut timer = GpuPassTimer::new(&fixture.device);
        timer.begin_frame(1);
        let view = target_view(&fixture.device);
        let mut encoder = fixture
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("inert_timer_test"),
            });
        let recorded = Cell::new(false);
        timer.scoped_render_pass(
            &mut encoder,
            cleared_pass(&cleared_attachment(&view)),
            |_pass: &mut RenderPass<'_>| recorded.set(true),
        );
        fixture.queue.submit(std::iter::once(encoder.finish()));
        timer.end_frame(&fixture.device, &fixture.queue);
        timer.flush(&fixture.device, &fixture.queue);
        assert!(recorded.get(), "the pass body must run without timing");
        let mut finished = Vec::new();
        timer.drain_finished(&mut finished);
        assert!(finished.is_empty(), "an inert timer reports nothing");
    }

    /// Every timed frame reports exactly once, under its own id, and no two
    /// consecutive frames are timed. The back-to-back phase is the case in
    /// which wgpu-profiler used to drop pending frames: before the deferred
    /// resolve, 12 frames submitted back to back returned only frames 1-3.
    /// The paced phase pins the 1-in-2 sampling. Cleared passes only, so
    /// the timestamps themselves are not asserted here; the
    /// `UnifiedRenderer` test below asserts them.
    #[test]
    fn every_timed_frame_reports_once_and_one_frame_is_in_flight() {
        let (device, queue, adapter) = match timestamp_device() {
            Ok(found) => found,
            Err(reason) => {
                eprintln!("every_timed_frame_reports_once: skipped: {reason}");
                return;
            }
        };
        eprintln!(
            "every_timed_frame_reports_once: running on {} ({:?}, {:?})",
            adapter.name, adapter.backend, adapter.device_type
        );
        let mut timer = GpuPassTimer::new(&device);
        assert_eq!(timer.status(), GpuTimingStatus::Active);
        let view = target_view(&device);
        let mut timed_ids = Vec::new();
        let mut finished = Vec::new();

        // Back to back: no waits between frames.
        for frame_id in 1..=12 {
            if timer_frame(&mut timer, &device, &queue, &view, frame_id) {
                timed_ids.push(frame_id);
            }
            timer.drain_finished(&mut finished);
        }
        timer.flush(&device, &queue);
        timer.drain_finished(&mut finished);

        // Paced: the GPU completes each frame before the next one starts.
        let mut paced = Vec::new();
        for frame_id in 101..=108 {
            if timer_frame(&mut timer, &device, &queue, &view, frame_id) {
                timed_ids.push(frame_id);
                paced.push(frame_id);
            }
            wait_for_frame(&device);
            timer.drain_finished(&mut finished);
        }
        timer.flush(&device, &queue);
        timer.drain_finished(&mut finished);

        eprintln!("every_timed_frame_reports_once: timed {timed_ids:?}, finished {finished:?}");
        assert_eq!(timed_ids.first(), Some(&1), "the first frame is timed");
        assert!(
            timed_ids.windows(2).all(|pair| pair[1] >= pair[0] + 2),
            "no two consecutive frames are timed: {timed_ids:?}"
        );
        assert_eq!(
            paced,
            [101, 103, 105, 107],
            "paced frames alternate between timed and untimed"
        );
        let reported: Vec<u64> = finished.iter().map(|timing| timing.frame_id).collect();
        assert_eq!(
            reported, timed_ids,
            "every timed frame reports exactly once"
        );
        assert!(
            finished.iter().all(|timing| timing.pass_count == 1),
            "one timed pass per frame: {finished:?}"
        );
    }

    /// End to end through `UnifiedRenderer`, with draw-bearing frames: the
    /// main passes of real content are timed, and at least 90% of the timed
    /// frames report valid, non-zero GPU time. Before the deferred resolve,
    /// every such frame on Apple Metal was degenerate (`end < begin`).
    #[test]
    fn unified_renderer_reports_valid_gpu_time_for_draw_bearing_frames() {
        const PACED_FRAMES: u64 = 20;
        const UNPACED_FRAMES: u64 = 40;

        let (device, queue, adapter) = match timestamp_device() {
            Ok(found) => found,
            Err(reason) => {
                eprintln!("unified_renderer_reports_valid_gpu_time: skipped: {reason}");
                return;
            }
        };
        eprintln!(
            "unified_renderer_reports_valid_gpu_time: running on {} ({:?}, {:?})",
            adapter.name, adapter.backend, adapter.device_type
        );
        let mut target = OffscreenRenderer::new(device, queue, 1024);
        assert_eq!(target.renderer.gpu_timing_status(), GpuTimingStatus::Active);
        let rects = overlapping_rects(3000);

        let mut paced = Vec::new();
        for frame_id in 1..=PACED_FRAMES {
            target.frame(Some(frame_id), &rects);
            wait_for_frame(&target.device);
            target.renderer.drain_gpu_frame_timings(&mut paced);
        }
        target.flush_into(&mut paced);

        let mut unpaced = Vec::new();
        let first_unpaced = 1000;
        for frame_id in first_unpaced..first_unpaced + UNPACED_FRAMES {
            target.frame(Some(frame_id), &rects);
            target.renderer.drain_gpu_frame_timings(&mut unpaced);
        }
        target.flush_into(&mut unpaced);

        // Neither an untagged frame nor a tagged frame with nothing to draw
        // reports anything.
        target.frame(None, &rects);
        target.frame(Some(5000), &[]);
        wait_for_frame(&target.device);
        let mut stray = Vec::new();
        target.flush_into(&mut stray);

        eprintln!("unified_renderer_reports_valid_gpu_time: paced {paced:?}");
        eprintln!("unified_renderer_reports_valid_gpu_time: unpaced {unpaced:?}");
        let paced_ids: Vec<u64> = paced.iter().map(|timing| timing.frame_id).collect();
        let odd_ids: Vec<u64> = (1..=PACED_FRAMES).step_by(2).collect();
        assert_eq!(
            paced_ids, odd_ids,
            "paced frames alternate between timed and untimed, and every timed frame reports"
        );
        let unpaced_ids: Vec<u64> = unpaced.iter().map(|timing| timing.frame_id).collect();
        assert_eq!(
            unpaced_ids.first(),
            Some(&first_unpaced),
            "the first frame after a flush is timed"
        );
        assert!(
            unpaced_ids.windows(2).all(|pair| pair[1] >= pair[0] + 2),
            "no two consecutive frames are timed: {unpaced_ids:?}"
        );
        assert!(stray.is_empty(), "untimed frames report nothing: {stray:?}");

        let timed: Vec<&GpuFrameTiming> = paced.iter().chain(&unpaced).collect();
        assert!(
            timed.iter().all(|timing| timing.pass_count == 1),
            "one main pass per frame: {timed:?}"
        );
        let valid = timed
            .iter()
            .filter(|timing| timing.is_valid() && timing.busy_ns > 0)
            .count();
        assert!(
            valid * 10 >= timed.len() * 9,
            "{valid} of {} timed frames are valid with busy_ns > 0 on {} ({:?}); at least 90% must be",
            timed.len(),
            adapter.name,
            adapter.backend
        );
    }
}
