//! The bodies of RS-05's transitions. Setup runs outside the measured span;
//! each body measures exactly the transition through [`ColdProbe`].

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::Result;
use kui::render::{ShaderRegistry, UnifiedRenderer};
use kui::text::TextSystem;

use super::{ColdProbe, ns};
use crate::gpu::{HeadlessGpu, TARGET_FORMAT, headless_gpu};
use crate::report::ColdSample;
use crate::scene::ColdTransition;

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
