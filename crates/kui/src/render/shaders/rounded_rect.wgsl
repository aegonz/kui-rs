// Analytic rounded-rectangle shader.
//
// This shader owns framework-level anti-aliasing for rounded rect fills,
// strokes, and inset rings. The common unified shader intentionally does not
// carry these fields so text/path/circle-heavy frames keep a compact vertex
// format and branch-free fragment path.

struct Uniforms {
    viewport_size: vec2<f32>,
    // origin_offset: added to position before NDC transform so the
    // raster-cache snapshot pass can translate retained world-space
    // vertices into scratch-local coords. Main pass passes (0, 0).
    // See ADR-002.
    origin_offset: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) rect: vec4<f32>,
    @location(3) radii: vec4<f32>,
    @location(4) params: vec2<f32>,
    @location(5) secondary_rect: vec4<f32>,
    @location(6) secondary_radii: vec4<f32>,
    // Per-vertex depth fed into `clip_position.z`. Phase B.7.b wires
    // the attribute end-to-end; tessellation populates `0.0` today and
    // B.7.d will replace that with the per-batch depth resolved by
    // `DrawOrderResolver`. With depth = 0.0 everywhere, the depth
    // attachment clearing to 0.0 and `CompareFunction::GreaterEqual`
    // mean every fragment passes the depth test and output stays
    // pixel-identical to the pre-B.7.b render path.
    @location(7) depth: f32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) position: vec2<f32>,
    @location(2) rect: vec4<f32>,
    @location(3) radii: vec4<f32>,
    @location(4) params: vec2<f32>,
    @location(5) secondary_rect: vec4<f32>,
    @location(6) secondary_radii: vec4<f32>,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    // `origin_offset` is zero on the main pass; nonzero only during
    // raster-cache snapshot. The SDF interpolants below (rect, radii,
    // params, secondary_*) and the `position` carried to the fragment
    // shader stay in their original coordinate frame — the offset
    // affects only the NDC transform, not the SDF math. See ADR-002.
    let translated = in.position + uniforms.origin_offset;
    let ndc = vec2<f32>(
        translated.x / uniforms.viewport_size.x * 2.0 - 1.0,
        1.0 - translated.y / uniforms.viewport_size.y * 2.0
    );

    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc, in.depth, 1.0);
    out.color = in.color;
    out.position = in.position;
    out.rect = in.rect;
    out.radii = in.radii;
    out.params = in.params;
    out.secondary_rect = in.secondary_rect;
    out.secondary_radii = in.secondary_radii;
    return out;
}

fn rounded_rect_radius_at(p: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    let center = (rect.xy + rect.zw) * 0.5;
    var radius: f32;
    if (p.x < center.x) {
        if (p.y < center.y) {
            radius = radii.x;
        } else {
            radius = radii.w;
        }
    } else {
        if (p.y < center.y) {
            radius = radii.y;
        } else {
            radius = radii.z;
        }
    }

    let half_size = max((rect.zw - rect.xy) * 0.5, vec2<f32>(0.0, 0.0));
    return clamp(radius, 0.0, min(half_size.x, half_size.y));
}

fn rounded_rect_sdf(p: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    let radius = rounded_rect_radius_at(p, rect, radii);
    let center = (rect.xy + rect.zw) * 0.5;
    let half_size = max((rect.zw - rect.xy) * 0.5, vec2<f32>(0.0, 0.0));
    let q = abs(p - center) - (half_size - vec2<f32>(radius, radius));
    return length(max(q, vec2<f32>(0.0, 0.0))) + min(max(q.x, q.y), 0.0) - radius;
}

// How far `rounded_rect_sdf` changes across one physical pixel at `p`: the
// L1 norm of its gradient, which is what `fwidth` estimates. Inside the
// rect and past a straight edge the gradient is an axis, so the width is 1.
// Past a corner's arc it is the arc's unit normal n, so n.x + n.y, up to
// √2 on the diagonal. The ramp keeps the full width on each side of the
// edge: the narrower half-width ramp looks aliased around small rounded
// borders on 1x displays.
//
// The width depends on `p` alone, so the same rect drawn a whole number of
// physical pixels over shows the same pixels that many pixels over (K4b-k).
// `fwidth(dist)` does not give that: the GPU takes it across the two-by-two
// quad it shades a pixel in, and the quads begin on the target's even
// pixels, so one physical pixel over, a corner's pixels come out tens of
// levels of a channel apart (up to 76 for the shapes of
// `rounded_rect_parity.rs`, measured at a47e7430); and where a quad
// straddles the middle of a thin rect, its differences cancel.
fn aa_width(p: vec2<f32>, rect: vec4<f32>, radii: vec4<f32>) -> f32 {
    let radius = rounded_rect_radius_at(p, rect, radii);
    let center = (rect.xy + rect.zw) * 0.5;
    let half_size = max((rect.zw - rect.xy) * 0.5, vec2<f32>(0.0, 0.0));
    let q = abs(p - center) - (half_size - vec2<f32>(radius, radius));
    if (q.x > 0.0 && q.y > 0.0) {
        let n = normalize(q);
        return n.x + n.y;
    }
    return 1.0;
}

fn fill_coverage(dist: f32, aa: f32) -> f32 {
    return 1.0 - smoothstep(-aa, aa, dist);
}

fn stroke_coverage(dist: f32, stroke_width: f32, aa: f32) -> f32 {
    let outer = 1.0 - smoothstep(-aa, aa, dist);
    let inner = smoothstep(-stroke_width - aa, -stroke_width + aa, dist);
    return outer * inner;
}

fn inset_coverage(
    p: vec2<f32>,
    outer_rect: vec4<f32>,
    outer_radii: vec4<f32>,
    inner_rect: vec4<f32>,
    inner_radii: vec4<f32>,
) -> f32 {
    let outer_dist = rounded_rect_sdf(p, outer_rect, outer_radii);
    let inner_dist = rounded_rect_sdf(p, inner_rect, inner_radii);
    let outer_aa = aa_width(p, outer_rect, outer_radii);
    let inner_aa = aa_width(p, inner_rect, inner_radii);
    let outer = 1.0 - smoothstep(-outer_aa, outer_aa, outer_dist);
    let inner_hole = smoothstep(-inner_aa, inner_aa, inner_dist);
    return outer * inner_hole;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let dist = rounded_rect_sdf(in.position, in.rect, in.radii);
    var coverage: f32;
    if (in.params.x < 1.5) {
        coverage = fill_coverage(dist, aa_width(in.position, in.rect, in.radii));
    } else if (in.params.x < 2.5) {
        let aa = aa_width(in.position, in.rect, in.radii);
        coverage = stroke_coverage(dist, max(in.params.y, 0.0), aa);
    } else {
        coverage = inset_coverage(
            in.position,
            in.rect,
            in.radii,
            in.secondary_rect,
            in.secondary_radii
        );
    }

    var color = in.color;
    color.a = color.a * coverage;
    return color;
}
