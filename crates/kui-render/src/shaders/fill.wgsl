// The fill: one triangle over the whole target in the clear colour, with no
// blending, so each pixel it reaches takes the colour exactly. A damaged
// rect's scissor keeps it to the rect: the rect is then as a full redraw's
// clear leaves it, and its runs are drawn again over it.
// Built after kui_records::wgsl::PRELUDE_WGSL, for `kui_globals`.

// Vertex 0 at clip space's lower left corner, 1 a target's width past its
// right edge, 2 a target's height past its top edge: a triangle holding
// the target.
@vertex
fn vs_fill(@builtin(vertex_index) vertex: u32) -> @builtin(position) vec4<f32> {
    let x = f32((vertex << 1u) & 2u) * 2.0 - 1.0;
    let y = f32(vertex & 2u) * 2.0 - 1.0;
    return vec4(x, y, 0.0, 1.0);
}

@fragment
fn fs_fill() -> @location(0) vec4<f32> {
    return kui_globals.clear;
}
