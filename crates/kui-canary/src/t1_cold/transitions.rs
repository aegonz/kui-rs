//! The bodies of RS-05's transitions. Setup runs outside the measured span;
//! each body measures exactly the transition through [`ColdProbe`].

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use kui::render::{ShaderRegistry, UnifiedRenderer};
use kui::text::TextSystem;

use super::harness::ColdRig;
use super::{COLD_SCALE, ColdProbe, ns};
use crate::gpu::{HeadlessGpu, TARGET_FORMAT, headless_gpu};
use crate::report::ColdSample;
use crate::scene::{CanaryScene, ColdTransition, SceneConfig, SceneId};
use crate::scenes::build_scene;
use crate::weights::ReplicaWeights;

/// UI frames before a transition: mount, settle, warm.
const WARM_FRAMES: usize = 3;

/// RS-01, set up for an offscreen tier: the scene the window shows.
fn charts_scene(weights: &ReplicaWeights) -> Result<Arc<dyn CanaryScene>> {
    let scene =
        build_scene(SceneId::Rs01, SceneConfig::t1(weights.clone())).context("RS-01 is built")?;
    scene.setup();
    Ok(scene)
}

/// `UnifiedRenderer::new` on a fresh device: every pipeline it builds up
/// front (302-433 ms cold at `7a1aa154`, measured). The device and the text
/// system are opened first, outside the span. On an agent run the OS Metal
/// shader cache is warm, so the reading is a warm-cache lower bound; the
/// owner clears the cache for the cold number.
pub(super) fn cold_pipelines() -> Result<ColdSample> {
    let gpu = headless_gpu(false)?;
    let text_system = Arc::new(Mutex::new(TextSystem::new()));
    Ok(build_pipelines(&gpu, text_system, &ShaderRegistry::new()))
}

/// The span of [`cold_pipelines`]: `UnifiedRenderer::new` on an open device.
/// It takes the device and the text system already open, so nothing the
/// caller does to open them can enter the reading.
pub(super) fn build_pipelines(
    gpu: &HeadlessGpu,
    text_system: Arc<Mutex<TextSystem>>,
    registry: &ShaderRegistry,
) -> ColdSample {
    let probe = ColdProbe::start(ColdTransition::ColdPipelines);
    let started = Instant::now();
    let renderer = UnifiedRenderer::new(
        Arc::clone(&gpu.device),
        Arc::clone(&gpu.queue),
        TARGET_FORMAT,
        text_system,
        registry,
    );
    let render_ns = ns(started);
    drop(renderer);
    probe.finish(0, render_ns)
}

/// A window's first frame: the container is built around RS-01's root (the
/// Charts tab and its chrome) and runs its first UI frame and render. The
/// pipelines and the font database are ready, so this is the about 24 ms
/// CPU of the first frame (measured at `7a1aa154`), not the cold build.
/// PW3's target for it is "not visible to the user".
pub(super) fn first_charts_show(weights: &ReplicaWeights) -> Result<ColdSample> {
    let scene = charts_scene(weights)?;
    let rig = ColdRig::new();
    let factory = Arc::clone(&scene);
    let probe = ColdProbe::start(ColdTransition::FirstChartsShow);
    let started = Instant::now();
    let mut cold = rig.mount(move || factory.root_blueprint());
    let mount_ns = ns(started);
    let (ui_ns, render_ns) = cold.frame(COLD_SCALE);
    Ok(probe.finish(mount_ns.saturating_add(ui_ns), render_ns))
}

/// The window moves from a scale-2 display to a scale-1 one: RS-01 is
/// warm at scale 2, then rendered once at scale 1, which re-rasterizes its
/// glyphs and icons at the new scale (5.5 ms at `7a1aa154`, measured). The
/// harness container is scale-agnostic (the scale lives in the renderer
/// until HA5 routes it through `FrameStep`), so the UI side is 0 here.
pub(super) fn dpi_2_to_1(weights: &ReplicaWeights) -> Result<ColdSample> {
    let scene = charts_scene(weights)?;
    let factory = Arc::clone(&scene);
    let mut cold = ColdRig::new().mount(move || factory.root_blueprint());
    for _ in 0..WARM_FRAMES {
        let _ = cold.frame(2.0);
    }
    let probe = ColdProbe::start(ColdTransition::Dpi2To1);
    let render_ns = cold.render(1.0);
    Ok(probe.finish(0, render_ns))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::weights::ReplicaWeights;

    #[test]
    fn first_charts_show_times_the_mount_and_the_first_frame() {
        let sample = first_charts_show(&ReplicaWeights::default()).expect("RS-01 shows");
        assert_eq!(sample.transition, ColdTransition::FirstChartsShow);
        assert!(sample.ui_ns > 0 && sample.render_ns > 0, "{sample:?}");
        assert_eq!(sample.total_ns, sample.ui_ns + sample.render_ns);
    }

    #[test]
    fn dpi_2_to_1_times_one_render_at_the_new_scale() {
        let sample = dpi_2_to_1(&ReplicaWeights::default()).expect("RS-01 renders");
        assert_eq!(sample.transition, ColdTransition::Dpi2To1);
        assert_eq!(sample.ui_ns, 0, "the container is scale-agnostic until HA5");
        assert!(sample.render_ns > 0);
    }
}
