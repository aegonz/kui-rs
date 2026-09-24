// Path antialiasing shader.
//
// Computes screen-space-correct coverage for filled and stroked paths
// from a per-vertex signed-distance attribute. Negative `d` is inside
// the path, zero is on the geometric edge, positive is in the outer
// skirt. `smoothstep(-fwidth(d), fwidth(d), d)` adapts the AA band to
// screen-space derivatives so sub-pixel placements and rotated transforms
// rasterize crisply, replacing the linear-alpha geometric feather used
// previously.
//
// This shader shares the unified pipeline's viewport uniform layout so it
// can reuse the same uniform bind group; the only new wiring is the
// dedicated PathAAVertex stream.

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
    @location(2) signed_distance: f32,
    // Per-vertex depth fed into `clip_position.z`. Phase B.7.b wires
    // the attribute end-to-end; tessellation populates `0.0` today and
    // B.7.d will replace that with the per-batch depth resolved by
    // `DrawOrderResolver`. With depth = 0.0 everywhere, the depth
    // attachment clearing to 0.0 and `CompareFunction::GreaterEqual`
    // mean every fragment passes the depth test and output stays
    // pixel-identical to the pre-B.7.b render path.
    @location(3) depth: f32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) signed_distance: f32,
}

// Minimum AA half-width in physical pixels. Mirrors the rounded-rect
// shader: too narrow looks aliased on 1x displays around hairline
// strokes, and the matching constant there proved correct over a wide
// range of fixtures.
const MIN_EDGE_AA_WIDTH: f32 = 0.75;

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    // `origin_offset` is zero on the main pass; nonzero only during
    // raster-cache snapshot. The interpolated `signed_distance` is in
    // its own pixel-distance space and unaffected by the translation.
    // See ADR-002.
    let translated = in.position + uniforms.origin_offset;
    let ndc = vec2<f32>(
        translated.x / uniforms.viewport_size.x * 2.0 - 1.0,
        1.0 - translated.y / uniforms.viewport_size.y * 2.0,
    );

    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc, in.depth, 1.0);
    out.color = in.color;
    out.signed_distance = in.signed_distance;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let aa = max(fwidth(in.signed_distance), MIN_EDGE_AA_WIDTH);
    let coverage = 1.0 - smoothstep(-aa, aa, in.signed_distance);
    var color = in.color;
    color.a = color.a * coverage;
    return color;
}
