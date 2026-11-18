//! Structural hashing for primitive lists.
//!
//! [`structural_hash_primitives`] feeds a deterministic byte encoding of
//! every primitive in a slice into an `FxHasher` so the result can key a
//! content-addressed cache of rasterized output. `f32` values are
//! canonicalised via `to_bits` so `+0.0` and `-0.0` collide and `NaN`
//! payloads survive. Two slices with the same hash render to the same
//! pixels at the same physical size; collisions are theoretically
//! possible but vanishingly unlikely in practice.
//!
//! Encoding rules (audit E7 — "same hash ⟹ same pixels" requires all
//! of these):
//!
//! - **Presence bits.** Every `Option` field writes a presence byte
//!   before its payload. Without it, a value moving between two
//!   adjacent optional fields (e.g. text `max_width` ↔ `bounds_height`)
//!   produces identical hasher input.
//! - **Transforms.** Post-C1, world position/scale live in the
//!   per-primitive `transform`; every transform-bearing arm hashes all
//!   six matrix elements so identical-local content at different world
//!   placements cannot collide.
//! - **Structural identity only.** Nothing derived from an allocation
//!   address goes into the hash. Shader layouts hash their *structure*
//!   (total size + per-field name/kind/offset), not `Arc::as_ptr` —
//!   pointers differ across logically-identical registrations and can
//!   be reused by different layouts after dealloc.
//! - **Allocation-free.** This runs inside `with_drawing_group` on the
//!   UI thread every frame. Paints and path commands hash numerically
//!   (discriminant byte + `f32::to_bits` per component); `format!`
//!   round-trips are banned — Debug output is not a stability contract.

use crate::layout::{CornerRadii, Point, Rect, Transform2D};
use crate::render::shader_registry::{ShaderLayout, UniformKind};
use crate::style::{Color, DashPattern, Paint, RadialSize, Stroke, TextStyle};

use super::{GroupEffect, GroupPrimitive, PathCommand, Primitive};

/// Structural hash for a primitive list.
///
/// Suitable for keying a content-addressed cache of rasterized output.
/// Walks each primitive and feeds a deterministic byte encoding into
/// the hasher (`f32` is canonicalised via `to_bits` so `+0.0` and
/// `-0.0` collide and `NaN` payloads survive). Two slices with the
/// same hash render to the same pixels at the same physical size;
/// collisions are theoretically possible but vanishingly unlikely in
/// practice. Performs no heap allocation.
#[must_use]
pub fn structural_hash_primitives(primitives: &[Primitive]) -> u64 {
    use std::hash::Hasher;
    let mut hasher = rustc_hash::FxHasher::default();
    for primitive in primitives {
        hash_primitive(primitive, &mut hasher);
    }
    hasher.finish()
}

#[inline]
fn hash_f32(value: f32, hasher: &mut impl std::hash::Hasher) {
    hasher.write_u32(value.to_bits());
}

#[inline]
fn hash_option_f32(value: Option<f32>, hasher: &mut impl std::hash::Hasher) {
    match value {
        None => hasher.write_u8(0),
        Some(v) => {
            hasher.write_u8(1);
            hash_f32(v, hasher);
        }
    }
}

#[inline]
fn hash_point(point: Point, hasher: &mut impl std::hash::Hasher) {
    hash_f32(point.x, hasher);
    hash_f32(point.y, hasher);
}

#[inline]
fn hash_color(color: Color, hasher: &mut impl std::hash::Hasher) {
    hasher.write_u8(color.r);
    hasher.write_u8(color.g);
    hasher.write_u8(color.b);
    hasher.write_u8(color.a);
}

#[inline]
fn hash_rect(rect: Rect, hasher: &mut impl std::hash::Hasher) {
    hash_f32(rect.origin.x, hasher);
    hash_f32(rect.origin.y, hasher);
    hash_f32(rect.size.width, hasher);
    hash_f32(rect.size.height, hasher);
}

/// All six matrix elements `[a, b, c, d, tx, ty]`. Identity hashes as
/// six well-defined constants — cheap, and avoids a "non-identity"
/// special case that could alias a genuine translation.
#[inline]
fn hash_transform(transform: &Transform2D, hasher: &mut impl std::hash::Hasher) {
    for element in transform.as_array() {
        hash_f32(element, hasher);
    }
}

#[inline]
fn hash_corner_radii(radii: CornerRadii, hasher: &mut impl std::hash::Hasher) {
    hash_f32(radii.top_left, hasher);
    hash_f32(radii.top_right, hasher);
    hash_f32(radii.bottom_right, hasher);
    hash_f32(radii.bottom_left, hasher);
}

fn hash_gradient_stops(stops: &[crate::style::GradientStop], hasher: &mut impl std::hash::Hasher) {
    hasher.write_usize(stops.len());
    for stop in stops {
        hash_f32(stop.offset, hasher);
        hash_color(stop.color, hasher);
    }
}

/// Numeric paint encoding: discriminant byte + per-component bits.
/// Never formats — Debug output is not a stability contract and a
/// `format!` here allocates a String per paint per frame inside
/// `with_drawing_group`.
fn hash_paint(paint: &Paint, hasher: &mut impl std::hash::Hasher) {
    match paint {
        Paint::Solid(color) => {
            hasher.write_u8(0);
            hash_color(*color, hasher);
        }
        Paint::LinearGradient {
            angle_radians,
            stops,
        } => {
            hasher.write_u8(1);
            hash_f32(*angle_radians, hasher);
            hash_gradient_stops(stops, hasher);
        }
        Paint::RadialGradient {
            center,
            size,
            stops,
        } => {
            hasher.write_u8(2);
            hash_f32(center.x, hasher);
            hash_f32(center.y, hasher);
            match size {
                RadialSize::Ellipse { rx, ry } => {
                    hasher.write_u8(0);
                    hash_f32(*rx, hasher);
                    hash_f32(*ry, hasher);
                }
                RadialSize::Percent { rx_pct, ry_pct } => {
                    hasher.write_u8(1);
                    hash_f32(*rx_pct, hasher);
                    hash_f32(*ry_pct, hasher);
                }
                RadialSize::ClosestSide => hasher.write_u8(2),
                RadialSize::FarthestSide => hasher.write_u8(3),
                RadialSize::FarthestCorner => hasher.write_u8(4),
            }
            hash_gradient_stops(stops, hasher);
        }
    }
}

fn hash_stroke(stroke: &Stroke, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    hash_color(stroke.color, hasher);
    hash_f32(stroke.width, hasher);
    stroke.line_cap.hash(hasher);
    stroke.line_join.hash(hasher);
    hash_f32(stroke.miter_limit, hasher);
}

fn hash_dash(dash: Option<DashPattern>, hasher: &mut impl std::hash::Hasher) {
    match dash {
        None => hasher.write_u8(0),
        Some(pattern) => {
            hasher.write_u8(1);
            hash_f32(pattern.dash, hasher);
            hash_f32(pattern.gap, hasher);
            hash_f32(pattern.offset, hasher);
        }
    }
}

fn hash_shadow(shadow: &crate::style::Shadow, hasher: &mut impl std::hash::Hasher) {
    hash_f32(shadow.offset_x, hasher);
    hash_f32(shadow.offset_y, hasher);
    hash_f32(shadow.blur_radius, hasher);
    hash_f32(shadow.spread_radius, hasher);
    hash_color(shadow.color, hasher);
    hasher.write_u8(u8::from(shadow.inset));
}

/// Every pixel-affecting field of [`TextStyle`]. Weight, italic style,
/// decoration, line height, letter spacing, alignment, overflow,
/// max-lines, and shaping all change glyph output; omitting any of
/// them lets two different renderings share a hash.
fn hash_text_style(style: &TextStyle, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    hash_f32(style.font_size, hasher);
    hash_color(style.color, hasher);
    style.shape.family.hash(hasher);
    style.shape.weight.hash(hasher);
    style.shape.style.hash(hasher);
    style.decoration.hash(hasher);
    hash_f32(style.shape.line_height, hasher);
    hash_f32(style.shape.letter_spacing, hasher);
    style.align.hash(hasher);
    style.shape.overflow.hash(hasher);
    hasher.write_u32(style.shape.max_lines);
    style.shape.shaping.hash(hasher);
}

/// Numeric path-command encoding: discriminant byte + point bits.
fn hash_path_command(command: &PathCommand, hasher: &mut impl std::hash::Hasher) {
    match command {
        PathCommand::MoveTo(to) => {
            hasher.write_u8(0);
            hash_point(*to, hasher);
        }
        PathCommand::LineTo(to) => {
            hasher.write_u8(1);
            hash_point(*to, hasher);
        }
        PathCommand::QuadTo(control, to) => {
            hasher.write_u8(2);
            hash_point(*control, hasher);
            hash_point(*to, hasher);
        }
        PathCommand::CubicTo(control1, control2, to) => {
            hasher.write_u8(3);
            hash_point(*control1, hasher);
            hash_point(*control2, hasher);
            hash_point(*to, hasher);
        }
        PathCommand::Close => hasher.write_u8(4),
    }
}

/// Structural identity of a shader uniform layout: total size plus
/// every field's name, kind, and offset. Replaces the former
/// `Arc::as_ptr` address hash — logically-identical layouts registered
/// separately now hash equal, and a heap address reused by a
/// *different* layout can no longer alias a stale cache entry.
fn hash_shader_layout(layout: &ShaderLayout, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    hasher.write_u32(layout.total_size());
    let fields = layout.fields();
    hasher.write_usize(fields.len());
    for field in fields {
        field.name.hash(hasher);
        hasher.write_u32(field.offset);
        match field.kind {
            UniformKind::Float => hasher.write_u8(0),
            UniformKind::Vec2 => hasher.write_u8(1),
            UniformKind::Vec4 => hasher.write_u8(2),
            UniformKind::Mat3 => hasher.write_u8(3),
            UniformKind::Pad(bytes) => {
                hasher.write_u8(4);
                hasher.write_u32(bytes);
            }
        }
    }
}

/// Hash the body of a [`Primitive::Group`]: its optional clip rect
/// (with presence bit), the effect's discriminant + full payload, and
/// each inner primitive (length-framed).
/// Two `DrawingGroup` wrappers around `GroupEffect::Shader` with
/// different shader ids must not collide (see plan B2);
/// `Composite` / `DrawingGroup` / `Mask` are visually identical for
/// inner content, so the discriminant alone suffices, while `Blur`,
/// `VectorSupersample`, and `Shader` carry visual state beyond
/// children.
fn hash_group_primitive(g: &GroupPrimitive, hasher: &mut impl std::hash::Hasher) {
    match g.clip {
        None => hasher.write_u8(0),
        Some(clip) => {
            hasher.write_u8(1);
            hash_rect(clip, hasher);
        }
    }
    match &g.effect {
        None => hasher.write_u8(0),
        Some(GroupEffect::Blur(radius)) => {
            hasher.write_u8(1);
            hash_f32(*radius, hasher);
        }
        Some(GroupEffect::VectorSupersample(policy)) => {
            hasher.write_u8(2);
            hash_f32(policy.max_physical_edge, hasher);
            hash_f32(policy.factor, hasher);
        }
        Some(GroupEffect::Composite) => hasher.write_u8(3),
        Some(GroupEffect::DrawingGroup { content_hash }) => {
            hasher.write_u8(4);
            hasher.write_u64(*content_hash);
        }
        Some(GroupEffect::Mask {
            mask_primitive_count,
        }) => {
            hasher.write_u8(5);
            hasher.write_u32(*mask_primitive_count);
        }
        Some(GroupEffect::Shader {
            shader_id,
            uniforms,
        }) => {
            hasher.write_u8(6);
            hasher.write_u32(shader_id.raw());
            hash_shader_layout(uniforms.layout(), hasher);
            hasher.write(uniforms.bytes());
        }
    }
    hasher.write_usize(g.primitives.len());
    for inner in &g.primitives {
        hash_primitive(inner, hasher);
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "single match enumerating every Primitive variant's full encoding — \
              splitting would obscure the per-variant totality contract"
)]
fn hash_primitive(primitive: &Primitive, hasher: &mut impl std::hash::Hasher) {
    use std::hash::Hash;
    match primitive {
        Primitive::Rect(r) => {
            hasher.write_u8(1);
            hash_rect(r.bounds, hasher);
            hash_transform(&r.transform, hasher);
            match &r.fill {
                None => hasher.write_u8(0),
                Some(fill) => {
                    hasher.write_u8(1);
                    hash_paint(fill, hasher);
                }
            }
            match &r.stroke {
                None => hasher.write_u8(0),
                Some(stroke) => {
                    hasher.write_u8(1);
                    hash_stroke(stroke, hasher);
                }
            }
            hash_corner_radii(r.corner_radii, hasher);
        }
        Primitive::Circle(c) => {
            hasher.write_u8(2);
            hash_point(c.center, hasher);
            hash_f32(c.radius_x, hasher);
            hash_f32(c.radius_y, hasher);
            match c.fill {
                None => hasher.write_u8(0),
                Some(color) => {
                    hasher.write_u8(1);
                    hash_color(color, hasher);
                }
            }
            match &c.stroke {
                None => hasher.write_u8(0),
                Some(stroke) => {
                    hasher.write_u8(1);
                    hash_stroke(stroke, hasher);
                }
            }
        }
        Primitive::Line(l) => {
            hasher.write_u8(3);
            hash_point(l.start, hasher);
            hash_point(l.end, hasher);
            hash_transform(&l.transform, hasher);
            hash_stroke(&l.stroke, hasher);
            hash_dash(l.dash, hasher);
        }
        Primitive::Text(t) => {
            hasher.write_u8(4);
            t.content.hash(hasher);
            hash_point(t.position, hasher);
            hash_transform(&t.transform, hasher);
            hash_text_style(&t.style, hasher);
            hash_option_f32(t.max_width, hasher);
            hash_option_f32(t.bounds_height, hasher);
        }
        Primitive::Path(p) => {
            hasher.write_u8(5);
            hash_transform(&p.transform, hasher);
            p.fill_rule.hash(hasher);
            hasher.write_usize(p.commands.len());
            for cmd in &p.commands {
                hash_path_command(cmd, hasher);
            }
            match p.fill {
                None => hasher.write_u8(0),
                Some(color) => {
                    hasher.write_u8(1);
                    hash_color(color, hasher);
                }
            }
            match &p.stroke {
                None => hasher.write_u8(0),
                Some(stroke) => {
                    hasher.write_u8(1);
                    hash_stroke(stroke, hasher);
                }
            }
        }
        Primitive::Group(g) => {
            hasher.write_u8(6);
            hash_group_primitive(g, hasher);
        }
        Primitive::Shadow(s) => {
            hasher.write_u8(7);
            hash_rect(s.bounds, hasher);
            hash_transform(&s.transform, hasher);
            hash_corner_radii(s.corner_radii, hasher);
            hash_shadow(&s.shadow, hasher);
        }
        Primitive::Image(image) => {
            hasher.write_u8(8);
            hasher.write_u64(image.document.id());
            hash_rect(image.bounds, hasher);
            hash_transform(&image.transform, hasher);
            match image.source_rect {
                None => hasher.write_u8(0),
                Some(rect) => {
                    hasher.write_u8(1);
                    hash_rect(rect, hasher);
                }
            }
            hash_f32(image.opacity, hasher);
            image.sampling.hash(hasher);
        }
        Primitive::StaticGraphic(graphic) => {
            hasher.write_u8(9);
            hasher.write_u64(graphic.document.id());
            hash_rect(graphic.bounds, hasher);
            hash_transform(&graphic.transform, hasher);
            graphic.fit.hash(hasher);
            graphic.quality.hash(hasher);
            hash_f32(graphic.opacity, hasher);
            match graphic.tint {
                None => hasher.write_u8(0),
                Some(color) => {
                    hasher.write_u8(1);
                    hash_color(color, hasher);
                }
            }
        }
        Primitive::BackdropBlur(b) => {
            hasher.write_u8(10);
            hash_rect(b.bounds, hasher);
            hash_transform(&b.transform, hasher);
            hash_f32(b.radius, hasher);
            hash_corner_radii(b.corner_radii, hasher);
        }
        Primitive::Shader(s) => {
            hasher.write_u8(11);
            hasher.write_u32(s.shader_id.raw());
            hash_rect(s.bounds, hasher);
            hash_transform(&s.transform, hasher);
            hash_shader_layout(s.uniforms.layout(), hasher);
            hasher.write(s.uniforms.bytes());
        }
    }
}
