// Line / stroke antialiasing shader.
//
// Replaces the per-primitive 1-pixel geometric feather band with a 1-D
// LUT sample keyed by perpendicular and per-cap signed distances. The LUT
// holds a Gaussian-reconstruction filter so sub-pixel widths, overlapping
// strokes, and sharp endpoints all rasterize correctly at one fragment-
// shader sample per pixel.
//
// Coordinate conventions:
//   d_perp:  signed distance from line center along the perpendicular
//            axis, in physical pixels. Negative inside, zero on the
//            geometric edge, positive in the LUT padding skirt.
//   d_cap_*: signed distance to the start/end caps, same sign convention.
//   d_along: optional dash phase channel. Negative values disable dash
//            gating. Positive values index a dash period (handled by a
//            follow-up phase; today the channel is reserved).

struct Uniforms {
    // xy = viewport_size in physical pixels.
    // zw = origin_offset added to position before the NDC transform
    //      (zero on the main pass; nonzero only on the raster-cache
    //      snapshot pass that translates retained world-space vertices
    //      into scratch-local coords). See ADR-002.
    viewport_size: vec4<f32>,
    inv_lut_range_half: vec4<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: Uniforms;

@group(1) @binding(0)
var line_lut: texture_1d<f32>;

@group(1) @binding(1)
var line_sampler: sampler;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) color: vec4<f32>,
    @location(2) d_perp: f32,
    @location(3) d_cap_a: f32,
    @location(4) d_cap_b: f32,
    @location(5) d_along: f32,
    // Per-vertex depth fed into `clip_position.z`. Phase B.7.b wires
    // the attribute end-to-end; tessellation populates `0.0` today and
    // B.7.d will replace that with the per-batch depth resolved by
    // `DrawOrderResolver`. With depth = 0.0 everywhere, the depth
    // attachment clearing to 0.0 and `CompareFunction::GreaterEqual`
    // mean every fragment passes the depth test and output stays
    // pixel-identical to the pre-B.7.b render path.
    @location(6) depth: f32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) d_perp: f32,
    @location(2) d_cap_a: f32,
    @location(3) d_cap_b: f32,
    @location(4) d_along: f32,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    let viewport = uniforms.viewport_size.xy;
    let origin_offset = uniforms.viewport_size.zw;
    let translated = in.position + origin_offset;
    let ndc = vec2<f32>(
        translated.x / viewport.x * 2.0 - 1.0,
        1.0 - translated.y / viewport.y * 2.0,
    );

    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc, in.depth, 1.0);
    out.color = in.color;
    out.d_perp = in.d_perp;
    out.d_cap_a = in.d_cap_a;
    out.d_cap_b = in.d_cap_b;
    out.d_along = in.d_along;
    return out;
}

fn lut_coverage(d: f32) -> f32 {
    let t = clamp(0.5 + d * uniforms.inv_lut_range_half.x, 0.0, 1.0);
    return textureSample(line_lut, line_sampler, t).r;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let cov_perp = lut_coverage(in.d_perp);
    let cov_cap_a = lut_coverage(in.d_cap_a);
    let cov_cap_b = lut_coverage(in.d_cap_b);
    let coverage = cov_perp * min(cov_cap_a, cov_cap_b);

    // d_along reserved for dash gating: negative = "no dash, full coverage".
    // The masking math lives in the tessellator (encoded into d_along's
    // sign + magnitude) but until that ships the shader treats every
    // vertex as opaque.
    let dash_mask = select(1.0, 1.0, in.d_along < 0.0);

    var color = in.color;
    color.a = color.a * coverage * dash_mask;
    return color;
}
