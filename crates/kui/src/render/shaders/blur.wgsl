// Separable Gaussian blur + composite shader.
//
// Three entry points:
//   vs_blur     : fullscreen-quad vertex shader (no vertex buffer).
//   fs_blur     : separable Gaussian sample along one axis.
//   vs_composite: emits a quad at uniforms.dest_min_ndc..dest_max_ndc.
//   fs_composite: textured passthrough sampling the source texture.
//
// All three share the same uniform layout so a single bind-group layout
// drives both pipelines.

struct BlurUniforms {
    texel_size: vec2<f32>,
    radius: f32,
    direction: f32,
    dest_min_ndc: vec2<f32>,
    dest_max_ndc: vec2<f32>,
    uv_min: vec2<f32>,
    uv_max: vec2<f32>,
    // Corner radii in physical pixels (TL, TR, BR, BL). Used by
    // fs_composite to mask the blurred backdrop to the primitive's
    // rounded shape so blur output does not bleed past the corners
    // (otherwise a rectangular wedge appears past each corner radius).
    corner_radii_px: vec4<f32>,
    // Destination quad size in physical pixels. Combined with the per-
    // fragment dest UV to recover pixel-space position for the SDF.
    dest_size_px: vec2<f32>,
    _pad: vec2<f32>,
}

@group(0) @binding(0)
var<uniform> uniforms: BlurUniforms;

@group(1) @binding(0)
var src_texture: texture_2d<f32>;

@group(1) @binding(1)
var src_sampler: sampler;

struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) uv: vec2<f32>,
    // Per-fragment normalised position inside the destination rect for
    // the composite pipeline. (0,0) is top-left of the dest rect, (1,1)
    // is bottom-right; values outside [0,1] mean the fragment falls
    // outside the rect (the composite vertex shader emits an oversized
    // triangle list that scissor would otherwise clip). The blur H/V
    // passes ignore this varying.
    @location(1) dest_uv: vec2<f32>,
}

// Fullscreen-quad vertex shader for the blur passes. Emits two
// non-overlapping triangles that exactly tile the [0,1]×[0,1] uv
// square. The previous design used the Bjørke single-oversized-
// triangle trick (3 vertices covering the visible area plus extending
// out of bounds), but every call site invokes `draw(0..6)`, which —
// combined with that trick — produced a *second* oversized triangle
// covering the lower-right half of the visible area twice. With
// `blend: None` here the only cost is wasted fragment shader
// invocations, but the composite pipeline shares this exact pattern
// and DOES blend, where the second pass shows up as a hard diagonal
// seam in any blurred-shadow output. Both shaders now agree on the
// canonical non-overlapping 6-vertex tiling.
@vertex
fn vs_blur(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv01 = quad[vid];
    var out: VertexOutput;
    out.uv = vec2<f32>(uv01.x, 1.0 - uv01.y);
    out.clip_position = vec4<f32>(uv01 * 2.0 - vec2<f32>(1.0, 1.0), 0.0, 1.0);
    out.dest_uv = vec2<f32>(0.0, 0.0);
    return out;
}

// Separable Gaussian blur with kernel size proportional to the requested
// radius. Each axis loop runs at step = 1 source pixel and sigma = R/3,
// so the ±3σ window covers exactly the requested radius. Weights are
// computed at runtime — the old design used a fixed 13-tap kernel with
// sigma=2 precomputed weights and stretched the step across the radius,
// which under-samples the Gaussian for any R > 6 and produces visible
// banding/pixelation on soft shadows. The new shader matches the same
// effective sigma but samples densely so the output is smooth at any
// radius up to MAX_HALF_TAPS.
const MAX_HALF_TAPS: i32 = 32;

@fragment
fn fs_blur(in: VertexOutput) -> @location(0) vec4<f32> {
    let axis = select(
        vec2<f32>(uniforms.texel_size.x, 0.0),
        vec2<f32>(0.0, uniforms.texel_size.y),
        uniforms.direction > 0.5,
    );

    // Identity path: compositing groups (and any caller that genuinely
    // wants a no-op) run the blur pipeline with radius == 0 to flatten
    // the scratch texture back into the main pass.
    if uniforms.radius < 0.5 {
        return textureSample(src_texture, src_sampler, in.uv);
    }

    // sigma = radius / 3 places the kernel's ±3σ tail at the requested
    // radius. half_taps = ceil(radius) gives one tap per source pixel
    // across the full window.
    let sigma = max(uniforms.radius / 3.0, 0.5);
    let two_sigma_sq = 2.0 * sigma * sigma;
    let half_taps = min(i32(ceil(uniforms.radius)), MAX_HALF_TAPS);

    var weight_sum: f32 = 0.0;
    var acc = vec4<f32>(0.0);
    // The loop bound is uniform across the warp (derived from the
    // uniform-buffer radius), so this is uniform control flow — safe
    // for `textureSample`.
    for (var i: i32 = -half_taps; i <= half_taps; i = i + 1) {
        let xf = f32(i);
        let w = exp(-(xf * xf) / two_sigma_sq);
        weight_sum = weight_sum + w;
        let sample_uv = clamp(in.uv + axis * xf, vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 1.0));
        acc = acc + textureSample(src_texture, src_sampler, sample_uv) * w;
    }
    return acc / weight_sum;
}

// Composite vertex shader: emits the destination quad at
// `uniforms.dest_min_ndc..uniforms.dest_max_ndc` and maps it to
// `uniforms.uv_min..uniforms.uv_max` of the source texture. Uses the
// same canonical 6-vertex non-overlapping tiling as `vs_blur`. The
// SDF mask in the fragment shader still does corner clipping for
// rounded composites — but the geometry now visits every visible
// pixel exactly once, so premultiplied-alpha blending produces a
// single, clean composite (the previous oversized-triangle pattern
// caused a visible diagonal seam where the second triangle overlapped
// the first in the lower-right half of the visible quad).
@vertex
fn vs_composite(@builtin(vertex_index) vid: u32) -> VertexOutput {
    let quad = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv01 = quad[vid];
    let ndc = mix(uniforms.dest_min_ndc, uniforms.dest_max_ndc, uv01);
    var out: VertexOutput;
    // wgpu/winit uses Y-down screen; NDC is Y-up. Negate Y to keep the
    // composite right-side-up.
    out.clip_position = vec4<f32>(ndc.x, -ndc.y, 0.0, 1.0);
    // `uv01.y` runs down the dest from its top edge, and the scratch
    // texture's v runs down from its top row, so the sample needs no flip.
    // Flipping it here as well would draw every composite upside down
    // within its dest.
    out.uv = mix(uniforms.uv_min, uniforms.uv_max, uv01);
    // `dest_uv` interpolates from (0,0) at the dest rect's top-left to
    // (1,1) at the bottom-right. The fragment SDF uses it for rounded-
    // corner masking; values always sit in [0,1] now that the geometry
    // exactly tiles the visible quad.
    out.dest_uv = uv01;
    return out;
}

// Rounded-rect signed distance: negative inside, positive outside, zero
// on the boundary. Per-quadrant radius lookup matches the CSS order
// stored in `corner_radii_px`: x = top-left, y = top-right,
// z = bottom-right, w = bottom-left. `p` is in pixel-space relative to
// the rect's centre; `half_size` is half the rect's pixel extent.
fn rounded_rect_sdf(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>) -> f32 {
    var r: f32;
    if p.x < 0.0 {
        r = select(radii.w, radii.x, p.y < 0.0);
    } else {
        r = select(radii.z, radii.y, p.y < 0.0);
    }
    let q = abs(p) - half_size + vec2<f32>(r, r);
    return min(max(q.x, q.y), 0.0) + length(max(q, vec2<f32>(0.0, 0.0))) - r;
}

// How far `rounded_rect_sdf` changes across one pixel at `p`: the L1 norm
// of its gradient. On a straight edge the gradient is an axis, so 1. Across
// a corner's arc it is the arc's unit normal n, so n.x + n.y. A pixel's
// coverage is then the share of the pixel inside the shape, for a box
// filter: `clamp(0.5 - dist / width, 0, 1)`. A pixel whose centre lies
// half a pixel inside a straight edge is fully covered, and one half a
// pixel outside is not covered at all. Across an arc the ramp is linear
// over that width, the box filter's reach along the arc's normal.
fn rounded_rect_sdf_l1_gradient(p: vec2<f32>, half_size: vec2<f32>, radii: vec4<f32>) -> f32 {
    var r: f32;
    if p.x < 0.0 {
        r = select(radii.w, radii.x, p.y < 0.0);
    } else {
        r = select(radii.z, radii.y, p.y < 0.0);
    }
    let q = abs(p) - half_size + vec2<f32>(r, r);
    if q.x > 0.0 && q.y > 0.0 {
        let n = normalize(q);
        return n.x + n.y;
    }
    return 1.0;
}

@fragment
fn fs_composite(in: VertexOutput) -> @location(0) vec4<f32> {
    let sample = textureSample(src_texture, src_sampler, in.uv);

    // SDF mask: clip the blurred backdrop to the primitive's rounded
    // shape. Without this, the composite quad bleeds the blurred sample
    // past each corner radius (visible as a wedge protruding from the
    // pill's right edge in the OHLC overlay). For sharp rectangles
    // (group blur composite) `corner_radii_px == 0` and the SDF reduces
    // to a plain rect: a dest on whole pixels composites every pixel at
    // full coverage, and a dest between pixels covers an edge pixel whose
    // centre it holds by the share of that pixel on the dest's side of the
    // edge (at a corner pixel, the smaller of its two edges' shares). The
    // quad reaches no pixel whose centre lies outside the dest.
    let pixel_pos = in.dest_uv * uniforms.dest_size_px;
    let half_size = uniforms.dest_size_px * 0.5;
    let p = pixel_pos - half_size;
    let dist = rounded_rect_sdf(p, half_size, uniforms.corner_radii_px);
    // The analytic box filter, not `smoothstep` over `fwidth(dist)`: that
    // ramp dims every pixel along a pixel-aligned dest's straight edges to
    // 215/255 (about 0.843), and the diagonal neighbours of its corner
    // pixels to 244/255 (about 0.957), while fine derivatives leave the
    // corner pixels themselves undimmed.
    let aa = rounded_rect_sdf_l1_gradient(p, half_size, uniforms.corner_radii_px);
    let coverage = clamp(0.5 - dist / aa, 0.0, 1.0);

    return sample * coverage;
}
