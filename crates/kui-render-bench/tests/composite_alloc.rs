//! A composite allocates and frees nothing of kui-render's own: a frame's
//! only allocations and frees on the composite are wgpu's (the drawable's
//! view and the pass). Needs the Metal adapter; never skipped.

use kui_render::{DeviceOptions, DeviceShared, RetainedTarget, WindowConfig, WindowRenderer};
use kui_render_bench::counters::{self, Counting, Region, Snapshot};
use kui_render_bench::gpu_wait;

#[global_allocator]
static ALLOC: Counting = counters::counting();

/// Composites of one target onto a drawable larger than it, after a few
/// of warm-up: none allocates or frees in the renderer's own region (the
/// drawable's view, made and dropped in wgpu's: F-333), and wgpu's region
/// sees at least one allocation and one free a frame (the counter reads
/// the composite).
#[test]
fn a_composite_allocates_nothing_of_its_own() {
    // A device of its own, so no other test's resources reach its pools.
    let shared = DeviceShared::new(&DeviceOptions::default())
        .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
    let window = WindowRenderer::new(&shared, WindowConfig::default());
    let target = RetainedTarget::new(&shared, 64, 48);
    let drawable = shared.device().create_texture(&wgpu::TextureDescriptor {
        label: Some("test drawable"),
        size: wgpu::Extent3d {
            width: 80,
            height: 60,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: RetainedTarget::FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    let frame = |counted: &mut Snapshot| {
        let mut encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let before = Snapshot::now();
        window.composite(&mut encoder, &target, &drawable);
        counted.add(Snapshot::now().since(before));
        let index = shared
            .submit(encoder.finish())
            .expect("a live device submits");
        gpu_wait::submission(&shared, &index, "the composite completes");
    };
    let mut warm = Snapshot::default();
    for _ in 0..8 {
        frame(&mut warm);
    }
    let mut counted = Snapshot::default();
    let frames = 120;
    for _ in 0..frames {
        frame(&mut counted);
    }
    let own = counted.region(Region::Own);
    assert_eq!(
        (own.allocs, own.alloc_bytes),
        (0, 0),
        "the composite's own allocations over {frames} frames"
    );
    assert_eq!(
        (own.deallocs, own.dealloc_bytes),
        (0, 0),
        "the composite's own frees over {frames} frames"
    );
    let wgpu = counted.region(Region::Wgpu);
    assert!(
        wgpu.allocs >= frames && wgpu.deallocs >= frames,
        "wgpu's region saw at least one allocation and one free a composite: {wgpu:?}"
    );
}
