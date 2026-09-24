//! End-to-end pixel test for the effect-flavor user shader pipeline.
//!
//! Registers an effect-flavor WGSL shader that swaps the red and green
//! channels of its subtree, renders a red rect through it, and asserts
//! the rendered pixels come out green. Exercises every link added by
//! #130: effect pipeline compile → scratch-texture capture pass →
//! composite back through the user fragment shader → on-screen pixels.

#![cfg(feature = "pixels")]

use std::sync::Arc;

use kui::layout::{Rect, Size};
use kui::render::{
    Primitive, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms, UniformField,
    UniformKind,
};
use kui::style::Color;
use kui_test::pixels::PixelRenderer;

/// Effect-flavor fragment shader: samples the captured subtree at the
/// UV the engine vertex skeleton emits, then swaps the R and G channels.
/// The engine preamble auto-binds `src_texture` + `src_sampler` at
/// `@group(2)`.
const SWAP_RG_SHADER: &str = "\
@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    let s = textureSample(src_texture, src_sampler, in.uv);
    return vec4<f32>(s.g, s.r, s.b, s.a);
}
";

#[test]
fn shader_effect_runs_user_shader_over_subtree() {
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "swap_rg",
        ShaderSource::Wgsl(SWAP_RG_SHADER),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);

    let mut renderer = PixelRenderer::with_shader_registry(&registry);

    // Subtree: a red rect filling the viewport. Wrapped in an effect
    // group that swaps R↔G. Expected output: green pixels.
    let red_rect = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 64.0, 64.0), Color::RED);
    let effect = Primitive::shader_effect_group(vec![red_rect], id, ShaderUniforms::new(layout));

    let img = renderer.render_to_image(
        std::slice::from_ref(&effect),
        &[],
        Size::new(64.0, 64.0),
        1.0,
    );

    assert_eq!(img.width(), 64);
    assert_eq!(img.height(), 64);

    let centre = img.get_pixel(32, 32);
    // Software adapters aren't sRGB-exact, so we assert "green-dominant
    // and opaque" rather than a precise value.
    assert!(
        centre[3] > 0,
        "centre pixel should be opaque, got {centre:?}"
    );
    assert!(
        centre[1] > 200 && centre[0] < 30 && centre[2] < 30,
        "centre pixel should be green after R/G swap of red, got {centre:?}",
    );
}

/// Effect-flavor shader that scales the sampled subtree by a uniform
/// `tint` vec4. Exercises the user-uniform path for effect flavor.
const TINT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    let s = textureSample(src_texture, src_sampler, in.uv);
    return s * user.tint;
}
";

#[test]
fn shader_effect_uniforms_are_bound_per_job() {
    // Multiplies the captured subtree by a `tint` vec4 uniform. Verifies
    // that user uniforms reach the effect-flavor fragment shader and
    // can be changed across draws within the same renderer.
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "tint",
        ShaderSource::Wgsl(TINT_SHADER),
        ShaderSchema::effect().with(UniformField::new("tint", UniformKind::Vec4)),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);
    let mut renderer = PixelRenderer::with_shader_registry(&registry);

    // White subtree multiplied by a green tint → green pixels.
    let mut green_tint = ShaderUniforms::new(Arc::clone(&layout));
    green_tint.set_vec4("tint", [0.0, 1.0, 0.0, 1.0]);
    let white = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 32.0, 32.0), Color::WHITE);
    let effect_green = Primitive::shader_effect_group(vec![white.clone()], id, green_tint);
    let img_g = renderer.render_to_image(
        std::slice::from_ref(&effect_green),
        &[],
        Size::new(32.0, 32.0),
        1.0,
    );

    // Same shader + subtree, different uniform → blue pixels.
    let mut blue_tint = ShaderUniforms::new(layout);
    blue_tint.set_vec4("tint", [0.0, 0.0, 1.0, 1.0]);
    let effect_blue = Primitive::shader_effect_group(vec![white], id, blue_tint);
    let img_b = renderer.render_to_image(
        std::slice::from_ref(&effect_blue),
        &[],
        Size::new(32.0, 32.0),
        1.0,
    );

    let g = img_g.get_pixel(16, 16);
    let b = img_b.get_pixel(16, 16);
    assert!(
        g[1] > 200 && g[2] < 30,
        "green tint should produce green, got {g:?}"
    );
    assert!(
        b[2] > 200 && b[1] < 30,
        "blue tint should produce blue, got {b:?}"
    );
}

/// Audit E3 (shader-effect flavor): an effect composite drawn over
/// opaque content must not be depth-rejected.
///
/// The effect-flavor composite quad's engine uniforms carry
/// `depth: 0.0` (a placeholder, not a batch_sort depth slot). Pre-fix
/// the per-shader pipeline was built with the Translucent depth state
/// (`GreaterEqual`, no write), so the composite was discarded wherever
/// any opaque primitive with submission index >= 1 wrote positive
/// depth — the effect subtree vanished over opaque content. The fix
/// builds effect-flavor pipelines with the DepthNoop depth state
/// (`Always`, no write); painter-order dispatch position carries
/// visibility, exactly like blur composites and boundary replays.
#[test]
fn shader_effect_composites_over_opaque_content() {
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "passthrough",
        ShaderSource::Wgsl(PASSTHROUGH_SHADER),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);
    let mut renderer = PixelRenderer::with_shader_registry(&registry);

    const SIZE: f32 = 64.0;
    let primitives = vec![
        // Primitive 0: white background (depth slot 0).
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, SIZE, SIZE), Color::WHITE),
        // Primitive 1: opaque red square — writes positive depth.
        Primitive::filled_rect(Rect::from_xywh(12.0, 12.0, 40.0, 40.0), Color::RED),
        // Effect group wrapping a blue square over the red one; the
        // composite must paint over the red in painter order.
        Primitive::shader_effect_group(
            vec![Primitive::filled_rect(
                Rect::from_xywh(22.0, 22.0, 20.0, 20.0),
                Color::BLUE,
            )],
            id,
            ShaderUniforms::new(layout),
        ),
    ];
    let img = renderer.render_to_image(&primitives, &[], Size::new(SIZE, SIZE), 1.0);

    let centre = img.get_pixel(32, 32);
    let red = i32::from(centre[0]);
    let green = i32::from(centre[1]);
    let blue = i32::from(centre[2]);
    assert!(
        blue > red && blue > green,
        "centre pixel should be blue-dominant (shader-effect composite painted \
         over the opaque red square), got rgba={centre:?}. A red-dominant \
         centre reproduces audit E3: the effect composite (uniform depth 0.0) \
         was depth-rejected against the red rect's positive depth under \
         GreaterEqual."
    );
}

/// Effect-flavor shader that samples the captured subtree unchanged —
/// used to isolate the composite path itself (audit E3).
const PASSTHROUGH_SHADER: &str = "\
@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    return textureSample(src_texture, src_sampler, in.uv);
}
";

#[test]
fn shader_effect_empty_subtree_is_a_no_op() {
    // An effect group around no primitives should render nothing —
    // there's no content bounding rect, so the renderer skips the
    // capture pass entirely.
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "swap_rg",
        ShaderSource::Wgsl(SWAP_RG_SHADER),
        ShaderSchema::effect(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);

    let mut renderer = PixelRenderer::with_shader_registry(&registry);
    let effect = Primitive::shader_effect_group(vec![], id, ShaderUniforms::new(layout));
    let img = renderer.render_to_image(
        std::slice::from_ref(&effect),
        &[],
        Size::new(16.0, 16.0),
        1.0,
    );

    for (_, _, pixel) in img.enumerate_pixels() {
        assert_eq!(pixel[3], 0, "empty subtree must not draw, got {pixel:?}");
    }
}
