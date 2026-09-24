//! Audit-level tests for the shader-primitive surface.
//!
//! Lock in the invariants that the plan's risk register and the
//! per-element primitive cache depend on. Failing here means a future
//! refactor is about to re-break a property the rest of the renderer
//! quietly relies on.

use std::sync::Arc;

use kui::layout::Rect;
use kui::render::{
    Primitive, ShaderLayout, ShaderRegistry, ShaderSchema, ShaderSource, ShaderUniforms,
    UniformField, UniformKind, structural_hash_primitives,
};

fn paint_schema() -> ShaderSchema {
    // Field order chosen so no implicit padding is required:
    //   time  Float @0..4
    //   _pad  Pad(4) @4..8           // bumps Vec4 to 16-align via prior Vec2
    //   size  Vec2 @8..16
    //   tint  Vec4 @16..32
    ShaderSchema::paint()
        .with(UniformField::new("time", UniformKind::Float))
        .with(UniformField::new("_pad", UniformKind::Pad(4)))
        .with(UniformField::new("size", UniformKind::Vec2))
        .with(UniformField::new("tint", UniformKind::Vec4))
}

fn registry_with_one_shader() -> (ShaderRegistry, kui::render::ShaderId) {
    let mut reg = ShaderRegistry::new();
    let id = reg.register("test_paint", ShaderSource::Wgsl(""), paint_schema());
    (reg, id)
}

fn uniforms_for(reg: &ShaderRegistry, id: kui::render::ShaderId) -> ShaderUniforms {
    ShaderUniforms::new(Arc::clone(&reg.lookup(id).layout))
}

#[test]
fn shader_uniforms_hash_is_set_order_independent() {
    // Set the same logical state two different ways — hashes match.
    let (reg, id) = registry_with_one_shader();
    let mut a = uniforms_for(&reg, id);
    let mut b = uniforms_for(&reg, id);
    a.set_float("time", 0.25);
    a.set_vec2("size", [400.0, 200.0]);
    a.set_vec4("tint", [1.0, 0.0, 0.5, 1.0]);
    b.set_vec4("tint", [1.0, 0.0, 0.5, 1.0]);
    b.set_vec2("size", [400.0, 200.0]);
    b.set_float("time", 0.25);
    assert_eq!(a, b);

    let prim_a = Primitive::shader(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), id, a);
    let prim_b = Primitive::shader(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), id, b);
    assert_eq!(
        structural_hash_primitives(std::slice::from_ref(&prim_a)),
        structural_hash_primitives(std::slice::from_ref(&prim_b)),
        "hash must be deterministic regardless of set order",
    );
}

#[test]
fn shader_primitive_stable_uniforms_have_stable_hash() {
    // Two identical primitives produce the same hash — required for
    // damage tracker to mark this primitive as unchanged frame-to-frame.
    let (reg, id) = registry_with_one_shader();
    let mut u = uniforms_for(&reg, id);
    u.set_float("time", 0.5);
    let bounds = Rect::from_xywh(10.0, 10.0, 80.0, 80.0);
    let a = Primitive::shader(bounds, id, u.clone());
    let b = Primitive::shader(bounds, id, u);
    assert_eq!(
        structural_hash_primitives(std::slice::from_ref(&a)),
        structural_hash_primitives(std::slice::from_ref(&b)),
    );
}

#[test]
fn shader_primitive_uniform_change_changes_hash() {
    // Changing a uniform value MUST change the structural hash so the
    // damage tracker re-paints the affected region.
    let (reg, id) = registry_with_one_shader();
    let mut a = uniforms_for(&reg, id);
    let mut b = uniforms_for(&reg, id);
    a.set_float("time", 0.0);
    b.set_float("time", 1.0);
    let bounds = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);
    let pa = Primitive::shader(bounds, id, a);
    let pb = Primitive::shader(bounds, id, b);
    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&pa)),
        structural_hash_primitives(std::slice::from_ref(&pb)),
    );
}

#[test]
fn group_effect_shader_hash_disambiguates_by_shader_id() {
    // Two `DrawingGroup`s wrapping a `GroupEffect::Shader` with
    // different ids must produce different content hashes. Without the
    // Group/effect hash fix (plan B2), they'd collide and the
    // primitive cache would serve a stale rendering.
    let mut reg = ShaderRegistry::new();
    let id_a = reg.register("a", ShaderSource::Wgsl(""), ShaderSchema::effect());
    let id_b = reg.register("b", ShaderSource::Wgsl(""), ShaderSchema::effect());
    let layout_a = Arc::clone(&reg.lookup(id_a).layout);
    let layout_b = Arc::clone(&reg.lookup(id_b).layout);

    let inner = vec![Primitive::filled_rect(
        Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
        kui::style::Color::RED,
    )];

    let group_a = Primitive::shader_effect_group(
        inner.clone(),
        id_a,
        ShaderUniforms::new(Arc::clone(&layout_a)),
    );
    let group_b = Primitive::shader_effect_group(inner, id_b, ShaderUniforms::new(layout_b));

    assert_ne!(
        structural_hash_primitives(std::slice::from_ref(&group_a)),
        structural_hash_primitives(std::slice::from_ref(&group_b)),
        "shader id must participate in Group/effect hashing",
    );
}

#[test]
fn shader_layout_validates_alignment_at_registration() {
    // A misaligned schema must panic during register(), not at draw.
    let schema = ShaderSchema::paint()
        .with(UniformField::new("scalar", UniformKind::Float))
        .with(UniformField::new("color", UniformKind::Vec4));
    let result = std::panic::catch_unwind(|| ShaderLayout::from_schema(&schema));
    assert!(result.is_err(), "expected misalignment panic");
}

#[test]
fn shader_layout_round_trips_through_wgsl_emission() {
    // The emitted struct must contain every non-Pad field name so the
    // user's fragment shader binds against the same names the schema
    // declared.
    let (reg, id) = registry_with_one_shader();
    let wgsl = reg.lookup(id).full_wgsl_source();
    assert!(wgsl.contains("struct UserUniforms {"));
    assert!(wgsl.contains("time: f32"));
    assert!(wgsl.contains("size: vec2<f32>"));
    assert!(wgsl.contains("tint: vec4<f32>"));
}

#[test]
fn primitive_bounds_for_shader_match_declared_bounds() {
    let (reg, id) = registry_with_one_shader();
    let bounds = Rect::from_xywh(12.0, 34.0, 56.0, 78.0);
    let p = Primitive::shader(bounds, id, uniforms_for(&reg, id));
    assert_eq!(p.bounds(), Some(bounds));
}
