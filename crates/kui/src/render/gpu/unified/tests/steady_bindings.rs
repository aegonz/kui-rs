//! A warm frame binds its per-frame uniforms through bind groups that
//! earlier frames made, and makes none of its own.
//!
//! The frame arena is a ring of `RING_SIZE` (4) arenas, and the uniform ring
//! makes a bind group the first time a slot of a layout lands in an arena's
//! block. So frames 1-4 of a workload make its groups, one arena each, and
//! from frame 5 on every arena is warm. Each warm-frame test reads frame 6,
//! a margin past the first repeat. It reads its own renderer's running count
//! of the bind groups it made and the uniforms it wrote
//! ([`UnifiedRenderer::render_work`]), so tests drawing in parallel do not
//! see each other's work.
//!
//! Shader paint stages its engine uniform when its primitive is
//! tessellated and patches the primitive's depth into it before the flush.
//! Later tests pin the uniform groups a shader-paint job binds and the
//! depth its quad is drawn at.
//!
//! The uniforms of repaint boundaries and raster composites stay off the
//! ring. They make a bind group and a write each time they are used, and
//! the last tests pin that every frame counts them.

use std::time::Duration;

use super::super::render_passes::uniform_binds;
use super::boundary_blocks::gpu;
use super::*;
use crate::graphics::GpuErrorCount;
use crate::layout::{CornerRadii, Point, Rect, Transform2D};
use crate::render::primitives::{PathCommand, PathPrimitive, RectPrimitive};
use crate::render::{
    BackdropBlurPrimitive, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms,
};
use crate::style::{Color, Stroke};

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
    /// Bind groups the renderer made, per frame.
    bind_groups: [u64; FRAMES],
    /// Uniform writes the renderer made, per frame.
    writes: [u64; FRAMES],
    /// The last frame's effect source fills, blur passes and composite
    /// draws.
    last_effect_work: (u64, u64, u64),
    first_pixels: Vec<u8>,
    last_pixels: Vec<u8>,
}

/// Renders `primitives` for [`FRAMES`] frames on `renderer`, each into a
/// fresh [`DRIFT_VIEWPORT`] target at scale 1 with no damage, and reads
/// after each frame the bind groups the renderer made in it and the
/// uniforms it wrote. A uniform bound outside the ring gets a write and a
/// bind group of its own from the frame arena on every frame, so it is
/// counted too.
fn render_steady_frames(
    fixture: &test_gpu_fixture::TestGpuFixture,
    renderer: &mut UnifiedRenderer,
    primitives: &[Primitive],
) -> SteadyFrames {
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
        bind_groups[frame] = after.bind_groups_created - before.bind_groups_created;
        writes[frame] = after.uniform_writes - before.uniform_writes;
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
/// bind `layouts` uniform layouts, sample `textures` textures that need a
/// bind group of their own, do `effect_work`, and paint each of `spots`:
/// - each cold arena makes one bind group per layout, and once the four are
///   warm a frame makes none;
/// - the first frame also makes the group of each texture it samples, which
///   later frames reuse;
/// - each frame writes all its staged uniforms in one write, and the
///   renderer's first frame also writes its viewport and line-AA uniforms,
///   which later frames of the same viewport leave as they are;
/// - the last frame does the workload's effect work and draws what the cold
///   first frame drew, with the workload's paint at each spot, so the two
///   frames are not equally blank.
fn assert_warm_frames_create_no_bind_group(
    steady: &SteadyFrames,
    layouts: u64,
    textures: u64,
    effect_work: (u64, u64, u64),
    spots: &[((u32, u32), Paint)],
) {
    assert_eq!(
        steady.bind_groups,
        [layouts + textures, layouts, layouts, layouts, 0, 0],
        "bind groups made per frame"
    );
    assert_eq!(
        steady.writes,
        [3, 1, 1, 1, 1, 1],
        "uniform writes per frame"
    );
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

/// A renderer and the frame it draws on every frame of a workload.
type Workload = (UnifiedRenderer, GpuErrorCount, Vec<Primitive>);

/// Makes a workload's renderer and frame on the fixture's device.
type MakeWorkload = fn(&test_gpu_fixture::TestGpuFixture) -> Workload;

/// A red square at the middle and a blue one in the corner: geometry only,
/// bound through the renderer's own uniforms.
fn plain_rects(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let (renderer, errors) = renderer_with_error_counter(fixture);
    let primitives = vec![
        middle_square(Color::RED),
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 20.0, 20.0), Color::BLUE),
    ];
    (renderer, errors, primitives)
}

/// A red square at the middle in a blur group of radius 4.
fn blur_job(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let (renderer, errors) = renderer_with_error_counter(fixture);
    let primitives = vec![Primitive::blur_group(vec![middle_square(Color::RED)], 4.0)];
    (renderer, errors, primitives)
}

/// The left half red and the right half blue, and a backdrop blur of
/// radius 8 across the edge between them, over (60, 20, 80, 60).
fn backdrop_blur(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let (renderer, errors) = renderer_with_error_counter(fixture);
    let primitives = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(100.0, 0.0, 100.0, 100.0), Color::BLUE),
        Primitive::BackdropBlur(BackdropBlurPrimitive::new(
            Rect::from_xywh(60.0, 20.0, 80.0, 60.0),
            CornerRadii::ZERO,
            8.0,
        )),
    ];
    (renderer, errors, primitives)
}

/// A red static-graphic square at the middle.
fn static_graphic(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let (renderer, errors) = renderer_with_error_counter(fixture);
    (renderer, errors, vec![static_graphic_square("#f00", 80.0)])
}

/// A red square at the middle in a shader-effect group whose effect passes
/// its source through.
fn shader_effect(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let mut registry = ShaderRegistry::new();
    let passthrough = registry.register(
        "passthrough_effect",
        ShaderSource::Wgsl(PASSTHROUGH_EFFECT),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(passthrough).layout);
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &registry,
        errors.clone(),
    );
    let primitives = vec![Primitive::shader_effect_group(
        vec![middle_square(Color::RED)],
        passthrough,
        ShaderUniforms::new(layout),
    )];
    (renderer, errors, primitives)
}

/// A red shader-paint square at the middle.
fn shader_paint(fixture: &test_gpu_fixture::TestGpuFixture) -> Workload {
    let (renderer, errors, square) = paint_shader_renderer(fixture);
    (renderer, errors, vec![square(RED, 80.0)])
}

/// A blur job binds 5 uniforms: its inner pass's `Uniforms` and
/// `LineAAUniforms`, and the `BlurUniforms` of its two blur passes and its
/// composite. Its blur passes sample its two scratch textures.
#[test]
fn a_warm_blur_job_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, primitives) = blur_job(&fixture);

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 3, 2, (1, 2, 1), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// A backdrop blur binds 3 `BlurUniforms`: its two blur passes and its
/// composite, which sample its two scratch textures. It sits across an edge
/// between red and blue, which it blurs to a mix of the two; the edge below
/// it stays sharp.
#[test]
fn a_warm_backdrop_blur_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, primitives) = backdrop_blur(&fixture);

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(
        &steady,
        1,
        2,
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
    let (mut renderer, errors, primitives) = static_graphic(&fixture);

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 1, 1, (0, 0, 0), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// Two static graphics in one frame share one bind group and each binds
/// its own `StaticGraphicUniforms` through it, the second at a nonzero
/// offset. A red square sits left of the middle and a blue one right of it,
/// so a composite that read the other's uniforms would draw its square in
/// the other's place. Each resolves its own texture.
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
        2,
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
/// own (16 bytes for a schema with no field). Its composite samples its
/// scratch texture.
#[test]
fn a_warm_shader_effect_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, primitives) = shader_effect(&fixture);

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 4, 1, (1, 0, 1), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// An effect-flavour shader that scales its scratch texture by its `tint`
/// uniform.
const TINT_EFFECT: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(src_texture, src_sampler, in.uv) * user.tint;
}
";

/// Each shader effect reads its own uniforms through the shader's uniform
/// group, at its own slot's offset, on a cold frame and on a warm one. Two
/// white squares in a tint effect each, one tinted red left of the middle
/// and one tinted blue right of it: an effect bound at another slot's
/// offset would draw its square in the colour of whatever that slot holds.
#[test]
fn each_shader_effect_reads_its_own_uniforms() {
    let Some(fixture) = gpu() else { return };
    let mut registry = ShaderRegistry::new();
    let tint = registry.register(
        "tint_effect",
        ShaderSource::Wgsl(TINT_EFFECT),
        ShaderSchema::effect().with(crate::render::UniformField::new(
            "tint",
            crate::render::UniformKind::Vec4,
        )),
    );
    let layout = Arc::clone(&registry.lookup(tint).layout);
    let errors = crate::graphics::install_gpu_error_handlers(&fixture.device);
    let mut renderer = UnifiedRenderer::new(
        Arc::clone(&fixture.device),
        Arc::clone(&fixture.queue),
        TextureFormat::Rgba8UnormSrgb,
        Arc::new(Mutex::new(TextSystem::new())),
        &registry,
        errors.clone(),
    );
    let tinted_square = |color: [f32; 4], x: f32| {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        uniforms.set_vec4("tint", color);
        let white = Primitive::filled_rect(Rect::from_xywh(x, 30.0, 40.0, 40.0), Color::WHITE);
        Primitive::shader_effect_group(vec![white], tint, uniforms)
    };
    let primitives = [tinted_square(RED, 20.0), tinted_square(BLUE, 140.0)];

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);

    let width = DRIFT_VIEWPORT.0;
    for (frame, pixels) in [(1, &steady.first_pixels), (FRAMES, &steady.last_pixels)] {
        assert_eq!(paint_at(pixels, width, 40, 50), Paint::Red, "frame {frame}");
        assert_eq!(
            paint_at(pixels, width, MIDDLE.0, MIDDLE.1),
            Paint::Neither,
            "frame {frame}"
        );
        assert_eq!(
            paint_at(pixels, width, 160, 50),
            Paint::Blue,
            "frame {frame}"
        );
    }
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
/// frame of two jobs, the frame's only draws, encodes four uniform binds
/// and makes one group per layout, which both jobs bind at their own
/// offsets: the red square lands left of the middle and the blue one right
/// of it. Only uniforms take the frame arena, and each job stages two, so
/// the frame's uniforms fit four aligned slots.
#[test]
fn shader_paint_binds_two_uniform_groups() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [square(RED, 20.0), square(BLUE, 140.0)];

    let before = renderer.render_work();
    let binds_before = uniform_binds();
    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);

    assert_eq!(
        uniform_binds() - binds_before,
        4,
        "uniform groups bound by two shader-paint jobs"
    );
    assert_eq!(
        renderer.render_work().bind_groups_created - before.bind_groups_created,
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

/// A sharp rect, a rounded rect and a stroked path, red bands centred on
/// rows 20, 50 and 80, each `alpha` opaque. They draw through three geometry
/// pipelines that share one `Uniforms` group. The path slopes a little,
/// because a level two-point path draws nothing in the main pass.
fn three_geometry_pipelines(alpha: u8) -> Vec<Primitive> {
    let red = Color::RED.with_alpha(alpha);
    vec![
        Primitive::filled_rect(Rect::from_xywh(20.0, 10.0, 60.0, 20.0), red),
        Primitive::Rect(
            RectPrimitive::new(Rect::from_xywh(20.0, 40.0, 60.0, 20.0))
                .fill(red)
                .corner_radii(CornerRadii::all(6.0)),
        ),
        Primitive::Path(
            PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(20.0, 76.0)),
                PathCommand::LineTo(Point::new(80.0, 84.0)),
            ])
            .stroke(Stroke::new(red, 10.0)),
        ),
    ]
}

/// Asserts that `pixels` show the three red bands of
/// [`three_geometry_pipelines`].
fn assert_three_bands(pixels: &[u8], frame: &str) {
    for (shape, y) in [("sharp rect", 20), ("rounded rect", 50), ("path", 80)] {
        assert_eq!(
            paint_at(pixels, DRIFT_VIEWPORT.0, 50, y),
            Paint::Red,
            "{frame}: the {shape}"
        );
    }
}

/// Geometry pipelines that share a uniform group bind it once per pass, not
/// once per pipeline switch, and a pass binds it again after anything else
/// took slot 0. Three frames, each of its own uniform binds:
/// - the main pass of three geometry pipelines binds the renderer's
///   `Uniforms` once;
/// - in a blur group the three draw in the group's inner pass, which binds
///   the group's `Uniforms` slot once; the two blur passes and the
///   composite bind one each;
/// - a translucent rect, a blur group of the three and a translucent path,
///   in that order: the main pass binds the rect's `Uniforms`, the
///   composite's, and the `Uniforms` again for the path, and the inner pass
///   and the blur passes bind as before.
#[test]
fn pipelines_sharing_a_uniform_group_bind_it_once_per_pass() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    let mut frame_binds = |primitives: &[Primitive]| {
        let before = uniform_binds();
        let pixels = render_drift_frame(&fixture, &mut renderer, primitives, &[]);
        (uniform_binds() - before, pixels)
    };

    let (binds, pixels) = frame_binds(&three_geometry_pipelines(255));
    assert_eq!(
        binds, 1,
        "uniform binds of a frame of three geometry pipelines"
    );
    assert_three_bands(&pixels, "the plain frame");

    let blurred = Primitive::blur_group(three_geometry_pipelines(255), 1.0);
    let (binds, pixels) = frame_binds(std::slice::from_ref(&blurred));
    assert_eq!(binds, 4, "uniform binds of a frame of one blur group");
    assert_three_bands(&pixels, "the blurred frame");

    let translucent = Color::RED.with_alpha(230);
    let around = [
        Primitive::filled_rect(Rect::from_xywh(110.0, 10.0, 60.0, 20.0), translucent),
        Primitive::blur_group(three_geometry_pipelines(255), 1.0),
        Primitive::Path(
            PathPrimitive::new(vec![
                PathCommand::MoveTo(Point::new(110.0, 76.0)),
                PathCommand::LineTo(Point::new(170.0, 84.0)),
            ])
            .stroke(Stroke::new(translucent, 10.0)),
        ),
    ];
    let (binds, pixels) = frame_binds(&around);
    assert_eq!(binds, 6, "uniform binds of geometry around a blur group");
    assert_three_bands(&pixels, "the blur group between geometry");
    assert_eq!(paint_at(&pixels, DRIFT_VIEWPORT.0, 140, 20), Paint::Red);
    assert_eq!(paint_at(&pixels, DRIFT_VIEWPORT.0, 140, 80), Paint::Red);
    assert_eq!(errors.get(), 0);
}

/// Shader paint binds 2 uniforms: its engine uniforms, depth patched in
/// place, and the shader's own (16 bytes for a `vec4` color). It samples no
/// texture.
#[test]
fn a_warm_shader_paint_frame_creates_no_bind_group() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, primitives) = shader_paint(&fixture);

    let steady = render_steady_frames(&fixture, &mut renderer, &primitives);
    assert_warm_frames_create_no_bind_group(&steady, 2, 0, (0, 0, 0), &[(MIDDLE, Paint::Red)]);
    assert_eq!(errors.get(), 0);
}

/// A shader-paint quad is drawn at the depth `batch_sort` gave its
/// primitive, which reaches the GPU only through the depth patch: the
/// engine uniform is staged at depth 0 when the primitive is tessellated.
/// The paint pipeline tests `GreaterEqual` and writes no depth. Three
/// opaque blue columns are drawn left to right, each with a red square in
/// it. The left and middle squares are painted after their own column, so
/// each shows only at its own patched depth: at depth 0, or at the depth of
/// a square painted before its column, the depth the column wrote rejects
/// it. The right square is painted before its column, which hides it.
///
/// A frame's first primitive is drawn at depth 0, where a quad at depth 0
/// passes too, so a strip along the bottom comes first and the columns are
/// drawn above depth 0.
#[test]
fn the_patched_depth_reaches_the_gpu() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let column = |x: f32| Primitive::filled_rect(Rect::from_xywh(x, 0.0, 67.0, 80.0), Color::BLUE);
    let primitives = [
        Primitive::filled_rect(Rect::from_xywh(0.0, 90.0, 200.0, 10.0), Color::BLUE),
        column(0.0),
        square(RED, 13.0),
        column(67.0),
        square(RED, 80.0),
        square(RED, 147.0),
        column(133.0),
    ];

    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);

    let width = DRIFT_VIEWPORT.0;
    assert_eq!(paint_at(&pixels, width, 5, 50), Paint::Blue);
    assert_eq!(
        paint_at(&pixels, width, 33, 50),
        Paint::Red,
        "the shader painted over the left column"
    );
    assert_eq!(
        paint_at(&pixels, width, MIDDLE.0, MIDDLE.1),
        Paint::Red,
        "the shader painted over the middle column"
    );
    assert_eq!(
        paint_at(&pixels, width, 167, 50),
        Paint::Blue,
        "the shader under the right column"
    );
    assert_eq!(errors.get(), 0);
}

/// Shader paint stages its uniforms when its primitive is tessellated,
/// before the frame knows whether it has a pass to draw in. A frame that
/// returns before its passes, on either of the two returns, has no pass to
/// read them, so it writes none of them. It drops them instead, and the
/// next frame, which stages into another arena, starts with nothing staged
/// and draws the shader.
///
/// Each frame also writes the viewport uniform when the viewport changed
/// since the frame before (the first frame's, the 0 x 0 one's, and the one
/// back at the surface's size). Neither return writes the line-AA uniform,
/// so the frame after them is the first to.
#[test]
fn a_shader_paint_frame_without_a_pass_writes_nothing_it_staged() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors, square) = paint_shader_renderer(&fixture);
    let primitives = [square(RED, 80.0)];
    let (width, height) = DRIFT_VIEWPORT;
    let (texture, view) = scissor_test_target(&fixture, width, height);
    let surface = Size::new(width as f32, height as f32);
    let mut writes = renderer.render_work().uniform_writes;
    let mut frame_writes = |renderer: &UnifiedRenderer| {
        let before = std::mem::replace(&mut writes, renderer.render_work().uniform_writes);
        writes - before
    };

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
        frame_writes(&renderer),
        1,
        "uniform writes of the frame with nothing to draw: the viewport"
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
        frame_writes(&renderer),
        1,
        "uniform writes of the frame without a scissor: the viewport"
    );

    let pixels = render_drift_frame(&fixture, &mut renderer, &primitives, &[]);
    assert_eq!(
        frame_writes(&renderer),
        3,
        "uniform writes of the next frame: its staged run, the viewport and the line-AA uniform"
    );
    assert_eq!(paint_at(&pixels, width, MIDDLE.0, MIDDLE.1), Paint::Red);
    assert_eq!(errors.get(), 0);
}

/// A steady frame binds every per-frame uniform through a bind group an
/// earlier frame made and writes them all in at most one write, for each
/// workload whose uniforms are all on the uniform ring. Each row draws on a
/// renderer of its own and reads frame 6, once all four arenas are warm.
/// It also reads the cold first frame's bind groups and uniform writes,
/// which show that the counts see the row's bindings: the uniform groups
/// of each layout and the texture groups, and the run of staged uniforms
/// beside the viewport and line-AA uniforms a renderer's first frame writes.
#[test]
fn a_steady_frame_creates_no_bind_group_and_writes_uniforms_at_most_once() {
    let Some(fixture) = gpu() else { return };
    let rows: [(&str, MakeWorkload, (u64, u64)); 6] = [
        ("plain rects", plain_rects, (0, 2)),
        ("a blur group", blur_job, (5, 3)),
        ("a backdrop blur", backdrop_blur, (3, 3)),
        ("a shader paint", shader_paint, (2, 3)),
        ("a shader effect", shader_effect, (5, 3)),
        ("a static graphic", static_graphic, (2, 3)),
    ];
    for (name, workload, cold) in rows {
        let (mut renderer, errors, primitives) = workload(&fixture);

        let steady = render_steady_frames(&fixture, &mut renderer, &primitives);

        assert_eq!(
            (steady.bind_groups[0], steady.writes[0]),
            cold,
            "{name}: the first frame's bind groups and uniform writes"
        );
        let last = FRAMES - 1;
        assert_eq!(
            steady.bind_groups[last], 0,
            "{name}: bind groups made by frame {FRAMES}"
        );
        assert!(
            steady.writes[last] <= 1,
            "{name}: frame {FRAMES} made {} uniform writes",
            steady.writes[last]
        );
        assert_eq!(errors.get(), 0, "{name}");
    }
}

/// The uniforms that stay off the ring are written, and bound through a
/// bind group of their own, on every frame that uses them, and the frame
/// counts them. A boundary replayed away from where it was captured binds
/// an origin override: a `Uniforms` and a `LineAAUniforms` group. Its third
/// hit in a row promotes it, so that frame also captures its snapshot,
/// whose pass binds a `Uniforms` and a `LineAAUniforms` group of its own,
/// and makes the snapshot's texture group. From then on the boundary
/// composites its snapshot through a `StaticGraphicUniforms` group.
#[test]
fn uniforms_off_the_ring_are_counted_every_frame() {
    let Some(fixture) = gpu() else { return };
    let (mut renderer, errors) = renderer_with_error_counter(&fixture);
    renderer.set_population_budget(Duration::MAX);
    let id = crate::interaction::ElementId::next_unique();
    let (primitives, slice) = drifting_rects_boundary(id, 1, None);
    render_drift_frame(
        &fixture,
        &mut renderer,
        &primitives,
        std::slice::from_ref(&slice),
    );
    let slice = drifted(slice, Transform2D::translate(DRIFT_X, 0.0));

    let mut counts = [(0, 0); 5];
    for count in &mut counts {
        let before = renderer.render_work();
        let rgba = render_drift_frame(
            &fixture,
            &mut renderer,
            &primitives,
            std::slice::from_ref(&slice),
        );
        let after = renderer.render_work();
        *count = (
            after.bind_groups_created - before.bind_groups_created,
            after.uniform_writes - before.uniform_writes,
        );
        assert_eq!(drift_spots(&rgba), (Paint::Neither, Paint::Red));
    }

    assert!(
        renderer.boundary_raster_cache.contains(id),
        "the boundary was promoted: without a snapshot the composite rows are vacuous"
    );
    assert_eq!(
        counts,
        [(2, 2), (2, 2), (5, 4), (1, 1), (1, 1)],
        "(bind groups, uniform writes) per drifted frame"
    );
    assert_eq!(errors.get(), 0);
}

/// A frame's bind groups and uniform writes reach the process-wide
/// collector that `FrameMetrics` is read from, each in its own field. A
/// fresh renderer's first frame of twenty blurred strips makes the uniform
/// groups and the groups of the scratch textures its blurs sample.
#[test]
#[cfg(feature = "metrics")]
fn a_frame_s_bindings_reach_the_frame_collector() {
    let Some(fixture) = gpu() else { return };
    let primitives: Vec<Primitive> = (0..20)
        .map(|i| {
            let strip = Rect::from_xywh(20.0, 5.0 * i as f32, 160.0, 4.0);
            Primitive::blur_group(vec![Primitive::filled_rect(strip, Color::RED)], 2.0)
        })
        .collect();
    // The collector is process-wide and other tests reset it, so a reading
    // proves the record only when no reset lands between its two reads. A
    // few attempts, each the first frame of a renderer of its own, find such
    // a window. Without this frame's record, an attempt passes only if other
    // tests make at least as many bind groups within it.
    let recorded = (0..64).any(|_| {
        let (mut renderer, errors) = renderer_with_error_counter(&fixture);
        let before = crate::metrics::collect_metrics();
        render_drift_frame(&fixture, &mut renderer, &primitives, &[]);
        let after = crate::metrics::collect_metrics();
        let work = renderer.render_work();
        assert!(
            work.bind_groups_created > 20 && work.uniform_writes > 0,
            "{work:?}"
        );
        assert_eq!(errors.get(), 0);
        after.render_bind_groups_created
            >= before.render_bind_groups_created + work.bind_groups_created
            && after.render_uniform_writes >= before.render_uniform_writes + work.uniform_writes
    });
    assert!(recorded, "a frame's bindings feed FrameMetrics");
}
