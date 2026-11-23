// The composite: a window's layers put on its drawable; today one, the
// retained target. Built after kui_records::wgsl::COMPOSITE_WGSL, for
// `kui_composite_source`.

// Vertex 0 at clip space's lower left corner, 1 a drawable's width past its
// right edge, 2 a drawable's height past its top edge: a triangle holding
// the drawable. Each draw's scissor keeps it to its pixels.
fn whole_drawable(vertex: u32) -> vec4<f32> {
    let x = f32((vertex << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vertex & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

@vertex
fn vs_composite(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    return whole_drawable(vertex);
}

// A pixel takes the texel at its own integer coordinates: its centre's
// position, truncated. No sampler, no filtering, no blend: the texel's
// sRGB bytes are decoded here and encoded again by the drawable's store.
// The scissor keeps every pixel inside the target, so no texel is read
// out of range.
@fragment
fn fs_composite(@builtin(position) at: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(kui_composite_source, vec2<u32>(at.xy), 0);
}
