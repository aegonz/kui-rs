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

/// `after`'s prep and effect counts less `before`'s, field by field. The
/// binding counts stay 0: the tests here pin prep and effect work, and
/// `steady_bindings` pins the bindings.
const fn since(after: RenderWorkCounts, before: RenderWorkCounts) -> RenderWorkCounts {
    RenderWorkCounts {
        tessellated_primitives: after.tessellated_primitives - before.tessellated_primitives,
        occlusion_culled: after.occlusion_culled - before.occlusion_culled,
        effect_copies: after.effect_copies - before.effect_copies,
        effect_blur_passes: after.effect_blur_passes - before.effect_blur_passes,
        effect_composites: after.effect_composites - before.effect_composites,
        uniform_writes: 0,
        bind_groups_created: 0,
    }
}

/// A frame's work that is `n` tessellated primitives and nothing else.
fn tessellated(n: u64) -> RenderWorkCounts {
    RenderWorkCounts {
        tessellated_primitives: n,
        ..RenderWorkCounts::default()
    }
}

/// A frame's effect work: its source fills, blur passes and composite
/// draws.
const fn effect_work(work: RenderWorkCounts) -> (u64, u64, u64) {
    (
        work.effect_copies,
        work.effect_blur_passes,
        work.effect_composites,
    )
}

/// Three disjoint pieces of the GPU-12 backdrop's dest rect: x 100-160,
/// 170-230 and 240-300, over y 100-200. They cover 0.15 of the viewport, so
/// the renderer keeps them as three damage scissors.
const THREE_SCISSORS: [Rect; 3] = [
    Rect::from_xywh(100.0, 100.0, 60.0, 100.0),
    Rect::from_xywh(170.0, 100.0, 60.0, 100.0),
    Rect::from_xywh(240.0, 100.0, 60.0, 100.0),
];

/// The left half of the viewport opaque black and the right half opaque
/// white, so one edge runs down x = 200, under a backdrop blur of radius 8
/// over (100, 100, 200, 100).
fn gpu12_backdrop_scene() -> Vec<Primitive> {
    let half = VIEWPORT.width / 2.0;
    vec![
        Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, half, VIEWPORT.height),
            Color::BLACK,
        ),
        Primitive::filled_rect(
            Rect::from_xywh(half, 0.0, half, VIEWPORT.height),
            Color::WHITE,
        ),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(100.0, 100.0, 200.0, 100.0),
            CornerRadii::ZERO,
            8.0,
        )),
    ]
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

/// A frame without damage evaluates each effect once: the blur group and
/// the backdrop blur each fill their source once, run one pair of blur
/// passes and draw one composite.
#[test]
fn a_full_frame_evaluates_each_effect_once() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    let primitives = vec![
        Primitive::blur_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(20.0, 20.0, 100.0, 100.0),
                Color::RED,
            )],
            8.0,
        ),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(200.0, 100.0, 150.0, 100.0),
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
        work,
        RenderWorkCounts {
            tessellated_primitives: 2,
            occlusion_culled: 0,
            effect_copies: 2,
            effect_blur_passes: 4,
            effect_composites: 2,
            ..RenderWorkCounts::default()
        },
        "the blurred rect and the backdrop, each evaluated once"
    );
    assert_eq!(errors.get(), 0);
}

/// A shader-effect group fills its source once and draws one composite
/// through its shader, with no blur pass. A compositing group is a blur
/// job of radius 0, whose blur passes would only copy the source, so it
/// runs none and composites the source itself.
#[test]
fn a_shader_effect_and_a_compositing_group_each_evaluate_once() {
    let Some(fixture) = gpu() else { return };
    let mut registry = ShaderRegistry::new();
    let passthrough = registry.register(
        "passthrough_effect",
        ShaderSource::Wgsl(PASSTHROUGH_EFFECT),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(passthrough).layout);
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
    let groups = [
        (
            "a shader-effect group",
            Primitive::shader_effect_group(
                vec![square(0, 0, Color::RED)],
                passthrough,
                ShaderUniforms::new(layout),
            ),
            (1, 0, 1),
        ),
        (
            "a compositing group",
            Primitive::compositing_group(vec![square(0, 0, Color::RED)]),
            (1, 0, 1),
        ),
    ];

    for (group, primitive, want) in groups {
        let work = render_work_frame(
            &fixture,
            &mut renderer,
            &target,
            std::slice::from_ref(&primitive),
            &[],
            VIEWPORT,
            None,
        );
        assert_eq!(effect_work(work), want, "{group}: {work:?}");
    }
    assert_eq!(errors.get(), 0);
}

/// GPU-12, row A (`framework-audit-2026-09-rendering.md:109-115`): every
/// effect job runs before any damage-aware dispatch. A blur group the
/// damage does not reach still renders its subtree and both blur passes,
/// and its composite, unclipped and so scissored to the whole viewport,
/// still draws once in the damage scissor, where its quad has no pixel.
///
/// The row asserts the defect on purpose: it passes while GPU-12
/// reproduces. A23 fixes it (an effect outside the damage runs no offscreen
/// pass), and the row then fails, saying to flip it to that expectation and
/// clear GPU-12.
#[test]
fn known_defect_gpu12_an_effect_outside_the_damage_runs_offscreen_passes() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    let primitives = vec![
        Primitive::blur_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 100.0, 100.0),
                Color::RED,
            )],
            8.0,
        ),
        Primitive::filled_rect(Rect::from_xywh(300.0, 200.0, 10.0, 10.0), Color::BLUE),
    ];

    let full = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[],
        VIEWPORT,
        None,
    );
    assert_eq!(
        effect_work(full),
        (1, 2, 1),
        "a full frame evaluates the blur group once: {full:?}"
    );
    // The damage covers the small rect only, far from the blur group.
    let damage = [Rect::from_xywh(300.0, 200.0, 10.0, 10.0)];
    let partial = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[],
        VIEWPORT,
        Some(&damage),
    );
    match effect_work(partial) {
        (1, 2, 1) => {}
        (0, 0, _) => panic!(
            "GPU-12 no longer reproduces: an effect outside the damage ran no offscreen pass. \
             Flip this row to its fixed expectation and clear GPU-12 (A23). {partial:?}"
        ),
        _ => panic!(
            "GPU-12 row A reads neither the defect (1 copy, 2 blur passes, 1 composite) nor \
             the fix (no copy, no blur pass): full frame {full:?}, damaged frame {partial:?}"
        ),
    }
    assert_eq!(errors.get(), 0);
}

/// GPU-12, row B (`framework-audit-2026-09-rendering.md:109-115`): a
/// backdrop blur runs its framebuffer copy, its two blur passes and its
/// composite once per damage scissor that meets its batch scissor: its
/// clip, or, as here, the whole viewport when it is unclipped, so a
/// scissor that misses an unclipped backdrop still runs them. Three
/// disjoint scissors over one backdrop copy and blur it three times.
///
/// The row asserts the defect on purpose: it passes while GPU-12
/// reproduces. A23 fixes it (one backdrop touched by several disjoint
/// scissors runs 1 copy and 1 pair of blur passes; its composites stay one
/// per scissor and are not checked here), and the row then fails, saying
/// to flip it to that expectation and clear GPU-12.
#[test]
fn known_defect_gpu12_a_backdrop_is_copied_and_blurred_once_per_scissor() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    let primitives = gpu12_backdrop_scene();

    let full = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[],
        VIEWPORT,
        None,
    );
    assert_eq!(
        effect_work(full),
        (1, 2, 1),
        "a full frame evaluates the backdrop once: {full:?}"
    );
    let partial = render_work_frame(
        &fixture,
        &mut renderer,
        &target,
        &primitives,
        &[],
        VIEWPORT,
        Some(&THREE_SCISSORS),
    );
    match effect_work(partial) {
        (3, 6, 3) => {}
        (1, 2, _) => panic!(
            "GPU-12 no longer reproduces: a backdrop under 3 scissors was copied and blurred \
             once. Flip this row to its fixed expectation and clear GPU-12 (A23). {partial:?}"
        ),
        _ => panic!(
            "GPU-12 row B reads neither the defect (3 copies, 6 blur passes, 3 composites) \
             nor the fix (1 copy, 2 blur passes): full frame {full:?}, damaged frame \
             {partial:?}"
        ),
    }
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

/// A frame's effect work reaches the process-wide collector that
/// `FrameMetrics` is read from, each count in its own field.
#[test]
#[cfg(feature = "metrics")]
fn a_frame_s_effect_work_reaches_the_frame_collector() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let target = target(&fixture);
    // Twenty blurred strips, each across all three damage scissors, so each
    // composite draws once per scissor and the frame's three counts differ:
    // 20 source fills, 40 blur passes and 60 composite draws.
    let primitives: Vec<Primitive> = (0..20)
        .map(|i| {
            let strip = Rect::from_xywh(100.0, 100.0 + 5.0 * i as f32, 200.0, 4.0);
            Primitive::blur_group(vec![Primitive::filled_rect(strip, Color::RED)], 2.0)
        })
        .collect();
    // As in `a_frame_s_prep_counts_reach_the_frame_collector`, a few
    // attempts find a window with no reset from another test. Without this
    // frame's record, an attempt passes only if other tests do at least as
    // much effect work within it.
    let recorded = (0..64).any(|_| {
        let before = crate::metrics::collect_metrics();
        let work = render_work_frame(
            &fixture,
            &mut renderer,
            &target,
            &primitives,
            &[],
            VIEWPORT,
            Some(&THREE_SCISSORS),
        );
        assert_eq!(effect_work(work), (20, 40, 60), "{work:?}");
        let after = crate::metrics::collect_metrics();
        after.render_effect_copies >= before.render_effect_copies + 20
            && after.render_effect_blur_passes >= before.render_effect_blur_passes + 40
            && after.render_effect_composites >= before.render_effect_composites + 60
    });
    assert!(recorded, "a frame's effect work feeds FrameMetrics");
    assert_eq!(errors.get(), 0);
}
