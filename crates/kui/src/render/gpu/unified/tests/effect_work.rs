//! What the unified renderer counts of its own work, one frame at a time
//! ([`RenderWorkCounts`]).
//!
//! Each test reads its own renderer's running total
//! ([`UnifiedRenderer::render_work`]) before and after a frame, so tests
//! drawing in parallel do not see each other's work. Every frame here is
//! drawn at scale 1, where logical and physical pixels coincide.

use std::time::Duration;

use super::boundary_blocks::{gpu, hit_slice};
use super::*;
use crate::layout::{CornerRadii, Point, Rect};
use crate::render::{
    BackdropBlurPrimitive, BoundarySlice, GroupPrimitive, ShaderRegistry, ShaderSchema,
    ShaderSource, ShaderUniforms,
};
use crate::style::{Color, Stroke};

/// The viewport of every frame here, and the size of its target.
const VIEWPORT: Size = Size::new(400.0, 300.0);

/// A paint shader that fills its bounds white.
const WHITE_PAINT: &str = "\
@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return vec4<f32>(1.0, 1.0, 1.0, 1.0);
}
";

/// A target the size of [`VIEWPORT`].
fn target(fixture: &test_gpu_fixture::TestGpuFixture) -> (wgpu::Texture, wgpu::TextureView) {
    scissor_test_target(fixture, VIEWPORT.width as u32, VIEWPORT.height as u32)
}

/// `after`'s counts less `before`'s, field by field.
const fn since(after: RenderWorkCounts, before: RenderWorkCounts) -> RenderWorkCounts {
    RenderWorkCounts {
        tessellated_primitives: after.tessellated_primitives - before.tessellated_primitives,
        occlusion_culled: after.occlusion_culled - before.occlusion_culled,
        effect_copies: after.effect_copies - before.effect_copies,
        effect_blur_passes: after.effect_blur_passes - before.effect_blur_passes,
        effect_composites: after.effect_composites - before.effect_composites,
    }
}

/// A frame's work that is `n` tessellated primitives and nothing else.
fn tessellated(n: u64) -> RenderWorkCounts {
    RenderWorkCounts {
        tessellated_primitives: n,
        ..RenderWorkCounts::default()
    }
}

/// Encode, submit and finalize one frame of `primitives` at scale 1, wait
/// for the device, and return the work the renderer counted for it.
fn render_work_frame(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    target: &(wgpu::Texture, wgpu::TextureView),
    primitives: &[Primitive],
    slices: &[BoundarySlice],
    viewport: Size,
    damage: Option<&[Rect]>,
) -> RenderWorkCounts {
    let (texture, view) = target;
    let before = renderer.render_work();
    let mut encoder = fixture
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kui effect work test encoder"),
        });
    renderer.render(
        &mut encoder,
        view,
        texture,
        primitives,
        viewport,
        1.0,
        damage,
        slices,
    );
    fixture.queue.submit(std::iter::once(encoder.finish()));
    let _ = fixture.device.poll(wgpu::PollType::wait_indefinitely());
    renderer.finalize_frame();
    since(renderer.render_work(), before)
}

/// A 20 px square of `color` at `column` and `row` of a grid with a 30 px
/// pitch, clear of every other square of the grid.
fn square(column: usize, row: usize, color: Color) -> Primitive {
    Primitive::filled_rect(
        Rect::from_xywh(
            10.0 + 30.0 * column as f32,
            10.0 + 30.0 * row as f32,
            20.0,
            20.0,
        ),
        color,
    )
}

/// `n` small squares, then one opaque rect over the whole viewport that
/// occludes every one of them.
fn occluded_squares(n: usize) -> Vec<Primitive> {
    let mut primitives: Vec<Primitive> = (0..n)
        .map(|i| {
            Primitive::filled_rect(
                Rect::from_xywh(
                    10.0 + 12.0 * (i % 30) as f32,
                    10.0 + 12.0 * (i / 30) as f32,
                    10.0,
                    10.0,
                ),
                Color::RED,
            )
        })
        .collect();
    primitives.push(Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, VIEWPORT.width, VIEWPORT.height),
        Color::BLUE,
    ));
    primitives
}

/// Every primitive the CPU tessellates counts once, a group's children
/// included and the group itself not. Nothing outside a boundary slice is
/// retained, so the same frame again tessellates all of it again.
#[test]
fn a_frame_counts_each_tessellated_primitive_once() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    let mut primitives: Vec<Primitive> = (0..10).map(|i| square(i, 0, Color::RED)).collect();
    primitives.push(Primitive::Group(GroupPrimitive::with_primitives(
        (0..3).map(|i| square(i, 2, Color::GREEN)).collect(),
    )));

    for frame in ["the first frame", "the same frame again"] {
        let work = render_work_frame(
            &fixture,
            &mut renderer,
            &target,
            &primitives,
            &[],
            VIEWPORT,
            None,
        );
        assert_eq!(work, tessellated(13), "{frame}: 10 rects and 3 children");
    }
    assert_eq!(errors.get(), 0);
}

/// The static-graphic, shader and backdrop-blur singletons count where
/// they are dispatched, and the children of an effect group where its
/// scratch pass tessellates them: once each.
#[test]
fn singletons_and_effect_group_children_count_once_each() {
    let Some(fixture) = gpu() else { return };
    let mut registry = ShaderRegistry::new();
    let white = registry.register(
        "white_paint",
        ShaderSource::Wgsl(WHITE_PAINT),
        ShaderSchema::paint(),
    );
    let layout = Arc::clone(&registry.lookup(white).layout);
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &registry,
        errors.clone(),
    );
    let target = target(&fixture);
    // The backdrop blur comes last, so occlusion leaves everything before
    // it alone.
    let primitives = vec![
        Primitive::blur_group(
            vec![square(3, 0, Color::RED), square(4, 0, Color::GREEN)],
            4.0,
        ),
        Primitive::StaticGraphic(static_graphic_primitive(
            32.0,
            32.0,
            GraphicQuality::Automatic,
        )),
        Primitive::shader(
            Rect::from_xywh(200.0, 10.0, 40.0, 40.0),
            white,
            ShaderUniforms::new(layout),
        ),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(20.0, 150.0, 100.0, 60.0),
            CornerRadii::ZERO,
            8.0,
        )),
    ];

    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[],
        VIEWPORT,
        None,
    );
    assert_eq!(
        work.tessellated_primitives, 5,
        "2 blurred children, a static graphic, a shader and a backdrop blur: {work:?}"
    );
    assert_eq!(work.occlusion_culled, 0, "{work:?}");
    assert_eq!(errors.get(), 0);
}

/// What occlusion drops is counted, and it is not tessellated.
#[test]
fn occluded_rects_are_counted_and_not_tessellated() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);

    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &occluded_squares(5),
        &[],
        VIEWPORT,
        None,
    );
    assert_eq!(
        work,
        RenderWorkCounts {
            tessellated_primitives: 1,
            occlusion_culled: 5,
            ..RenderWorkCounts::default()
        },
        "the 5 squares are occluded and only the rect over them is drawn"
    );
    assert_eq!(errors.get(), 0);
}

/// Occlusion does not run beside boundary slices, so a frame with one
/// counts nothing occluded. A slice is tessellated when it populates, and
/// a cache-hit slice that replays its retained geometry is not counted.
#[test]
fn a_frame_with_boundary_slices_counts_no_occlusion() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let target = target(&fixture);
    let primitives = occluded_squares(5);
    let slice = hit_slice(0..5);

    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[slice],
        VIEWPORT,
        None,
    );
    assert_eq!(
        work,
        tessellated(6),
        "the populating frame tessellates the slice's 5 squares and the rect, and culls nothing"
    );

    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[slice],
        VIEWPORT,
        None,
    );
    assert_eq!(
        work,
        tessellated(1),
        "the replaying frame tessellates only the rect after the slice"
    );
    assert_eq!(errors.get(), 0);
}

/// `render_source_v2` returns early when the frame has nothing to draw and
/// when its viewport has no pixel, and otherwise after its main passes. Each
/// return records the frame's work once.
#[test]
fn every_return_path_flushes_its_counts_once() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);

    // A zero-length line has bounds, so occlusion keeps it, and its
    // tessellation emits no index: the frame has no batch.
    let point = Point::new(10.0, 10.0);
    let index_less = [Primitive::line(point, point, Stroke::new(Color::RED, 2.0))];
    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &index_less,
        &[],
        VIEWPORT,
        None,
    );
    assert!(renderer.scratch_batches.is_empty(), "nothing to draw");
    assert_eq!(work, tessellated(1), "the return with nothing to draw");

    // Unclipped rects batch whatever the viewport, and a viewport without
    // pixels has no scissor.
    let rects: Vec<Primitive> = (0..3).map(|i| square(i, 0, Color::RED)).collect();
    let no_pixels = Size::new(0.0, 0.0);
    assert!(ScissorRect::from_viewport(no_pixels).is_none());
    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &rects,
        &[],
        no_pixels,
        None,
    );
    assert!(!renderer.scratch_batches.is_empty(), "the rects batched");
    assert_eq!(work, tessellated(3), "the return without a scissor");

    let work = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &rects,
        &[],
        VIEWPORT,
        None,
    );
    assert_eq!(work, tessellated(3), "the return after the main passes");
    assert_eq!(errors.get(), 0);
}

/// A frame's prep counts reach the process-wide collector that
/// `FrameMetrics` is read from.
#[test]
#[cfg(feature = "metrics")]
fn a_frame_s_prep_counts_reach_the_frame_collector() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    let primitives = occluded_squares(37);
    // The collector is process-wide and other tests reset it, so a reading
    // proves the record only when no reset lands between its two reads. A
    // few attempts find such a window. Without this frame's record, an
    // attempt passes only if other tests cull 37 primitives within it.
    let recorded = (0..64).any(|_| {
        let before = crate::metrics::collect_metrics();
        let work = render_work_frame(
            &fixture,
            &mut renderer,
            &target,
            &primitives,
            &[],
            VIEWPORT,
            None,
        );
        assert_eq!(work.occlusion_culled, 37, "{work:?}");
        let after = crate::metrics::collect_metrics();
        after.render_occlusion_culled >= before.render_occlusion_culled + 37
            && after.render_tessellated_primitives > before.render_tessellated_primitives
    });
    assert!(recorded, "a frame's counts feed FrameMetrics");
    assert_eq!(errors.get(), 0);
}
