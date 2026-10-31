//! A warm frame binds its per-frame uniforms through bind groups that
//! earlier frames made, and makes none of its own.
//!
//! The frame arena is a ring of `RING_SIZE` (4) arenas, and the uniform ring
//! makes a bind group the first time a slot of a layout lands in an arena's
//! block. So frames 1-4 of a workload make its groups, one arena each, and
//! from frame 5 on every arena is warm. Each test reads frame 6, a margin
//! past the first repeat. It reads its own renderer's ring and arena, so
//! tests drawing in parallel do not see each other's work.
//!
//! Shader paint stages its engine uniform when its primitive is
//! tessellated and patches the primitive's depth into it before the flush.
//! The last tests pin the uniform groups a shader-paint job binds and the
//! depth its quad is drawn at.

use super::boundary_blocks::gpu;
use super::*;
use crate::layout::{CornerRadii, Rect};
use crate::render::{
    BackdropBlurPrimitive, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms,
};
use crate::style::Color;

/// The frames each test renders: the four that warm the arena ring, the
/// first repeat, and the frame the test reads.
const FRAMES: usize = 6;

/// The middle of the [`DRIFT_VIEWPORT`] target, where each workload draws.
const MIDDLE: (u32, u32) = (100, 50);

/// A 40 px square of `color` around [`MIDDLE`].
fn middle_square(color: Color) -> Primitive {
    Primitive::filled_rect(Rect::from_xywh(80.0, 30.0, 40.0, 40.0), color)
}

/// What the frames of one workload did with their per-frame uniforms.
struct SteadyFrames {
    /// Bind groups the uniform ring and the frame arena made, per frame.
    bind_groups: [u64; FRAMES],
    /// Uniform writes the uniform ring and the frame arena made, per frame.
    writes: [u64; FRAMES],
    /// The last frame's effect source fills, blur passes and composite
    /// draws.
    last_effect_work: (u64, u64, u64),
    first_pixels: Vec<u8>,
    last_pixels: Vec<u8>,
}

/// Renders `primitives` for [`FRAMES`] frames on `renderer`, each into a
/// fresh [`DRIFT_VIEWPORT`] target at scale 1 with no damage, and reads
/// after each frame what the uniform ring and the frame arena made in it. A
/// uniform bound outside the ring gets a write and a bind group of its own
/// from the arena on every frame, so it is counted too.
fn render_steady_frames(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
) -> SteadyFrames {
    let _ = renderer.uniform_ring.take_frame_counts();
    let _ = renderer.frame_arena_pool.take_frame_counts();
    let mut bind_groups = [0; FRAMES];
    let mut writes = [0; FRAMES];
    let mut last_effect_work = (0, 0, 0);
    let mut first_pixels = Vec::new();
    let mut last_pixels = Vec::new();
    for frame in 0..FRAMES {
        let before = renderer.render_work();
        last_pixels = render_drift_frame(fixture, renderer, primitives, &[]);
        let after = renderer.render_work();
        if frame == 0 {
            first_pixels.clone_from(&last_pixels);
        }
        let (ring_writes, ring_groups) = renderer.uniform_ring.take_frame_counts();
        let (arena_writes, arena_groups) = renderer.frame_arena_pool.take_frame_counts();
        bind_groups[frame] = ring_groups + arena_groups;
        writes[frame] = ring_writes + arena_writes;
        last_effect_work = (
            after.effect_copies - before.effect_copies,
            after.effect_blur_passes - before.effect_blur_passes,
            after.effect_composites - before.effect_composites,
        );
    }
    SteadyFrames {
        bind_groups,
        writes,
        last_effect_work,
        first_pixels,
        last_pixels,
    }
}

/// Asserts what [`render_steady_frames`] read for a workload whose frames
/// bind `layouts` uniform layouts, do `effect_work`, and paint each of
/// `spots`:
/// - each cold arena makes one bind group per layout, and once the four are
///   warm a frame makes none;
/// - each frame writes all its uniforms in one write;
/// - the last frame does the workload's effect work and draws what the cold
///   first frame drew, with the workload's paint at each spot, so the two
///   frames are not equally blank.
fn assert_warm_frames_create_no_bind_group(
    steady: &SteadyFrames,
    layouts: u64,
    effect_work: (u64, u64, u64),
    spots: &[((u32, u32), Paint)],
) {
    assert_eq!(
        steady.bind_groups,
        [layouts, layouts, layouts, layouts, 0, 0],
        "bind groups made per frame"
    );
    assert_eq!(steady.writes, [1; FRAMES], "uniform writes per frame");
    assert_eq!(
        steady.last_effect_work, effect_work,
        "the last frame's effect copies, blur passes and composites"
    );
    for &((x, y), paint) in spots {
        assert_eq!(
            paint_at(&steady.last_pixels, DRIFT_VIEWPORT.0, x, y),
            paint,
            "the last frame at ({x}, {y})"
        );
    }
    let differing = steady
        .first_pixels
        .chunks_exact(4)
        .zip(steady.last_pixels.chunks_exact(4))
        .filter(|(first, last)| first != last)
        .count();
    assert_eq!(differing, 0, "pixels of the last frame unlike the first's");
}

/// A blur job binds 5 uniforms: its inner pass's `Uniforms` and
/// `LineAAUniforms`, and the `BlurUniforms` of its two blur passes and its
/// composite.
#[test]
fn a_warm_blur_job_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let primitives = [Primitive::blur_group(vec![middle_square(Color::RED)], 4.0)];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 3, (1, 2, 1), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// A backdrop blur binds 3 `BlurUniforms`: its two blur passes and its
/// composite. It sits across an edge between red and blue, which it blurs
/// to a mix of the two; the edge below it stays sharp.
#[test]
fn a_warm_backdrop_blur_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let primitives = [
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(100.0, 0.0, 100.0, 100.0), Color::BLUE),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(60.0, 20.0, 80.0, 60.0),
            CornerRadii::ZERO,
            8.0,
        )),
    ];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(
        &steady,
        1,
        (1, 2, 1),
        &[
            ((99, 50), Paint::Neither),
            ((100, 50), Paint::Neither),
            ((99, 90), Paint::Red),
            ((100, 90), Paint::Blue),
        ],
    );
    assert_eq!(errors.get(), 0);
}

/// A static graphic of a 40 px square filled with `fill`, drawn with its
/// top-left corner at (`x`, 30).
fn static_graphic_square(fill: &str, x: f32) -> Primitive {
    let svg = format!(
        r#"<svg width="40" height="40" viewBox="0 0 40 40">
            <path d="M0 0H40V40H0Z" fill="{fill}"/>
        </svg>"#
    );
    let document = Arc::new(
        crate::graphic::GraphicDocument::from_svg(&svg, crate::graphic::GraphicIntent::Logo)
            .expect("a filled square parses"),
    );
    Primitive::StaticGraphic(StaticGraphicPrimitive::new(
        document,
        Rect::from_xywh(x, 30.0, 40.0, 40.0),
    ))
}

/// A static graphic binds one `StaticGraphicUniforms`. Its texture bind
/// group is made once, with the texture its first frame resolves.
#[test]
fn a_warm_static_graphic_composite_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let primitives = [static_graphic_square("#f00", 80.0)];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 1, (0, 0, 0), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// Two static graphics in one frame share one bind group and each binds
/// its own `StaticGraphicUniforms` through it, the second at a nonzero
/// offset. A red square sits left of the middle and a blue one right of it,
/// so a composite that read the other's uniforms would draw its square in
/// the other's place.
#[test]
fn warm_static_graphics_each_bind_their_own_uniforms() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let primitives = [
        static_graphic_square("#f00", 20.0),
        static_graphic_square("#00f", 140.0),
    ];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(
        &steady,
        1,
        (0, 0, 0),
        &[
            ((40, 50), Paint::Red),
            (MIDDLE, Paint::Neither),
            ((160, 50), Paint::Blue),
        ],
    );
    assert_eq!(errors.get(), 0);
}

/// A shader effect binds 4 uniforms: its inner pass's `Uniforms` and
/// `LineAAUniforms`, and its composite's engine uniforms and the shader's
/// own (16 bytes for a schema with no field).
#[test]
fn a_warm_shader_effect_creates_no_bind_group() {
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
    let primitives = [Primitive::shader_effect_group(
        vec![middle_square(Color::RED)],
        passthrough,
        ShaderUniforms::new(layout),
    )];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 4, (1, 0, 1), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// A renderer with the `solid_color` paint shader registered, which paints
/// its `color` uniform (16 bytes of user uniforms), and a maker of its
/// primitives: a 40 px square of `color` with its top-left corner at
/// (`x`, 30).
fn paint_shader_renderer(
    fixture: &test_gpu_fixture::TestGpuFixture,
) -> (
    UnifiedRenderer,
    crate::graphics::GpuErrorCount,
    impl Fn([f32; 4], f32) -> Primitive,
) {
    let (registry, shader) = registry_with_a_paint_shader();
    let layout = Arc::clone(&registry.lookup(shader).layout);
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &registry,
        errors.clone(),
    );
    let square = move |color: [f32; 4], x: f32| {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        uniforms.set_vec4("color", color);
        Primitive::shader(Rect::from_xywh(x, 30.0, 40.0, 40.0), shader, uniforms)
    };
    (renderer, errors, square)
}

const RED: [f32; 4] = [1.0, 0.0, 0.0, 1.0];
const BLUE: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// A shader-paint job binds two uniform groups, its engine uniforms and the
/// shader's own, and makes no group it does not bind: the depth patch
/// rewrites the staged engine uniform instead of making a third. So a cold
/// frame of two jobs makes one group per layout, which both jobs bind at
/// their own offsets: the red square lands left of the middle and the blue
/// one right of it. Only uniforms take the frame arena, and each job stages
/// two, so the frame's uniforms fit four aligned slots.
#[test]
fn shader_paint_binds_two_uniform_groups() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [square(RED, 20.0), square(BLUE, 140.0)];
    let _ = renderer.uniform_ring.take_frame_counts();
    let _ = renderer.frame_arena_pool.take_frame_counts();

    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);

    let (_, ring_groups) = renderer.uniform_ring.take_frame_counts();
    let (_, arena_groups) = renderer.frame_arena_pool.take_frame_counts();
    assert_eq!(
        renderer.shader_paint_uniform_binds.get(),
        4,
        "uniform groups bound by two shader-paint jobs"
    );
    assert_eq!(
        ring_groups + arena_groups,
        2,
        "bind groups made by a cold frame of two shader-paint jobs"
    );
    let alignment = renderer.frame_arena_pool.uniform_alignment();
    assert!(
        renderer.frame_arena_pool.current_cursor() <= 4 * alignment,
        "two shader-paint jobs staged more than four uniforms"
    );
    let width = DRIFT_VIEWPORT.0;
    assert_eq!(paint_at(&pixels, width, 40, 50), Paint::Red);
    assert_eq!(paint_at(&pixels, width, MIDDLE.0, MIDDLE.1), Paint::Neither);
    assert_eq!(paint_at(&pixels, width, 160, 50), Paint::Blue);
    assert_eq!(errors.get(), 0);
}

/// Shader paint binds 2 uniforms: its engine uniforms, depth patched in
/// place, and the shader's own (16 bytes for a `vec4` color).
#[test]
fn a_warm_shader_paint_frame_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [square(RED, 80.0)];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 2, (0, 0, 0), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// A shader-paint quad is drawn at the depth `batch_sort` gave its
/// primitive, which reaches the GPU only through the depth patch: the
/// engine uniform is staged at depth 0 when the primitive is tessellated.
/// The paint pipeline tests `GreaterEqual` and writes no depth. So the red
/// square painted after the opaque blue rect on the left shows only at its
/// patched depth; at depth 0 the depth the rect wrote rejects it. The red
/// square under the opaque blue rect on the right stays hidden.
///
/// A frame's first primitive is drawn at depth 0, where a quad at depth 0
/// passes too, so a strip along the bottom comes first and the left rect
/// is drawn above depth 0.
#[test]
fn the_patched_depth_reaches_the_gpu() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [
        Primitive::filled_rect(Rect::from_xywh(0.0, 90.0, 200.0, 10.0), Color::BLUE),
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 100.0, 80.0), Color::BLUE),
        square(RED, 30.0),
        square(RED, 130.0),
        Primitive::filled_rect(Rect::from_xywh(100.0, 0.0, 100.0, 80.0), Color::BLUE),
    ];

    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);

    let width = DRIFT_VIEWPORT.0;
    assert_eq!(
        paint_at(&pixels, width, 50, 50),
        Paint::Red,
        "the shader painted over the opaque rect"
    );
    assert_eq!(paint_at(&pixels, width, 10, 50), Paint::Blue);
    assert_eq!(
        paint_at(&pixels, width, 150, 50),
        Paint::Blue,
        "the shader under the opaque rect"
    );
    assert_eq!(errors.get(), 0);
}

/// Shader paint stages its uniforms when its primitive is tessellated,
/// before the frame knows whether it has a pass to draw in. A frame that
/// returns before its passes, on either of the two returns, still writes
/// what it staged, so the next frame, which stages into another arena,
/// starts with nothing staged.
#[test]
fn a_shader_paint_frame_without_a_pass_writes_what_it_staged() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [square(RED, 80.0)];
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(&fixture, width, height);
    let surface = Size::new(width as f32, height as f32);
    let _ = renderer.uniform_ring.take_frame_counts();

    // A shader under a clip right of the surface is tessellated, and its
    // batch is culled: the frame has nothing to draw.
    let clipped_off = [Primitive::clipped_group(
        vec![square(RED, 80.0)],
        Rect::from_xywh(300.0, 0.0, 50.0, 50.0),
    )];
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &clipped_off,
        &[],
        surface,
    );
    assert!(renderer.scratch_batches.is_empty(), "nothing to draw");
    assert_eq!(
        renderer.uniform_ring.take_frame_counts().0,
        1,
        "uniform writes of the frame with nothing to draw"
    );

    // An unclipped shader batches whatever the viewport, and a viewport
    // without pixels has no scissor.
    render_scissor_test_frame(
        &fixture,
        &mut renderer,
        &texture,
        &view,
        &primitives,
        &[],
        Size::new(0.0, 0.0),
    );
    assert!(!renderer.scratch_batches.is_empty(), "the shader batched");
    assert_eq!(
        renderer.uniform_ring.take_frame_counts().0,
        1,
        "uniform writes of the frame without a scissor"
    );

    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);
    assert_eq!(
        renderer.uniform_ring.take_frame_counts().0,
        1,
        "uniform writes of the next frame"
    );
    assert_eq!(paint_at(&pixels, width, MIDDLE.0, MIDDLE.1), Paint::Red);
    assert_eq!(errors.get(), 0);
}
