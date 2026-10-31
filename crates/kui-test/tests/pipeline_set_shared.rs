//! Renderers on one device share its pipeline set.

#![cfg(feature = "pixels")]

use std::sync::Arc;

use kui::metrics::counters::PipelineCompiles;
use kui::render::{PipelineDesc, PipelineReady};
use kui_test::pixels::PixelRenderer;

/// A second pixel renderer on the first one's set compiles nothing: the set
/// has built every pipeline of its format.
#[test]
fn a_second_renderer_on_one_set_compiles_nothing() {
    let first = PixelRenderer::new();
    let before = PipelineCompiles::this_thread();
    let second = PixelRenderer::with_pipelines(
        Arc::clone(first.queue()),
        Arc::clone(first.pipelines()),
        first.text_system(),
    );
    assert_eq!(PipelineCompiles::this_thread().since(before).total(), 0);
    assert!(Arc::ptr_eq(first.pipelines(), second.pipelines()));
}

/// A second format on one set compiles its 18 engine pipelines (computed)
/// and no shader module: modules are per device.
#[test]
fn a_second_format_compiles_pipelines_and_no_module() {
    let renderer = PixelRenderer::new();
    let set = renderer.pipelines();
    let format = wgpu::TextureFormat::Bgra8Unorm;
    let before = PipelineCompiles::this_thread();
    for desc in PipelineDesc::engine(format) {
        set.wait(desc);
    }
    assert_eq!(PipelineCompiles::this_thread().since(before).total(), 18);
    assert!(
        PipelineDesc::engine(format).all(|desc| matches!(set.get(desc), PipelineReady::Ready(_)))
    );
}
