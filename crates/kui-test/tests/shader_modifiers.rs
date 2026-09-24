//! End-to-end pixel tests for the `.shader_fill()` leaf view, the
//! `.shader_effect()` view modifier, and the closure-driven
//! `.shader_effect_dynamic()` variant.

#![cfg(feature = "pixels")]

use std::sync::{Arc, Mutex};

use kui::VisualModifiers;
use kui::component::primitives::{RectView, ShaderFillView};
use kui::render::{ShaderSchema, ShaderSource, ShaderUniforms, UniformField, UniformKind};
use kui::style::Color;
use kui_test::Harness;

/// Paint-flavor shader returning a uniform colour. Used by the
/// `.shader_fill()` test.
const COLOR_PAINT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_paint(in: VertexOutput) -> @location(0) vec4<f32> {
    return user.color;
}
";

/// Effect-flavor shader that multiplies the sampled subtree by a `tint`
/// uniform. Used by the `.shader_effect()` test.
const TINT_EFFECT_SHADER: &str = "\
@group(1) @binding(0) var<uniform> user: UserUniforms;

@fragment
fn fs_effect(in: VertexOutput) -> @location(0) vec4<f32> {
    let s = textureSample(src_texture, src_sampler, in.uv);
    return s * user.tint;
}
";

fn color_schema() -> ShaderSchema {
    ShaderSchema::paint().with(UniformField::new("color", UniformKind::Vec4))
}

fn tint_schema() -> ShaderSchema {
    ShaderSchema::effect().with(UniformField::new("tint", UniformKind::Vec4))
}

#[test]
fn shader_fill_view_paints_the_registered_shader() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "solid_color",
        ShaderSource::Wgsl(COLOR_PAINT_SHADER),
        color_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);
    let mut h = builder.build(move || {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        uniforms.set_vec4("color", [1.0, 0.0, 0.0, 1.0]);
        Box::new(ShaderFillView::new(id, uniforms))
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    let centre = img.get_pixel(24, 24);
    assert!(
        centre[3] > 0,
        "shader_fill centre pixel should be opaque, got {centre:?}"
    );
    assert!(
        centre[0] > 200 && centre[1] < 30 && centre[2] < 30,
        "shader_fill centre should be red, got {centre:?}",
    );
}

#[test]
fn shader_effect_modifier_runs_shader_over_subtree() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "tint",
        ShaderSource::Wgsl(TINT_EFFECT_SHADER),
        tint_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);
    let mut h = builder.build(move || {
        let mut uniforms = ShaderUniforms::new(Arc::clone(&layout));
        // Multiply white by [0, 1, 0, 1] → green pixels.
        uniforms.set_vec4("tint", [0.0, 1.0, 0.0, 1.0]);
        Box::new(RectView::filled(Color::WHITE).shader_effect(id, uniforms))
    });
    h.pump_until_idle();

    let img = h.render_to_image();
    let centre = img.get_pixel(24, 24);
    assert!(
        centre[1] > 200 && centre[0] < 30 && centre[2] < 30,
        "shader_effect centre should be green after tinting white, got {centre:?}",
    );
}

#[test]
fn shader_effect_dynamic_runs_closure_each_render_with_layout_size() {
    let mut builder = Harness::builder().size(48.0, 48.0);
    let id = builder.register_shader(
        "tint",
        ShaderSource::Wgsl(TINT_EFFECT_SHADER),
        tint_schema(),
    );
    let layout = Arc::clone(&builder.shader_registry().lookup(id).layout);

    // The closure pulls its tint from a Mutex the test driver controls,
    // and records the layout size it sees so we can confirm the
    // element threads `ctx.size()` through correctly. The driver flips
    // the tint between renders to prove the closure re-runs.
    let tint_slot: Arc<Mutex<[f32; 4]>> = Arc::new(Mutex::new([0.0, 1.0, 0.0, 1.0]));
    let observed_size: Arc<Mutex<(f32, f32)>> = Arc::new(Mutex::new((0.0, 0.0)));
    let tint_for_view = Arc::clone(&tint_slot);
    let size_for_view = Arc::clone(&observed_size);

    let mut h = builder.build(move || {
        let layout = Arc::clone(&layout);
        let tint_for_view = Arc::clone(&tint_for_view);
        let size_for_view = Arc::clone(&size_for_view);
        Box::new(
            RectView::filled(Color::WHITE).shader_effect_dynamic(id, move |_reg| {
                let layout = Arc::clone(&layout);
                let tint_for_view = Arc::clone(&tint_for_view);
                let size_for_view = Arc::clone(&size_for_view);
                move |ctx: &kui::composites::UniformContext<'_>| {
                    let size = ctx.size();
                    *size_for_view.lock().unwrap() = (size.width, size.height);
                    let mut u = ShaderUniforms::new(Arc::clone(&layout));
                    u.set_vec4("tint", *tint_for_view.lock().unwrap());
                    u
                }
            }),
        )
    });
    h.pump_until_idle();

    // First render: tint = (0,1,0,1) ⇒ centre pixel green.
    let img1 = h.render_to_image();
    let centre1 = *img1.get_pixel(24, 24);
    assert!(
        centre1[1] > 200 && centre1[0] < 30 && centre1[2] < 30,
        "first render centre should be green, got {centre1:?}",
    );

    // Closure must have observed the harness's 48×48 layout size.
    let (w, h_obs) = *observed_size.lock().unwrap();
    assert!(
        (w - 48.0).abs() < 0.5 && (h_obs - 48.0).abs() < 0.5,
        "closure should see layout size 48×48, got {w}×{h_obs}",
    );

    // Swap the tint to red, force a repaint by resizing (which marks
    // the tree layout-dirty), and verify the new render reflects the
    // updated uniforms — proving the closure re-ran.
    *tint_slot.lock().unwrap() = [1.0, 0.0, 0.0, 1.0];
    h.resize(48.0, 48.0);
    h.pump_until_idle();
    let _ = h.render_to_image();
    h.resize(64.0, 48.0);
    h.pump_until_idle();

    let img2 = h.render_to_image();
    let centre2 = *img2.get_pixel(32, 24);
    assert!(
        centre2[0] > 200 && centre2[1] < 30 && centre2[2] < 30,
        "second render centre should be red after tint swap, got {centre2:?}",
    );
}
