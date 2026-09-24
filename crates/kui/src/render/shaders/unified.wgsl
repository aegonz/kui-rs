// Unified rendering shader for all primitives.
//
// This shader handles all primitive types (rectangles, circles, lines, text)
// using a single pipeline. All primitives are tessellated into triangles
// with UV coordinates that sample from a unified texture atlas.
//
// The atlas contains:
// - A white pixel region at (0,0) for solid colors
// - Monochrome font glyphs as white RGBA texels with alpha coverage
// - Color glyphs/emoji as source RGBA texels
//
// For solid-colored geometry, the UV points to the white pixel, so the
// texture sample returns (1,1,1,1) and the final color is just the vertex color.
// For textured content like text, the UV points to the actual glyph, and
// the texture sample provides coverage/color information.
//
// Rounded rectangles use a separate analytic-SDF shader. Keeping that metadata
// out of this common shader keeps text/path/circle fragments branch-free.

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

@group(1) @binding(0)
var atlas_texture: texture_2d<f32>;

@group(1) @binding(1)
var atlas_sampler: sampler;

struct VertexInput {
    @location(0) position: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    // Per-vertex depth fed into `clip_position.z`. Phase B.7.a wires
    // the attribute end-to-end; tessellation populates `0.0` today and
    // B.7.d will replace that with the per-batch depth resolved by
    // `DrawOrderResolver`. With depth = 0.0 everywhere, the depth
    // attachment clearing to 0.0 and `CompareFunction::GreaterEqual`
    // mean every fragment passes the depth test and output stays
    // pixel-identical to the pre-B.7.a render path.
    @location(3) depth: f32,
}

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs_main(in: VertexInput) -> VertexOutput {
    // Convert from pixel coordinates to NDC. `origin_offset` is zero
    // on the main pass and nonzero only for raster-cache snapshots.
    let translated = in.position + uniforms.origin_offset;
    let ndc = vec2<f32>(
        translated.x / uniforms.viewport_size.x * 2.0 - 1.0,
        1.0 - translated.y / uniforms.viewport_size.y * 2.0
    );

    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc, in.depth, 1.0);
    out.uv = in.uv;
    out.color = in.color;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    // Sample texture atlas
    let tex_color = textureSample(atlas_texture, atlas_sampler, in.uv);

    // Solid colors sample white, monochrome glyphs sample white-with-alpha,
    // and color glyphs use a white vertex color so their source RGB is kept.
    var color = in.color * tex_color;

    return color;
}
