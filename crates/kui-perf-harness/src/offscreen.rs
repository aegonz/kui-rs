//! Off-screen frame driver.
//!
//! Builds a `kui_test::Harness` with the `pixels` feature so the run
//! exercises the same wgpu pipeline a real app would, then steps frames
//! deterministically: per-frame `tick()` mutates scene state →
//! `harness.pump()` runs rebuild + layout → `harness.render_to_image()`
//! runs the tessellator + GPU render path against an offscreen
//! `Rgba8UnormSrgb` texture. Wall time is measured around this full
//! cycle; `FrameMetrics` is reset before each frame and collected
//! after so per-phase stamps (rebuild / layout / render) reflect the
//! frame just measured.
//!
//! This mode has zero winit dependency and is deterministic — the
//! preferred mode for CI baselines + regression gating.

use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::aggregate::FrameSample;
use crate::scene::Scene;

pub fn run(scene: Arc<dyn Scene>, frames: u64) -> Vec<FrameSample> {
    tracing::info!(
        scene = scene.name(),
        frames,
        "starting offscreen harness run",
    );

    scene.setup();

    let (w, h) = scene.size();
    let scale = scene.scale_factor();
    let scene_for_factory = Arc::clone(&scene);
    let mut builder = kui_test::Harness::builder()
        .legacy_pump()
        .size(w, h)
        .scale_factor(scale);
    if scene.deterministic_font() {
        builder = builder.deterministic_font();
    }
    let mut harness = builder.build(move || scene_for_factory.root_blueprint());

    // Warm-up: pump_until_idle so initial mount + first layout costs
    // don't dominate the early samples. The bench window starts after
    // the tree is steady-state.
    harness.pump_until_idle();
    // Lifecycle hook: let the scene kick off post-mount work (e.g.
    // mount a chart widget, start a replay). Then re-settle.
    scene.after_warmup(&mut harness);
    harness.pump_until_idle();
    // Render once so the wgpu pipeline + atlas are warm before
    // measurement.
    let _warmup_image = harness.render_to_image();

    let mut samples = Vec::with_capacity(frames as usize);
    for frame in 0..frames {
        // Reset the global FrameMetrics so per-phase counters reflect
        // this frame only.
        kui::metrics::reset_metrics();

        // Mutate scene state before pumping the framework.
        scene.drive_input(&mut harness, frame);
        scene.tick(frame);

        // Advance the harness's virtual clock by ~16.67ms so tokio
        // timers + animation samples land where a real 60fps frame
        // would land.
        harness.advance_time(Duration::from_micros(16_667));

        let alloc_before = kui::alloc_counter::snapshot();
        let frame_start = Instant::now();
        // pump_timed() drives the full rebuild + layout + container.render()
        // cycle and returns per-phase durations measured under the same
        // Instant::now() boundaries window_task.rs uses in production. The
        // returned `render` slice covers `ViewContainer::render` (primitive
        // emission); the wgpu GPU work below is timed separately and added
        // into the render bucket so the JSON output's `render_ns` matches
        // the production definition (primitive emission + tessellation +
        // GPU submit + readback).
        let timing = harness.pump_timed();
        // render_to_image_with_timing() splits the wgpu work into:
        // - gpu_submit: texture/encoder setup, render-pass recording,
        //   copy-to-staging queueing, queue.submit. Production-relevant.
        // - readback: map_async + GPU wait + staging memcpy. This has
        //   NO production analogue (real apps present via swap chain),
        //   so it's a measurement artifact unique to the offscreen
        //   harness — surfaced as its own bucket so percheck can gate
        //   on production-relevant cost without readback jitter.
        let (image, render_timing) = harness.render_to_image_with_timing();
        let render_total = timing.render + render_timing.gpu_submit + render_timing.readback;
        let wall = frame_start.elapsed();
        // The image was allocated inside the measured window, so free it
        // there too: freed after `alloc_after`, it would undercount this
        // frame's deallocations by one image and read as retained memory.
        drop(image);
        let alloc_after = kui::alloc_counter::snapshot();
        let alloc_delta = alloc_after.delta_since(alloc_before);

        // Populate the global FrameMetrics fields that the
        // window_task.rs render loop normally fills in
        // (`record_frame_phase_times`, `record_frame_allocs`) so the
        // aggregator sees non-zero phase stamps in the JSON output.
        // Without this hand-wiring the per-phase percentiles would
        // collapse to 0 because the kui-test Harness does not call
        // those record functions itself.
        kui::metrics::metrics().record_frame_phase_times(
            timing.rebuild,
            timing.layout,
            render_total,
            wall,
        );
        kui::metrics::metrics().record_frame_allocs(alloc_delta);

        let metrics = kui::metrics::collect_metrics();
        samples.push(
            FrameSample::from_metrics(frame, wall, &metrics)
                .with_render_split(
                    timing.render,
                    render_timing.gpu_submit,
                    render_timing.readback,
                )
                .with_dealloc_counts(
                    alloc_delta.deallocs as u64,
                    alloc_delta.dealloc_bytes as u64,
                ),
        );

        if frame.is_multiple_of(60) {
            tracing::debug!(
                frame,
                wall_ns = wall.as_nanos() as u64,
                "offscreen frame complete"
            );
        }
    }

    tracing::info!(captured = samples.len(), "offscreen harness run complete");
    samples
}

#[cfg(test)]
mod tests {
    use std::sync::OnceLock;

    use kui::component::AnyView;
    use kui::component::primitives::TextView;
    use kui::text::TextMeasurer;

    use super::*;

    /// One label. Records whether the harness the driver built for it
    /// carries a text measurer.
    struct MeasurerProbe {
        deterministic_font: bool,
        has_measurer: OnceLock<bool>,
    }

    impl Scene for MeasurerProbe {
        fn name(&self) -> &'static str {
            "measurer_probe"
        }

        fn size(&self) -> (f32, f32) {
            (64.0, 32.0)
        }

        fn deterministic_font(&self) -> bool {
            self.deterministic_font
        }

        fn root_blueprint(&self) -> Box<dyn AnyView> {
            Box::new(TextView::new("probe"))
        }

        fn after_warmup(&self, harness: &mut kui_test::Harness) {
            let _ = self
                .has_measurer
                .set(harness.environment().contains::<TextMeasurer>());
        }
    }

    fn runs_with_a_measurer(deterministic_font: bool) -> bool {
        let scene = Arc::new(MeasurerProbe {
            deterministic_font,
            has_measurer: OnceLock::new(),
        });
        assert!(run(Arc::clone(&scene) as Arc<dyn Scene>, 0).is_empty());
        *scene
            .has_measurer
            .get()
            .expect("the driver calls after_warmup")
    }

    #[test]
    fn only_a_scene_that_asks_for_the_bundled_font_lays_out_with_a_measurer() {
        assert!(runs_with_a_measurer(true));
        assert!(!runs_with_a_measurer(false));
    }
}
