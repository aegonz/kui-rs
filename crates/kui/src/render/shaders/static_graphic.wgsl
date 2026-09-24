// Static vector graphic composite shader.
//
// GraphicView artwork is rasterized by resvg/tiny-skia into a premultiplied
// RGBA texture at the target display density, then composited here.

struct StaticGraphicUniforms {
    dest_rect_ndc: vec4<f32>,
    uv_rect: vec4<f32>,
    opacity: vec4<f32>,
    // tint.rgb: silhouette color (premultiplied at composite time).
    // tint.a:   blend amount; 0 = use texture as-is, 1 = full silhouette.
    tint: vec4<f32>,
    // Phase C.2.1: per-primitive depth slot from `batch_sort`. Written
    // into `position.z` so the depth-buffer's `GreaterEqual` test works
    // correctly relative to surrounding v2 primitives. Padded with three
    // scalar f32 (not `vec3<f32>`) to match the Rust `[f32; 3]` padding —
    // WGSL `vec3<f32>` would force an internal 16-byte alignment that
    // bumps the struct size from 80 to 96, mismatching the Rust upload.
    depth: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

@group(0) @binding(0)
var<uniform> uniforms: StaticGraphicUniforms;

@group(1) @binding(0)
var graphic_texture: texture_2d<f32>;

@group(1) @binding(1)
var graphic_sampler: sampler;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_static_graphic(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv01 = quad[vid];
    let ndc = mix(uniforms.dest_rect_ndc.xy, uniforms.dest_rect_ndc.zw, uv01);

    var out: VertexOutput;
    out.clip_position = vec4<f32>(ndc.x, -ndc.y, uniforms.depth, 1.0);
    out.uv = mix(uniforms.uv_rect.xy, uniforms.uv_rect.zw, uv01);
    return out;
}

@fragment
fn fs_static_graphic(in: VertexOutput) -> @location(0) vec4<f32> {
    // Texture is premultiplied (tiny_skia output). Tinting replaces the
    // visible color with `tint.rgb` while keeping the existing coverage in
    // `sampled.a`; `tint.a` lerps between the original colors and the
    // recolored silhouette so multicolor artwork survives `tint.a == 0`.
    let sampled = textureSample(graphic_texture, graphic_sampler, in.uv);
    let silhouette = vec4<f32>(uniforms.tint.rgb * sampled.a, sampled.a);
    let composed = mix(sampled, silhouette, uniforms.tint.a);
    return composed * uniforms.opacity.x;
}
