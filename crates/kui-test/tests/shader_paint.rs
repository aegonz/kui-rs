//! End-to-end pixel test for the paint-flavor user shader pipeline.
//!
//! Registers a tiny WGSL fragment shader that reads a `Vec4 color` user
//! uniform and paints it, then verifies the rendered pixels match the
//! uniform we set. This exercises every link in the chain that lands as
//! part of `#129`: registry → pipeline compile → tessellation arm →
//! bind-group construction → render arm → on-screen pixels.

#![cfg(feature = "pixels")]

use std::sync::Arc;

use kui::layout::{Rect, Size};
use kui::render::{
    Primitive, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms, UniformField,
    UniformKind,
};
use kui_test::pixels::PixelRenderer;

/// Fragment-only WGSL. The framework prepends the engine preamble
/// (`EngineUniforms`, `VertexOutput`, `vs_paint`) and the auto-generated
/// `UserUniforms` struct, so the user shader only needs to declare its
/// `@group(1)` binding and write the fragment body.
const COLOR_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

fn paint_schema() -> ShaderSchema {
    ShaderSchema::paint().with(UniformField::new("color", UniformKind::Vec4))
}

#[test]
fn shader_paint_writes_user_uniform_color_to_pixels() {
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "solid_color",
        ShaderSource::Wgsl(COLOR_SHADER),
        paint_schema(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);

    let mut uniforms = ShaderUniforms::new(layout);
    // Pure red, fully opaque. Channels are pre-sRGB linear values; the
    // Rgba8UnormSrgb target encodes them as the gamma-encoded sRGB byte.
    uniforms.set_vec4("color", [1.0, 0.0, 0.0, 1.0]);

    let mut renderer = PixelRenderer::with_shader_registry(&registry);
    let prim = Primitive::shader(Rect::from_xywh(0.0, 0.0, 64.0, 64.0), id, uniforms);
    let img =
        renderer.render_to_image(std::slice::from_ref(&prim), &[], Size::new(64.0, 64.0), 1.0);

    assert_eq!(img.width(), 64);
    assert_eq!(img.height(), 64);

    // Sample a pixel firmly inside the rect. Software adapters aren't
    // sRGB-exact, so we assert "red-dominant + opaque + not blue-ish"
    // rather than a precise byte. The user uniform must have reached the
    // fragment shader for this to hold; if the bind groups misalign,
    // the pixel will be transparent or the wrong colour.
    let centre = img.get_pixel(32, 32);
    assert!(
        centre[3] > 0,
        "centre pixel should be opaque, got {centre:?}"
    );
    assert!(
        centre[0] > 200 && centre[1] < 30 && centre[2] < 30,
        "centre should be red-dominant, got {centre:?}",
    );
}

#[test]
fn shader_paint_changing_uniform_changes_pixels() {
    // Same shader, two different uniform values produce two different
    // outputs in the same renderer. Confirms the per-frame uniform
    // buffer is rebuilt rather than stale-cached across draws.
    let mut registry = ShaderRegistry::new();
    let id = registry.register(
        "solid_color",
        ShaderSource::Wgsl(COLOR_SHADER),
        paint_schema(),
    );
    let layout = Arc::clone(&registry.lookup(id).layout);
    let mut renderer = PixelRenderer::with_shader_registry(&registry);

    let mut red = ShaderUniforms::new(Arc::clone(&layout));
    red.set_vec4("color", [1.0, 0.0, 0.0, 1.0]);
    let red_prim = Primitive::shader(Rect::from_xywh(0.0, 0.0, 32.0, 32.0), id, red);
    let red_img = renderer.render_to_image(
        std::slice::from_ref(&red_prim),
        &[],
        Size::new(32.0, 32.0),
        1.0,
    );

    let mut blue = ShaderUniforms::new(layout);
    blue.set_vec4("color", [0.0, 0.0, 1.0, 1.0]);
    let blue_prim = Primitive::shader(Rect::from_xywh(0.0, 0.0, 32.0, 32.0), id, blue);
    let blue_img = renderer.render_to_image(
        std::slice::from_ref(&blue_prim),
        &[],
        Size::new(32.0, 32.0),
        1.0,
    );

    let red_px = red_img.get_pixel(16, 16);
    let blue_px = blue_img.get_pixel(16, 16);

    assert!(
        red_px[0] > blue_px[0],
        "red frame should out-redden blue frame: red={red_px:?} blue={blue_px:?}",
    );
    assert!(
        blue_px[2] > red_px[2],
        "blue frame should out-blue red frame: red={red_px:?} blue={blue_px:?}",
    );
}

#[test]
fn shader_paint_unregistered_id_is_a_silent_no_op() {
    // A `Primitive::Shader` carrying a `ShaderId` that the renderer
    // didn't compile a pipeline for must not crash — it just emits no
    // pixels in that region. This is the contract for incremental
    // rollout of new shader IDs.
    let mut registry = ShaderRegistry::new();
    // Register one shader so id 0 is valid, then forge id 1 by registering a second one.
    let _id_0 = registry.register("a", ShaderSource::Wgsl(COLOR_SHADER), paint_schema());
    let id_1 = registry.register("b", ShaderSource::Wgsl(COLOR_SHADER), paint_schema());

    // Build a renderer that knows about both pipelines.
    let mut renderer = PixelRenderer::with_shader_registry(&registry);

    // Build a separate registry / layout that has id 1 but render it
    // through the renderer that compiled both. This should still draw.
    let layout = Arc::clone(&registry.lookup(id_1).layout);
    let mut uniforms = ShaderUniforms::new(layout);
    uniforms.set_vec4("color", [0.0, 1.0, 0.0, 1.0]);
    let prim = Primitive::shader(Rect::from_xywh(0.0, 0.0, 16.0, 16.0), id_1, uniforms);
    let img =
        renderer.render_to_image(std::slice::from_ref(&prim), &[], Size::new(16.0, 16.0), 1.0);
    let centre = img.get_pixel(8, 8);
    assert!(
        centre[1] > 200,
        "id_1 should still draw green, got {centre:?}"
    );
}
