// Glyphs: each GlyphRec one glyph's coverage raster, read from the glyph
// heap where its slot's entry says, tinted by its paint, under its row's
// transform.
//
// A record draws nothing when its slot index is past the slot table, its
// generation is not the entry's or is 0 (an assignment whose raster is not
// resident), the entry is not coverage, the raster is empty, or its block
// would pass the heap's end.
//
// Two paths, chosen per record by its row's linear part:
// - Normal: the part is the window's scale times the identity (to a part
//   in 10^5), the row of a glyph laid out at the scale it was rasterized
//   at. The glyph's whole device pixel plus the raster's bearing gives the
//   raster's top-left corner. The whole pixel is the one the raster key's
//   subpixel bin was taken from, on each axis (glyph_whole: cosmic-text's
//   rule, kui-types' `subpixel_split`; the quarter-pixel shift is in the
//   raster), or with SNAP the nearest pixel edge. The
//   corner is whole, so the strip is the raster, w × h device pixels, and
//   each pixel reads the one texel it lies on: floor(pixel centre −
//   corner), from the flat corner, so clamping the strip to a clip moves
//   no texel. The origin is computed again here through the row, so an
//   origin within a rounding error of a bin's far edge (k + 7/8) can fall
//   to the other whole pixel than its key's; one at a bin's centre is 1/8
//   from every edge.
// - Transformed: any other part (a zoom, a turn). The raster maps through
//   the part over the scale. Only the pixels whose centres map back inside
//   the raster's box are drawn, so a glyph stays inside its run's
//   footprint at any zoom (the bounds paint gives are the rasters' boxes);
//   each filters four texels bilinearly, texels past the raster reading 0.
//   Its origin is not snapped.
//
// The rasterizer snaps a strip's corners to its subpixel grid, which can
// move an edge that lies a hair past a pixel centre back onto it, and so
// drop a column or a row the raster's box holds. A transformed strip
// therefore reaches GLYPH_MARGIN past the raster's box across each edge;
// the box test leaves those pixels empty. A normal strip's corners are
// whole pixels, which the grid holds exactly.
//
// Coverage is one byte a pixel, four to a heap word, low byte first; the
// colour is the paint, linear and premultiplied, times the row's opacity,
// the coverage and the pixel's share inside the row's clip.

const GLYPH_NORMAL: u32 = 0u;
const GLYPH_TRANSFORMED: u32 = 1u;
// The colour pipeline's `raster.w`: the path in bit 0 (GLYPH_NORMAL or
// GLYPH_TRANSFORMED), and GLYPH_RGBA in bit 1 for an RGBA raster.
const GLYPH_PATH: u32 = 1u;
const GLYPH_RGBA: u32 = 2u;
// How far a row's linear part may be from the scale times the identity,
// relative to the scale, and still draw texel for pixel.
const GLYPH_SCALE_EPSILON: f32 = 1.0e-5;
// How far off a device axis an axis may be, relative to its length, and
// still clamp to the clip.
const GLYPH_AXIS_EPSILON: f32 = 1.0e-4;
// How far a transformed strip reaches past the raster's box, device
// pixels: past half the coarsest subpixel step a rasterizer may use
// (1/16).
const GLYPH_MARGIN: f32 = 0.125;
// The largest a transformed part's terms and its inverse's may be; past
// it the glyph draws nothing (a length's square stays finite).
const GLYPH_FINITE: f32 = 1.0e18;

struct GlyphOut {
    @builtin(position) position: vec4<f32>,
    // Linear premultiplied, with the row's opacity.
    @location(0) @interpolate(flat) color: vec4<f32>,
    // The raster's top-left corner in device pixels.
    @location(1) @interpolate(flat) corner: vec2<f32>,
    // The raster's heap byte offset, w, h, and the path.
    @location(2) @interpolate(flat) raster: vec4<u32>,
    // The transformed path's map from device pixels to texels, by columns.
    @location(3) @interpolate(flat) inverse: vec4<f32>,
    // The row whose clip box the strip crosses, or KUI_NO_CLIP.
    @location(4) @interpolate(flat) clip_row: u32,
}

// The glyph's pixels when it draws nothing: every corner on one point
// outside the target.
fn glyph_nothing() -> GlyphOut {
    var out: GlyphOut;
    out.position = vec4(2.0, 2.0, 0.0, 1.0);
    return out;
}

// The whole pixel a coordinate's subpixel bin was taken from: kui-types'
// `subpixel_split`, step for step. It rounds to the nearest quarter, ties
// away from zero, so a fraction of 7/8 and above carries into the next
// pixel, and a negative coordinate mirrors it (-0.125 is bin 3 of pixel
// -1), then floors the quarters by four. Every step is exact, so no
// contraction of float steps changes it; floor(v + 1/8) rounds in its
// addition and takes -0.125 to pixel 0. From 2^23 up every float is
// whole, and NaN and the infinities stay as they are (so a NaN origin
// draws nothing, not a glyph at pixel 0): read from the exponent's bits,
// which fast math cannot assume away, and keeping the quarters inside i32.
fn glyph_whole(v: f32) -> f32 {
    if ((bitcast<u32>(v) >> 23u) & 0xffu) >= 150u {
        return v;
    }
    let a = abs(v) * 4.0;
    let f = floor(a);
    var q = i32(f);
    if a - f >= 0.5 {
        q += 1;
    }
    if v < 0.0 {
        q = -q;
    }
    return f32(q >> 2u);
}

// Whether a row's columns `ex` and `ey` are `scale` times the identity's.
fn glyph_on_scale(ex: vec2<f32>, ey: vec2<f32>, scale: vec2<f32>) -> bool {
    let tolerance = abs(scale) * GLYPH_SCALE_EPSILON;
    return abs(ex.x - scale.x) <= tolerance.x && abs(ex.y) <= tolerance.x
        && abs(ey.x) <= tolerance.y && abs(ey.y - scale.y) <= tolerance.y;
}

// Whether the axis `v` lies on a device axis.
fn glyph_on_axes(v: vec2<f32>) -> bool {
    return min(abs(v.x), abs(v.y)) <= GLYPH_AXIS_EPSILON * max(abs(v.x), abs(v.y));
}

@vertex
fn vs_direct(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> GlyphOut {
    return glyph_vertex(vertex, instance);
}

@vertex
fn vs_ordered(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> GlyphOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return glyph_nothing();
    }
    return glyph_vertex(vertex, record);
}

// Corner `vertex` of glyph `record`'s strip, clipped to its row's box.
// `glyph_vertex_color` repeats it for the colour pipeline: change the two
// together.
fn glyph_vertex(vertex: u32, record: u32) -> GlyphOut {
    let glyph = kui_glyphs[record];
    let index = glyph.slot & SLOT_REF_INDEX_MASK;
    let generation = glyph.slot >> SLOT_REF_GENERATION_SHIFT;
    if index >= arrayLength(&kui_slots) {
        return glyph_nothing();
    }
    let entry = kui_slots[index];
    let held = entry.info & SLOT_ENTRY_GENERATION_MASK;
    let format = (entry.info & SLOT_ENTRY_FORMAT_MASK) >> SLOT_ENTRY_FORMAT_SHIFT;
    let w = entry.size & 0xffffu;
    let h = entry.size >> 16u;
    if held == 0u || held != generation || format != SLOT_ENTRY_FORMAT_COVERAGE || w == 0u
        || h == 0u {
        return glyph_nothing();
    }
    // w × h fits in a u32 (both are 16 bits).
    let heap = arrayLength(&kui_glyph_heap) * 4u;
    let bytes = w * h;
    if bytes > heap || entry.location > heap - bytes {
        return glyph_nothing();
    }
    let row = kui_rows[glyph.row];
    let ex = row.affine[0];
    let ey = row.affine[1];
    let scale = kui_globals.scale;
    // The bearing's two i16 halves, sign-extended.
    let bearing = vec2(
        f32(bitcast<i32>(entry.aux << 16u) >> 16u),
        f32(bitcast<i32>(entry.aux) >> 16u),
    );
    let size = vec2(f32(w), f32(h));
    let unit = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    var origin = kui_to_device(row, glyph.origin);
    var out: GlyphOut;
    var p: vec2<f32>;
    var centre: vec2<f32>;
    var ext: vec2<f32>;
    var on_axes = true;
    if glyph_on_scale(ex, ey, scale) {
        if (glyph.flags & FLAG_SNAP) != 0u {
            origin = kui_snap(origin);
        } else {
            origin = vec2(glyph_whole(origin.x), glyph_whole(origin.y));
        }
        let corner = origin + bearing;
        out.corner = corner;
        out.raster = vec4(entry.location, w, h, GLYPH_NORMAL);
        ext = size * 0.5;
        centre = corner + ext;
        p = corner + unit * size;
    } else {
        // Device pixels per texel along each texel axis.
        let mx = ex / scale.x;
        let my = ey / scale.y;
        let det = mx.x * my.y - my.x * mx.y;
        let inverse = vec4(my.y, -mx.y, -my.x, mx.x) / det;
        // A singular part, a non-finite one, or one so near singular that
        // its inverse passes GLYPH_FINITE draws nothing (NaN fails every
        // test here).
        let finite = vec4(GLYPH_FINITE);
        if !(abs(det) > 0.0) || !all(abs(inverse) < finite) || !all(abs(vec4(mx, my)) < finite) {
            return glyph_nothing();
        }
        let corner = origin + mx * bearing.x + my * bearing.y;
        out.corner = corner;
        out.raster = vec4(entry.location, w, h, GLYPH_TRANSFORMED);
        out.inverse = inverse;
        // GLYPH_MARGIN across each edge, in texels: the edges along `my`
        // lie |det| / |my| device pixels apart per texel of x, and
        // |my| / |det| is the length of the inverse's first row.
        let grow = GLYPH_MARGIN * vec2(length(inverse.xz), length(inverse.yw));
        let t = unit * (size + 2.0 * grow) - grow;
        p = corner + mx * t.x + my * t.y;
        let half = size * 0.5;
        centre = corner + mx * half.x + my * half.y;
        ext = abs(mx) * half.x + abs(my) * half.y;
        on_axes = glyph_on_axes(mx) && glyph_on_axes(my);
    }
    if kui_clip_misses(centre, ext, row.clip_box) {
        return glyph_nothing();
    }
    if on_axes {
        p = kui_clip_clamp(p, row.clip_box);
    }
    out.position = kui_to_clip(p);
    out.clip_row = kui_clip_row(centre, ext, row.clip_box, glyph.row);
    out.color = kui_paint(glyph.color, (glyph.flags & FLAG_LIT0) != 0u) * row.opacity;
    return out;
}

// Texel `t`'s coverage in the raster at `raster.x`, `raster.y` × `raster.z`
// texels: 0 outside it.
fn glyph_texel(raster: vec4<u32>, t: vec2<i32>) -> f32 {
    if any(t < vec2(0)) || t.x >= i32(raster.y) || t.y >= i32(raster.z) {
        return 0.0;
    }
    let at = raster.x + u32(t.y) * raster.y + u32(t.x);
    let word = kui_glyph_heap[at >> 2u];
    return f32((word >> ((at & 3u) * 8u)) & 0xffu) / 255.0;
}

// The raster's coverage at the pixel.
fn glyph_cover(in: GlyphOut) -> f32 {
    let d = in.position.xy - in.corner;
    if in.raster.w == GLYPH_NORMAL {
        return glyph_texel(in.raster, vec2<i32>(floor(d)));
    }
    // In texels from the raster's top-left corner: nothing outside its box
    // (written so that NaN is outside).
    let q = in.inverse.xy * d.x + in.inverse.zw * d.y;
    if !(all(q >= vec2(0.0)) && q.x < f32(in.raster.y) && q.y < f32(in.raster.z)) {
        return 0.0;
    }
    // From the first texel's centre.
    let r = q - vec2(0.5);
    let base = floor(r);
    let f = r - base;
    let t = vec2<i32>(base);
    let top = mix(glyph_texel(in.raster, t), glyph_texel(in.raster, t + vec2(1, 0)), f.x);
    let bottom = mix(
        glyph_texel(in.raster, t + vec2(0, 1)),
        glyph_texel(in.raster, t + vec2(1, 1)),
        f.x,
    );
    return mix(top, bottom, f.y);
}

@fragment
fn fs_glyph(in: GlyphOut) -> @location(0) vec4<f32> {
    return in.color * glyph_cover(in) * kui_clip_share(in.position.xy, in.clip_row);
}

// The colour pipeline (1.13b B2): the same records, an RGBA raster drawn as
// well as a coverage one. The plain pipeline above draws nothing for an
// RGBA entry, so a run drawn with the wrong one shows a blank glyph, never
// garbage.
//
// An RGBA raster is one heap word a texel, R G B A from the low byte,
// straight alpha, sRGB-encoded, its block word-aligned. Its colour is its
// own: the paint's RGB is ignored, its alpha and the row's opacity and
// clip share fade it. A coverage raster draws as the plain pipeline draws
// it.

@vertex
fn vs_direct_color(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> GlyphOut {
    return glyph_vertex_color(vertex, instance);
}

@vertex
fn vs_ordered_color(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> GlyphOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return glyph_nothing();
    }
    return glyph_vertex_color(vertex, record);
}

// `glyph_vertex` for the colour pipeline: an RGBA entry draws too, its
// block checked at four bytes a texel, its colour the paint's alpha. A
// copy, so the plain pipeline's code stays as it was measured: change the
// two together.
fn glyph_vertex_color(vertex: u32, record: u32) -> GlyphOut {
    let glyph = kui_glyphs[record];
    let index = glyph.slot & SLOT_REF_INDEX_MASK;
    let generation = glyph.slot >> SLOT_REF_GENERATION_SHIFT;
    if index >= arrayLength(&kui_slots) {
        return glyph_nothing();
    }
    let entry = kui_slots[index];
    let held = entry.info & SLOT_ENTRY_GENERATION_MASK;
    let format = (entry.info & SLOT_ENTRY_FORMAT_MASK) >> SLOT_ENTRY_FORMAT_SHIFT;
    let w = entry.size & 0xffffu;
    let h = entry.size >> 16u;
    if held == 0u || held != generation || w == 0u || h == 0u {
        return glyph_nothing();
    }
    // w × h fits in a u32 (both are 16 bits); four times it may not, so an
    // RGBA raster's texels are checked against a quarter of the heap first.
    let heap = arrayLength(&kui_glyph_heap) * 4u;
    let texels = w * h;
    var bytes = texels;
    var rgba = 0u;
    if format == SLOT_ENTRY_FORMAT_RGBA8 {
        if texels > heap / 4u || (entry.location & 3u) != 0u {
            return glyph_nothing();
        }
        bytes = texels * 4u;
        rgba = GLYPH_RGBA;
    } else if format != SLOT_ENTRY_FORMAT_COVERAGE {
        return glyph_nothing();
    }
    if bytes > heap || entry.location > heap - bytes {
        return glyph_nothing();
    }
    let row = kui_rows[glyph.row];
    let ex = row.affine[0];
    let ey = row.affine[1];
    let scale = kui_globals.scale;
    // The bearing's two i16 halves, sign-extended.
    let bearing = vec2(
        f32(bitcast<i32>(entry.aux << 16u) >> 16u),
        f32(bitcast<i32>(entry.aux) >> 16u),
    );
    let size = vec2(f32(w), f32(h));
    let unit = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    var origin = kui_to_device(row, glyph.origin);
    var out: GlyphOut;
    var p: vec2<f32>;
    var centre: vec2<f32>;
    var ext: vec2<f32>;
    var on_axes = true;
    if glyph_on_scale(ex, ey, scale) {
        if (glyph.flags & FLAG_SNAP) != 0u {
            origin = kui_snap(origin);
        } else {
            origin = vec2(glyph_whole(origin.x), glyph_whole(origin.y));
        }
        let corner = origin + bearing;
        out.corner = corner;
        out.raster = vec4(entry.location, w, h, GLYPH_NORMAL | rgba);
        ext = size * 0.5;
        centre = corner + ext;
        p = corner + unit * size;
    } else {
        // Device pixels per texel along each texel axis.
        let mx = ex / scale.x;
        let my = ey / scale.y;
        let det = mx.x * my.y - my.x * mx.y;
        let inverse = vec4(my.y, -mx.y, -my.x, mx.x) / det;
        let finite = vec4(GLYPH_FINITE);
        if !(abs(det) > 0.0) || !all(abs(inverse) < finite) || !all(abs(vec4(mx, my)) < finite) {
            return glyph_nothing();
        }
        let corner = origin + mx * bearing.x + my * bearing.y;
        out.corner = corner;
        out.raster = vec4(entry.location, w, h, GLYPH_TRANSFORMED | rgba);
        out.inverse = inverse;
        let grow = GLYPH_MARGIN * vec2(length(inverse.xz), length(inverse.yw));
        let t = unit * (size + 2.0 * grow) - grow;
        p = corner + mx * t.x + my * t.y;
        let half = size * 0.5;
        centre = corner + mx * half.x + my * half.y;
        ext = abs(mx) * half.x + abs(my) * half.y;
        on_axes = glyph_on_axes(mx) && glyph_on_axes(my);
    }
    if kui_clip_misses(centre, ext, row.clip_box) {
        return glyph_nothing();
    }
    if on_axes {
        p = kui_clip_clamp(p, row.clip_box);
    }
    out.position = kui_to_clip(p);
    out.clip_row = kui_clip_row(centre, ext, row.clip_box, glyph.row);
    let paint = kui_paint(glyph.color, (glyph.flags & FLAG_LIT0) != 0u) * row.opacity;
    out.color = select(paint, vec4(paint.a), rgba != 0u);
    return out;
}

// Texel `t` of the RGBA raster at `raster.x`, `raster.y` × `raster.z`
// texels, linear and premultiplied: 0 outside it. Decoded before any
// filter, as `kui_paint` decodes a literal colour.
fn glyph_rgba_texel(raster: vec4<u32>, t: vec2<i32>) -> vec4<f32> {
    if any(t < vec2(0)) || t.x >= i32(raster.y) || t.y >= i32(raster.z) {
        return vec4(0.0);
    }
    let word = kui_glyph_heap[(raster.x >> 2u) + u32(t.y) * raster.y + u32(t.x)];
    let c = unpack4x8unorm(word);
    return vec4(kui_srgb_to_linear(c.rgb) * c.a, c.a);
}

// The RGBA raster's colour at the pixel: `glyph_cover` for four channels.
fn glyph_rgba(in: GlyphOut) -> vec4<f32> {
    let d = in.position.xy - in.corner;
    if (in.raster.w & GLYPH_PATH) == GLYPH_NORMAL {
        return glyph_rgba_texel(in.raster, vec2<i32>(floor(d)));
    }
    let q = in.inverse.xy * d.x + in.inverse.zw * d.y;
    if !(all(q >= vec2(0.0)) && q.x < f32(in.raster.y) && q.y < f32(in.raster.z)) {
        return vec4(0.0);
    }
    let r = q - vec2(0.5);
    let base = floor(r);
    let f = r - base;
    let t = vec2<i32>(base);
    let top = mix(glyph_rgba_texel(in.raster, t), glyph_rgba_texel(in.raster, t + vec2(1, 0)), f.x);
    let bottom = mix(
        glyph_rgba_texel(in.raster, t + vec2(0, 1)),
        glyph_rgba_texel(in.raster, t + vec2(1, 1)),
        f.x,
    );
    return mix(top, bottom, f.y);
}

@fragment
fn fs_glyph_color(in: GlyphOut) -> @location(0) vec4<f32> {
    let share = kui_clip_share(in.position.xy, in.clip_row);
    if (in.raster.w & GLYPH_RGBA) == 0u {
        return in.color * glyph_cover(in) * share;
    }
    return in.color * glyph_rgba(in) * share;
}
