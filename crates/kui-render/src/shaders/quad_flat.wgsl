// Flat quads: each QuadRec's rect filled with its fill colour, under its
// row's transform, snapped to device pixels under FLAG_SNAP. Radii, borders
// and shadows (variant 1) come with the rounded-quad kind: a shadow quad
// draws nothing here.

struct QuadFlatOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) color: vec4<f32>,
}

@vertex
fn vs_direct(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> QuadFlatOut {
    let quad = kui_quads[fetch_index(instance)];
    var out: QuadFlatOut;
    if (quad.flags & QUAD_VARIANT_MASK) != 0u {
        // Every corner on one point outside the target: nothing drawn.
        out.position = vec4(2.0, 2.0, 0.0, 1.0);
        out.color = vec4(0.0);
        return out;
    }
    let row = kui_rows[quad.row];
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    var p = kui_to_device(row, mix(quad.rect.xy, quad.rect.zw, corner));
    if (quad.flags & FLAG_SNAP) != 0u {
        p = kui_snap(p);
    }
    out.position = kui_to_clip(p);
    out.color = kui_paint(quad.fill, (quad.flags & FLAG_LIT0) != 0u) * row.opacity;
    return out;
}

@fragment
fn fs_quad_flat(in: QuadFlatOut) -> @location(0) vec4<f32> {
    return in.color;
}
