// Quads: each QuadRec a rounded rect with a solid or linear-gradient fill
// and an optional inset border (variant 0), an analytically blurred outer
// shadow box (variant 1), or an inset shadow clipped inside the rounded
// rect (variant 2), under its row's transform. Variant 3 is reserved and
// draws nothing.
//
// The vertex shader puts the quad in a device-space frame. The quad is its
// rect under the row: a parallelogram whose sides run along the row's
// columns, perpendicular or not. Its radii, border, spread and blur are
// lengths along those columns: radii scale by the row's smaller column
// length, and so do the others unless the record is pixel-fixed. The frame
// is the quad's centre, each pair of sides' unit normal (x's sides run
// along the y column), and the half distance between each pair. A
// coordinate along a normal is a distance across those sides, so each
// straight edge's share below is exact under any row; a corner's, the
// product of two, is exact only where they meet square (under shear it is
// off by up to a quarter of the pixel at the corner). A row that shears
// shortens every length across by the sine of its columns' angle, as the
// quad's image under the row has it. Without shear the normals are the
// unit columns (to rounding) and the sine is 1.
//
// The fragment shader evaluates the shape at the pixel's centre, which
// @builtin(position) gives exactly. Five modes (plus QUAD_MODE_GRADIENT on
// rect modes):
// - Soft: the pixel's box filter (aa.wgsl). Along the straight sides it is
//   the product of the spans across the frame's two axes, exact for an
//   axis-aligned rect of any size, a sub-pixel one included. Past a
//   corner's arc centre it is the half-plane share at the rounded rect's
//   analytic distance, over the kernel of the distance's gradient (whose
//   L1 norm, n.x + n.y on the device's axes, is the AA width), capped by
//   the box's share: a shape under a pixel covers less than the half
//   plane. It depends on the position alone, so a quad moved by whole
//   pixels draws the same pixels moved; fwidth would not, since it differs
//   across the GPU's 2x2 quads.
// - Hard: a snapped quad without radii. Its edges are whole pixels and
//   the rasterizer's pixel-centre rule is its coverage; a border's inner
//   edge is tested the same way. A quad snaps only under a row of whole
//   quarter turns; under any other it is soft. Each corner's device
//   position snaps on its own, so quads that share an edge share no
//   pixel. A snapped quad keeps at least one pixel on each axis it spans,
//   so a hairline divider draws. Square snapped gradient strips stay on
//   this exact-run path.
// - Shadow: Evan Wallace's rounded-box shadow, an erf across and six
//   bands down: each band's exact Gaussian mass (erf at its edges) times
//   the box's mass across at the band's middle row, with the radii of
//   that row's half (top or bottom) and each side's own corner. A box
//   without radii is exact, whatever its size against sigma; four point
//   samples of the Gaussian were not, by about 1 % at the middle of a box
//   under six sigma tall. Six bands, not four, hold a corner whose radius
//   is many sigmas, where the reach across changes fastest within a band.
//   The pixel's box filter joins the blur as a Gaussian of the same
//   variance, which matters under a pixel of sigma.
//   Sigma under a quarter pixel draws the soft shape instead, which is
//   that box filter alone.
//   Outer shadows do not hollow their interior here because their record
//   holds no occluder bounds (standalone and translucent-face shadows draw
//   their middle; occluder hollowing waits for F-204).
// - Inset: variant 2, clipped strictly inside the rounded rect. Its inner
//   cutout is shifted by `offset` (unpacked from `border_bits` as two f16)
//   and shrunk by `spread`. Pixels strictly inside the untouched interior
//   beyond the shadow's reach early-out before evaluating either coverage
//   or the six-band erf. `sigma < 0.25` (including `sigma == 0`) draws a
//   crisp directional bevel catchlight (`max(outer - hole, 0.0)`), avoiding
//   double-AA edge fringes along coincident straight sides. Under
//   QUAD_INSET_MIRROR the record is a mirrored pair: a second cutout at
//   `-offset` with the same sigma and spread, in the colour of the
//   record's `border` word (`fill_end` here), composed over the first
//   before the one blend (QUAD_MODE_MIRROR).
//   A full quad draw that holds an inset shadow draws ten vertices a
//   record (vertices 4 to 13, `draw_hollow`). An inset on the device's
//   axes whose early-out takes a box of whole pixels draws the ring around
//   that box (quad_hole_box), so those pixels run no fragment: they drew
//   exact zero, which both blends leave as it was. Every other record
//   draws its 4-vertex strip and six vertices of no area.
// - Gradient (QUAD_MODE_GRADIENT on variant 0): interpolation of the two
//   linear premultiplied stops, so in linear light (CSS and most design
//   tools interpolate sRGB-encoded values: mid-gradient colours differ
//   slightly), along the 10-bit CSS linear-gradient angle (`0` up,
//   clockwise), dithered by about +-0.5 of an sRGB code with interleaved
//   gradient noise to break 8-bit dark-mode banding (quad_dither_gradient).
//
// Under a row that shears, a shadow is the row's image of the shape
// blurred in the frame of the row's unit columns. Across the sides (q
// below) that frame is shrunk by the sine, so the image is the shape there
// blurred by a Gaussian of sigma times the sine: the bands above evaluate
// it as they do without shear. The pixel's box filter is not: across the
// sides its two coordinates are correlated, and the bands take them as
// independent, which under a pixel of sigma at a sharp corner is off by
// up to about 15 levels (measured at 18 degrees, sigma 0.32 across).
//
// Two pipeline sets share these functions. The full one (vs_direct,
// vs_ordered, fs_quad) draws every quad. The slim one (vs_direct_slim,
// vs_ordered_slim, fs_quad_slim) draws the rects with a flat fill and the
// outer shadows, the paths the renderer had before inset shadows and
// gradients: QuadSlimOut is its varyings, 23 scalars to QuadOut's 30, and
// its fragment shader has neither the inset nor the gradient path, so it
// takes fewer registers and more quads run at once. A record gives the
// same pixels in either; the lists draw a run slim only when every record
// of it is (kui_records::Run::SLIM), and the slim vertex shader draws any
// other record as nothing. Both outputs' positions are @invariant: the two
// vertex shaders compute a quad's corners with the same expressions, and
// the qualifier keeps the compiler (Metal's fast math included) from
// computing them differently, so neighbouring slim and full draws
// rasterize the same edges.
//
// Under a row that shears, the spans across the two pairs of sides are
// both positive at pixels past an acute corner that the quad misses, and
// a shadow's bands reach along the slanted sides past its footprint. A
// pixel whose square misses the quad's device box (a shadow's: the box
// its footprint holds, and its own device box too when it is sharp) draws
// nothing; that keeps every drawn pixel inside the record's footprint, as
// for lines. A pixel-fixed shadow's footprint pads its box by its reach
// times the square root of 2, which holds any turn; under shear its
// corners reach further, up to twice, and the box cuts them.

const QUAD_SOFT: u32 = 0u;
const QUAD_HARD: u32 = 1u;
const QUAD_SHADOW: u32 = 2u;
// Soft, under a row that shears: drawn only inside the quad's device box.
const QUAD_SHEARED: u32 = 3u;
// Inset shadow (variant 2): clipped inside the rounded rect.
const QUAD_INSET: u32 = 4u;
const QUAD_MODE_MASK: u32 = 7u;
// Flag OR'd into `meta.x` when a variant-0 rect carries QUAD_GRADIENT.
const QUAD_MODE_GRADIENT: u32 = 8u;
// Flag OR'd into `meta.x` when a variant-2 inset shadow carries
// QUAD_INSET_MIRROR: a mirrored pair.
const QUAD_MODE_MIRROR: u32 = 16u;
// 2 * PI / 1024: one step of the 10-bit gradient angle.
const QUAD_GRADIENT_STEP: f32 = 0.006135923151542565;
// How far off a device axis a frame's unit axis may be and still snap.
const QUAD_AXIS_EPSILON: f32 = 1.0e-4;
// The largest cosine of the columns' angle taken as perpendicular: the
// sine is then exactly 1 (a turn's cross product is 1 only to rounding).
// It holds every pair of columns that snapping takes as on the device's
// axes (each within QUAD_AXIS_EPSILON of one), so whether a quad snaps
// does not hang on how the GPU rounds the unit columns. A quad off by it
// has lengths across under 4e-8 of themselves too long.
const QUAD_SHEAR_EPSILON: f32 = 2.5e-4;

struct QuadOut {
    @builtin(position) @invariant position: vec4<f32>,
    // Linear premultiplied start fill (or shadow colour), with the row's opacity.
    @location(0) @interpolate(flat) fill: vec4<f32>,
    // Rect: border colour. Shadow / sheared inset: device cut box half-size in
    // xy (else -1).
    @location(1) @interpolate(flat) border: vec4<f32>,
    // The centre, then the x sides' unit normal.
    @location(2) @interpolate(flat) frame: vec4<f32>,
    // The y sides' unit normal, then the half distances across.
    @location(3) @interpolate(flat) extent: vec4<f32>,
    // tl, tr, br, bl in device pixels.
    @location(4) @interpolate(flat) radii: vec4<f32>,
    // Rect: (border width, grad_vec.x, grad_vec.y, 0).
    // Outer shadow: (sigma, 0, 0, 0).
    // Inset shadow: (sigma, offset.x, offset.y, spread), all in frame units.
    @location(5) @interpolate(flat) params: vec4<f32>,
    // x: mode (low 3 bits) | QUAD_MODE_GRADIENT | QUAD_MODE_MIRROR; y:
    // clip_row or KUI_NO_CLIP.
    @location(6) @interpolate(flat) mode_clip: vec2<u32>,
    // Gradient end colour, or a mirrored inset pair's second colour (linear
    // premultiplied * opacity); 0 otherwise.
    @location(7) @interpolate(flat) fill_end: vec4<f32>,
}

// The slim pipelines' varyings: QuadOut's, less the words only gradients
// and inset shadows read.
struct QuadSlimOut {
    @builtin(position) @invariant position: vec4<f32>,
    @location(0) @interpolate(flat) fill: vec4<f32>,
    @location(1) @interpolate(flat) border: vec4<f32>,
    @location(2) @interpolate(flat) frame: vec4<f32>,
    @location(3) @interpolate(flat) extent: vec4<f32>,
    @location(4) @interpolate(flat) radii: vec4<f32>,
    // The border width, or the outer shadow's sigma.
    @location(5) @interpolate(flat) width: f32,
    // The mode (no flag bits) and the clip row, as in QuadOut.mode_clip.
    @location(6) @interpolate(flat) mode: u32,
    @location(7) @interpolate(flat) clip_row: u32,
}

// The slim varyings of `out`.
fn quad_slim(out: QuadOut) -> QuadSlimOut {
    var slim: QuadSlimOut;
    slim.position = out.position;
    slim.fill = out.fill;
    slim.border = out.border;
    slim.frame = out.frame;
    slim.extent = out.extent;
    slim.radii = out.radii;
    slim.width = out.params.x;
    slim.mode = out.mode_clip.x;
    slim.clip_row = out.mode_clip.y;
    return slim;
}

// The quad's pixels when it draws nothing: every corner on one point
// outside the target.
fn quad_nothing() -> QuadOut {
    var out: QuadOut;
    out.position = vec4(2.0, 2.0, 0.0, 1.0);
    return out;
}

// Whether a frame's unit axis lies on a device axis. With both axes on
// the device's and perpendicular (a sine of 1), the row is a whole number
// of quarter turns, the only rows a quad snaps under: under any other the
// device box is larger than the quad, and snapping it would grow it.
fn quad_on_axes(ux: vec2<f32>) -> bool {
    return min(abs(ux.x), abs(ux.y)) <= QUAD_AXIS_EPSILON;
}

@vertex
fn vs_direct(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> QuadOut {
    return quad_vertex(vertex, instance, false);
}

@vertex
fn vs_ordered(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> QuadOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return quad_nothing();
    }
    return quad_vertex(vertex, record, false);
}

@vertex
fn vs_direct_slim(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> QuadSlimOut {
    return quad_slim(quad_vertex(vertex, instance, true));
}

@vertex
fn vs_ordered_slim(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> QuadSlimOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return quad_slim(quad_nothing());
    }
    return quad_slim(quad_vertex(vertex, record, true));
}

// The device box of pixels an inset shadow's fragment skips whole (the
// untouched interior's early-out in quad_shade), snapped inward to whole
// pixels: its low corner in xy, its high one in zw, holding no pixel unless
// both are below. Its frame is the one fs_quad gets: `half`, `radii`,
// `sigma`, `offset` and `spread` in pixels across the sides, the sides'
// unit normals `nx` and `ny` (the unit columns: the row is on the device's
// axes, with no shear), and `centre`.
//
// Within the cutout's frame, a pixel more than `margin` (the early-out's)
// inside one pair of sides and more than `max(margin, r)` inside the
// other, r the cutout's largest corner radius, is more than `margin`
// inside the cutout: its distance's corner term is off (one side distance
// is past its corner's radius), so the distance is the larger side
// distance. That box gives up the radius on the short sides,
// or on the long ones when that keeps more. A mirrored pair takes both
// cutouts' boxes, a box at the centre smaller by the offset. Each pixel
// kept has its centre `slack` inside the box: 1/16 of a pixel for the
// fragment's rounding, plus, for a row off the axes by its rounding, how
// far its normals turn a pixel at the box's far edge.
fn quad_hole_box(
    centre: vec2<f32>,
    half: vec2<f32>,
    radii: vec4<f32>,
    sigma: f32,
    offset: vec2<f32>,
    spread: f32,
    mirror: bool,
    nx: vec2<f32>,
    ny: vec2<f32>,
) -> vec4<f32> {
    let margin = select(1.0, 4.0 * sqrt(sigma * sigma + 1.0 / 12.0) + 1.0, sigma >= 0.25);
    let hole_half = max(half - vec2(spread), vec2(0.0));
    let hole_radii = select(vec4(0.0), max(radii - vec4(spread), vec4(0.0)), radii > vec4(0.0));
    let largest = max(max(hole_radii.x, hole_radii.y), max(hole_radii.z, hole_radii.w));
    let keep = max(margin, clamp(largest, 0.0, min(hole_half.x, hole_half.y)));
    let tall = max(hole_half - vec2(margin, keep), vec2(0.0));
    let wide = max(hole_half - vec2(keep, margin), vec2(0.0));
    var box = select(wide, tall, tall.x * tall.y >= wide.x * wide.y);
    var at = offset;
    if mirror {
        box -= abs(offset);
        at = vec2(0.0);
    }
    if !(box.x > 0.0 && box.y > 0.0) {
        return vec4(0.0);
    }
    // To the device: a quarter turn swaps the axes.
    let dh = select(box, box.yx, abs(nx.x) < abs(nx.y));
    let dc = centre + nx * at.x + ny * at.y;
    let off_axes = min(abs(nx.x), abs(nx.y)) + min(abs(ny.x), abs(ny.y));
    let slack = vec2(1.0 / 16.0) + off_axes * (abs(dc - centre) + dh).yx;
    let lo = ceil(dc - dh + slack - vec2(0.5));
    let hi = floor(dc + dh - slack + vec2(0.5));
    return vec4(lo, hi);
}

// Corner `vertex` of quad `record`'s strip, clipped to its row's box. Each
// entry point passes `slim` as a constant, so the slim pipelines' vertex
// shader has no inset, gradient or inset-strip path; it draws such a
// record as nothing. Vertices 4 to 13 are the inset strip's (`draw_hollow`,
// full pipelines only): a record that is no inset shadow draws its corners
// and corner 3 again, then nothing past them, with no work.
fn quad_vertex(vertex: u32, record: u32, slim: bool) -> QuadOut {
    let quad = kui_quads[record];
    let variant = (quad.flags & QUAD_VARIANT_MASK) >> QUAD_VARIANT_SHIFT;
    if !slim && vertex >= 9u && variant != 2u {
        return quad_nothing();
    }
    let row = kui_rows[quad.row];
    let ex = row.affine[0];
    let ey = row.affine[1];
    let scale = vec2(length(ex), length(ey));
    let gradient = variant == 0u && (quad.flags & QUAD_GRADIENT) != 0u;
    if variant > 2u || (slim && (variant == 2u || gradient)) || !(scale.x > 0.0 && scale.y > 0.0) {
        return quad_nothing();
    }
    let ux = ex / scale.x;
    let uy = ey / scale.y;
    // The sine of the columns' angle (their cross product, signed by the
    // row's handedness): 1 for perpendicular columns, 0 for a row that
    // collapses the quad.
    let cross = ux.x * uy.y - ux.y * uy.x;
    let sine = select(abs(cross), 1.0, abs(dot(ux, uy)) <= QUAD_SHEAR_EPSILON);
    if !(sine > 0.0) {
        return quad_nothing();
    }
    let s = min(scale.x, scale.y);
    let pixel_fixed = (quad.flags & FLAG_PIXEL_FIXED) != 0u;
    let unit = select(s, 1.0, pixel_fixed);
    let lo = min(quad.rect.xy, quad.rect.zw);
    let hi = max(quad.rect.xy, quad.rect.zw);
    var centre = kui_to_device(row, (lo + hi) * 0.5);
    var half = (hi - lo) * 0.5 * scale;
    let tl_tr = unpack2x16float(quad.radii.x);
    let br_bl = unpack2x16float(quad.radii.y);
    var radii = max(vec4(tl_tr, br_bl), vec4(0.0)) * s;
    var width = 0.0;
    var mode = QUAD_SOFT;
    // A shadow's (or sheared inset's) device cut box: none.
    var shadow_box = vec2(-1.0);
    var inset_offset = vec2(0.0);
    var inset_spread = 0.0;
    let can_snap = (quad.flags & FLAG_SNAP) != 0u && sine == 1.0 && quad_on_axes(ux)
        && quad_on_axes(uy);
    // A rect or an inset shadow snaps; an outer shadow never does.
    if can_snap && variant != 1u {
        // Each corner's own device position, snapped: two quads of one row
        // that share an edge compute it with the same expression of the
        // same value, so they snap it to the same pixel edge and share no
        // pixel (the layering relies on it). The device box's half extents
        // (a quarter turn swaps the frame's axes) tell a hairline, and the
        // snapped box is turned back into the frame's.
        let ext = vec2(
            dot(half, abs(vec2(ux.x, uy.x))),
            dot(half, abs(vec2(ux.y, uy.y))),
        );
        let corner_lo = kui_to_device(row, lo);
        let corner_hi = kui_to_device(row, hi);
        var a = kui_snap(min(corner_lo, corner_hi));
        var b = kui_snap(max(corner_lo, corner_hi));
        // A hairline keeps one pixel: an axis the quad spans at all, however
        // thinly, snaps to at least the pixel its centre lies in.
        let thin = ext > vec2(0.0) & b <= a;
        a = select(a, floor(centre), thin);
        b = select(b, floor(centre) + vec2(1.0), thin);
        centre = (a + b) * 0.5;
        let snapped = (b - a) * 0.5;
        half = vec2(dot(snapped, abs(ux)), dot(snapped, abs(uy)));
    }
    if variant == 1u {
        let aux = unpack2x16float(quad.aux);
        let spread = aux.y * unit;
        if sine < 1.0 {
            // The box its footprint holds: the rect's mapped box, grown in
            // local units by the spread and three sigma (pixel-fixed: on
            // the device, by that reach times the square root of 2).
            let far = max(aux.y + 3.0 * abs(aux.x), 0.0);
            if pixel_fixed {
                shadow_box = abs(ux) * half.x + abs(uy) * half.y + vec2(far * 1.41421356);
            } else {
                let grown = half + far * scale;
                shadow_box = abs(ux) * grown.x + abs(uy) * grown.y;
            }
        }
        half = max(half + vec2(spread), vec2(0.0));
        radii = select(vec4(0.0), max(radii + vec4(spread), vec4(0.0)), radii > vec4(0.0));
        width = abs(aux.x) * unit;
        mode = QUAD_SHADOW;
    } else if !slim && variant == 2u {
        let aux = unpack2x16float(quad.aux);
        let off = unpack2x16float(quad.border_bits);
        inset_offset = off * select(scale, vec2(1.0), pixel_fixed);
        inset_spread = aux.y * unit;
        width = abs(aux.x) * unit;
        mode = QUAD_INSET;
    } else {
        let raw_w = bitcast<f32>(quad.border_bits);
        width = select(0.0, raw_w, raw_w > 0.0) * unit;
        if can_snap {
            if width > 0.0 {
                width = max(floor(width + 0.5), 1.0);
            }
            if all(radii == vec4(0.0)) {
                mode = QUAD_HARD;
            }
        }
    }
    if !(half.x > 0.0 && half.y > 0.0) {
        return quad_nothing();
    }
    // The device box the fragments are cut to under a row that shears: the
    // quad's, or a shadow's box. A shadow sharp across (the shape alone)
    // is also cut at its own device box, as a soft quad is: past its acute
    // corners both spans are positive.
    var cut = vec2(0.0);
    if sine < 1.0 {
        cut = abs(ux) * half.x + abs(uy) * half.y;
        if mode == QUAD_SHADOW {
            if width * sine < 0.25 {
                shadow_box = min(shadow_box, cut);
            }
            cut = shadow_box;
        } else if !slim && mode == QUAD_INSET {
            shadow_box = cut;
        }
    }
    // Into the frame: lengths across the sides.
    half *= sine;
    radii *= sine;
    width *= sine;
    inset_offset *= sine;
    inset_spread *= sine;
    if mode == QUAD_SOFT && sine < 1.0 {
        mode = QUAD_SHEARED;
    }
    // How far past the half distances the quad's pixels reach, across.
    var reach = 1.0;
    if mode == QUAD_SHADOW {
        reach = 3.0 * width + 1.0;
    } else if mode == QUAD_HARD {
        reach = 0.0;
    }
    // The strip's corners: a step of 1 across a pair of sides is a step
    // of 1 / sine along the other pair. Under shear that strip reaches
    // 1 / sine past the acute corners, where every pixel is cut. When the
    // cut box, a pixel larger, has the smaller area, the strip is that box:
    // a row whose columns near each other (a turn squashed flat) draws a
    // bounded strip, not a long thin one. The areas are compared without
    // dividing by the sine, which may be tiny, and a boxed strip's corners
    // never divide by it.
    let strip = half + vec2(reach);
    var boxed = false;
    if sine < 1.0 {
        boxed = (cut.x + 1.0) * (cut.y + 1.0) * sine < strip.x * strip.y;
    }
    // The inset strip (vertices 4 to 13). An inset shadow on the device's
    // axes whose hole box holds a pixel draws the ring around it, its
    // outer and inner corners in turn around the box: O0 I0 O1 I1 O2 I2 O3
    // I3 O0 I0, eight triangles. Any other record draws its four corners,
    // then corner 3 again (no area).
    // Each pair of sides' unit normal, pointing as its coordinate grows:
    // x's sides run along uy, y's along ux.
    let flip = select(1.0, -1.0, cross < 0.0);
    let nx = vec2(uy.y, -uy.x) * flip;
    let ny = vec2(-ux.y, ux.x) * flip;
    var z = vertex;
    var hole = vec4(0.0);
    var inner = false;
    // The hole is made on the device's axes only, and this guards pixels,
    // not only work: there the inner corners' clamp below keeps each
    // trapezoid of the ring convex. Under a turn the strip's edges slope;
    // a hole edge between the heights of two outer corners folds the
    // ring's triangles over each other, and band pixels beside the hole
    // box run three times (a translucent shade blends three times). A row
    // tilted inside QUAD_AXIS_EPSILON can fold by at most
    // 2 * epsilon * half-width pixels, which reaches a shaded pixel only
    // past a band about 5,000 px long.
    let on_axes = sine == 1.0 && quad_on_axes(ux) && quad_on_axes(uy);
    if !slim && vertex >= 4u {
        let k = vertex - 4u;
        z = min(k, 3u);
        // Whole pixels in float, with fractions to spare for the slack.
        let small = all(abs(centre) + vec2(max(strip.x, strip.y)) < vec2(32768.0));
        if mode == QUAD_INSET && on_axes && small {
            hole = quad_hole_box(
                centre,
                half,
                radii,
                width,
                inset_offset,
                inset_spread,
                (quad.flags & QUAD_INSET_MIRROR) != 0u,
                nx,
                ny,
            );
            if all(hole.xy < hole.zw) {
                // Around the box from corner (-, -); the 4-vertex strip's
                // order is (-, -) (+, -) (-, +) (+, +).
                let around = (k >> 1u) & 3u;
                z = around ^ (around >> 1u);
                inner = (k & 1u) == 1u;
            }
        }
    }
    let corner = vec2(f32(z & 1u), f32(z >> 1u)) * 2.0 - 1.0;
    var ext: vec2<f32>;
    var p: vec2<f32>;
    if boxed {
        ext = cut + vec2(1.0);
        p = centre + corner * ext;
    } else {
        let tx = ux / sine;
        let ty = uy / sine;
        ext = abs(tx) * strip.x + abs(ty) * strip.y;
        let offset = corner * strip;
        p = centre + tx * offset.x + ty * offset.y;
    }
    if kui_clip_misses(centre, ext, row.clip_box) {
        return quad_nothing();
    }
    // Which side of the centre the outer corner lies on, along each device
    // axis.
    let side = p - centre;
    if boxed || on_axes {
        p = kui_clip_clamp(p, row.clip_box);
    }
    if !slim && inner {
        // The hole box's corner on its outer corner's side, kept inside
        // the outer corners' box as the clip cut it: each trapezoid of the
        // ring is convex, and the ring and the box tile the strip.
        let a = kui_clip_clamp(centre - ux * strip.x - uy * strip.y, row.clip_box);
        let b = kui_clip_clamp(centre + ux * strip.x + uy * strip.y, row.clip_box);
        p = clamp(select(hole.xy, hole.zw, side > vec2(0.0)), min(a, b), max(a, b));
    }
    var out: QuadOut;
    out.position = kui_to_clip(p);
    let clip_row = kui_clip_row(centre, ext, row.clip_box, quad.row);
    out.fill = kui_paint(quad.fill, (quad.flags & FLAG_LIT0) != 0u) * row.opacity;
    out.fill_end = vec4(0.0);
    if mode == QUAD_SHADOW {
        out.border = vec4(shadow_box, 0.0, 0.0);
        out.params = vec4(width, 0.0, 0.0, 0.0);
    } else if !slim && mode == QUAD_INSET {
        out.border = vec4(shadow_box, 0.0, 0.0);
        out.params = vec4(width, inset_offset.x, inset_offset.y, inset_spread);
        if (quad.flags & QUAD_INSET_MIRROR) != 0u {
            out.fill_end = kui_paint(quad.border, (quad.flags & FLAG_LIT1) != 0u) * row.opacity;
            mode |= QUAD_MODE_MIRROR;
        }
    } else {
        out.border = kui_paint(quad.border, (quad.flags & FLAG_LIT1) != 0u) * row.opacity;
        if !slim && gradient {
            let turn = (quad.flags & QUAD_GRADIENT_ANGLE_MASK) >> QUAD_GRADIENT_ANGLE_SHIFT;
            let theta = f32(turn) * QUAD_GRADIENT_STEP;
            let g = vec2(sin(theta), -cos(theta));
            let span = 2.0 * (abs(g.x) * half.x + abs(g.y) * half.y);
            let gvec = select(vec2(0.0), g / span, span > 0.0);
            out.params = vec4(width, gvec.x, gvec.y, 0.0);
            out.fill_end =
                kui_paint(quad.aux, (quad.flags & QUAD_AUX_LITERAL) != 0u) * row.opacity;
            mode |= QUAD_MODE_GRADIENT;
        } else {
            out.params = vec4(width, 0.0, 0.0, 0.0);
        }
    }
    out.frame = vec4(centre, nx);
    out.extent = vec4(ny, half);
    out.radii = radii;
    out.mode_clip = vec2(mode, clip_row);
    return out;
}

// The radius of the corner whose quadrant `q` is in, clamped to the
// shorter half side.
fn quad_radius(q: vec2<f32>, half: vec2<f32>, radii: vec4<f32>) -> f32 {
    let top = select(radii.y, radii.x, q.x < 0.0);
    let bottom = select(radii.z, radii.w, q.x < 0.0);
    return clamp(select(bottom, top, q.y < 0.0), 0.0, min(half.x, half.y));
}

// The rounded rect's coverage at `q` (in the frame whose sides' unit
// normals on the device are `nx` and `ny`), with the radius of `q`'s
// corner. 0 for a rect with no area.
fn quad_cover(
    q: vec2<f32>,
    half: vec2<f32>,
    radius: f32,
    nx: vec2<f32>,
    ny: vec2<f32>,
) -> f32 {
    if !(half.x > 0.0 && half.y > 0.0) {
        return 0.0;
    }
    let r = clamp(radius, 0.0, min(half.x, half.y));
    let d = abs(q) - (half - vec2(r));
    let boxed =
        kui_box_span(q.x, -half.x, half.x, abs(nx)) * kui_box_span(q.y, -half.y, half.y, abs(ny));
    if r > 0.0 && d.x > 0.0 && d.y > 0.0 {
        // Past the arc's centre: the share inside the arc's tangent half
        // plane, at most the box's. The gradient points away from the
        // centre, in q's quadrant (select, not sign, which is 0 on an
        // axis). On the device it is n.x nx + n.y ny, of length 1 unless
        // the row shears; the share takes its kernel unnormalised, as the
        // distance is.
        let len = length(d);
        let n = d / len * select(vec2(-1.0), vec2(1.0), q >= vec2(0.0));
        return min(kui_box_cdf(r - len, abs(n.x * nx + n.y * ny)), boxed);
    }
    return boxed;
}

// Interleaved gradient noise in [0, 1) from pixel coordinates.
fn quad_ign(pos: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(floor(pos), vec2(0.06711056, 0.00583715))));
}

// The dither's noise, peak to peak, in sRGB units: +-0.475 of a code.
const QUAD_DITHER: f32 = 0.95 / 255.0;

// Dither a linear premultiplied gradient colour by about +-0.5 of an sRGB
// code, breaking 8-bit dark-mode banding while staying within one code of
// the undithered interpolation. The noise is added in linear light, scaled
// by the slope of the sRGB decode at the colour (linear per sRGB unit):
// 1 / 12.92 below the curve's knee and 2.275 c^0.583 above it, taken as
// max(1 / 12.92, 1.9 sqrt(c)), which is within -17 % and +38 % of it. So
// the noise is 0.39 to 0.66 of a code each way, never a whole one, for 3
// sqrt where converting to sRGB and back took 6 pow. Premultiplied, the
// straight colour's slope times alpha is max(a / 12.92, 1.9 sqrt(c a)): no
// divide. The clamp keeps the colour in [0, a], as clamping the straight
// colour to [0, 1] did.
fn quad_dither_gradient(c: vec4<f32>, pos: vec2<f32>) -> vec4<f32> {
    let d = (quad_ign(pos) - 0.5) * QUAD_DITHER;
    let slope = max(vec3(c.a * (1.0 / 12.92)), 1.9 * sqrt(c.rgb * c.a));
    return vec4(clamp(c.rgb + d * slope, vec3(0.0), vec3(c.a)), c.a);
}

// The error function, to about 5e-4 (Abramowitz and Stegun 7.1.27).
fn quad_erf(x: vec2<f32>) -> vec2<f32> {
    let s = sign(x);
    let a = abs(x);
    var y = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    y = y * y;
    return s - s / (y * y);
}

// As `quad_erf`, four at once.
fn quad_erf4(x: vec4<f32>) -> vec4<f32> {
    let s = sign(x);
    let a = abs(x);
    var y = 1.0 + (0.278393 + (0.230389 + 0.078108 * (a * a)) * a) * a;
    y = y * y;
    return s - s / (y * y);
}

// How far the box reaches along x at the row `y` from the centre, on a
// side whose corner has radius `corner`.
fn quad_shadow_reach(y: f32, corner: f32, half: vec2<f32>) -> f32 {
    let delta = min(half.y - corner - abs(y), 0.0);
    return half.x - corner + sqrt(max(0.0, corner * corner - delta * delta));
}

// The blurred box's mass across at `x`, for the row `y` from the centre,
// whose left and right corners have radii `left` and `right`.
fn quad_shadow_x(x: f32, y: f32, sigma: f32, left: f32, right: f32, half: vec2<f32>) -> f32 {
    let lo = quad_shadow_reach(y, left, half);
    let hi = quad_shadow_reach(y, right, half);
    let integral = 0.5 + 0.5 * quad_erf((x + vec2(-hi, lo)) * (sqrt(0.5) / sigma));
    return integral.y - integral.x;
}

// The shadow's coverage at `q`: the box blurred by a Gaussian of `blur`
// and by the pixel's own box filter, taken as a Gaussian of the box's
// variance (1/12) so the two add; integrated down over six bands within
// three sigma of `q`. `radii` are tl, tr, br, bl.
fn quad_shadow(q: vec2<f32>, half: vec2<f32>, blur: f32, radii: vec4<f32>) -> f32 {
    let sigma = sqrt(blur * blur + 1.0 / 12.0);
    let start = clamp(-3.0 * sigma, q.y - half.y, q.y + half.y);
    let end = clamp(3.0 * sigma, q.y - half.y, q.y + half.y);
    let step = (end - start) / 6.0;
    // The Gaussian's cumulative mass at the seven band edges, and each
    // band's share.
    let scale = sqrt(0.5) / sigma;
    var lower = quad_erf4((vec4(start) + step * vec4(0.0, 1.0, 2.0, 3.0)) * scale);
    var upper = quad_erf4(vec4(start + step * vec3(3.0, 4.0, 5.0), end) * scale);
    // Capture the > 3 sigma Gaussian tails when the box extends past the clamp
    // so an inset shadow's untouched interior reaches exact 1.0 (0.0 shadow)
    // with no 0.0027 residual seam against the early-out.
    if q.y - half.y < -3.0 * sigma {
        lower.x = -1.0;
    }
    if q.y + half.y > 3.0 * sigma {
        upper.w = 1.0;
    }
    let low = 0.5 * (lower.yzw - lower.xyz);
    let high = 0.5 * (upper.yzw - upper.xyz);
    let mass = array<f32, 6>(low.x, low.y, low.z, high.x, high.y, high.z);
    let most = vec2(min(half.x, half.y));
    var value = 0.0;
    for (var i = 0; i < 6; i++) {
        // The band's middle row, and its half's left and right corners.
        let row = q.y - (start + step * (f32(i) + 0.5));
        let corners = clamp(select(radii.wz, radii.xy, row < 0.0), vec2(0.0), most);
        value += quad_shadow_x(q.x, row, sigma, corners.x, corners.y, half) * mass[i];
    }
    return value;
}

// The signed distance from `qh`, a pixel in a cutout's frame, to the
// cutout's rounded edge: negative inside.
fn quad_hole_sdf(qh: vec2<f32>, hole_half: vec2<f32>, hole_radii: vec4<f32>) -> f32 {
    let r = quad_radius(qh, hole_half, hole_radii);
    let d = abs(qh) - (hole_half - vec2(r));
    return select(max(d.x, d.y), length(d), d.x > 0.0 && d.y > 0.0) - r;
}

// One inset shadow's coverage inside the outer coverage `outer`, at `qh`,
// the pixel in its cutout's frame: the outer shape less the cutout, crisp
// under a quarter pixel of sigma (a bevel catchlight) and blurred above.
fn quad_inset_cover(
    qh: vec2<f32>,
    hole_half: vec2<f32>,
    hole_radii: vec4<f32>,
    sigma: f32,
    nx: vec2<f32>,
    ny: vec2<f32>,
    outer: f32,
) -> f32 {
    if sigma < 0.25 {
        let hole = quad_cover(qh, hole_half, quad_radius(qh, hole_half, hole_radii), nx, ny);
        return max(outer - hole, 0.0);
    }
    let hole = quad_shadow(qh, hole_half, sigma, hole_radii);
    return outer * clamp(1.0 - hole, 0.0, 1.0);
}

@fragment
fn fs_quad(in: QuadOut) -> @location(0) vec4<f32> {
    return quad_shade(in) * kui_clip_share(in.position.xy, in.mode_clip.y);
}

@fragment
fn fs_quad_slim(in: QuadSlimOut) -> @location(0) vec4<f32> {
    return quad_shade_slim(in) * kui_clip_share(in.position.xy, in.clip_row);
}

// Whether the pixel at `p` from the centre misses the device box of half
// size `box`: its square lies past it.
fn quad_misses(p: vec2<f32>, box: vec2<f32>) -> bool {
    return any(abs(p) >= box + vec2(0.5));
}

// A pixel in a quad's frame: `p` from the centre on the device, `q` across
// the sides, the half distances, and the sides' unit normals.
struct QuadPixel {
    p: vec2<f32>,
    q: vec2<f32>,
    half: vec2<f32>,
    nx: vec2<f32>,
    ny: vec2<f32>,
}

// The pixel at `position` in the frame of `frame` and `extent` (QuadOut's).
fn quad_pixel(position: vec2<f32>, frame: vec4<f32>, extent: vec4<f32>) -> QuadPixel {
    var px: QuadPixel;
    px.nx = frame.zw;
    px.ny = extent.xy;
    px.half = extent.zw;
    px.p = position - frame.xy;
    px.q = vec2(dot(px.p, px.nx), dot(px.p, px.ny));
    return px;
}

// An outer shadow's premultiplied colour at the pixel: `fill` over its
// coverage of blur `sigma`, cut to the device box of half size `box` when
// that is not negative.
fn quad_shade_shadow(
    px: QuadPixel,
    fill: vec4<f32>,
    box: vec2<f32>,
    sigma: f32,
    radii: vec4<f32>,
) -> vec4<f32> {
    if box.x >= 0.0 && quad_misses(px.p, box) {
        return vec4(0.0);
    }
    if sigma < 0.25 {
        let radius = quad_radius(px.q, px.half, radii);
        return fill * quad_cover(px.q, px.half, radius, px.nx, px.ny);
    }
    return fill * quad_shadow(px.q, px.half, sigma, radii);
}

// A rect's premultiplied colour at the pixel in `mode` (soft, hard or
// sheared): `fill` (flat, or its gradient's at the pixel) inside a border
// of `width` in `border`'s colour.
fn quad_shade_rect(
    px: QuadPixel,
    fill: vec4<f32>,
    border: vec4<f32>,
    width: f32,
    radii: vec4<f32>,
    mode: u32,
) -> vec4<f32> {
    let q = px.q;
    let half = px.half;
    var outer = 1.0;
    var inner = 1.0;
    let inset = half - vec2(width);
    if mode == QUAD_HARD {
        if width <= 0.0 {
            return fill;
        }
        inner = select(0.0, 1.0, all(abs(q) < inset));
    } else {
        if mode == QUAD_SHEARED {
            // The device box: the unit columns are the normals turned
            // back, and a step across is 1 / sine along.
            let nx = px.nx;
            let ny = px.ny;
            let sine = abs(nx.x * ny.y - nx.y * ny.x);
            if quad_misses(px.p, (abs(ny.yx) * half.x + abs(nx.yx) * half.y) / sine) {
                return vec4(0.0);
            }
        }
        let radius = quad_radius(q, half, radii);
        outer = quad_cover(q, half, radius, px.nx, px.ny);
        if width <= 0.0 {
            return fill * outer;
        }
        let inner_radius = max(quad_radius(q, vec2(1.0e9), radii) - width, 0.0);
        inner = quad_cover(q, inset, inner_radius, px.nx, px.ny);
    }
    // The border over the fill, both premultiplied.
    let ring = max(outer - inner, 0.0);
    let edge = border * ring;
    return edge + fill * outer * (1.0 - edge.a);
}

// The slim pipelines' quad colour at the pixel, unclipped: quad_shade's
// for a rect with a flat fill or an outer shadow.
fn quad_shade_slim(in: QuadSlimOut) -> vec4<f32> {
    let px = quad_pixel(in.position.xy, in.frame, in.extent);
    if in.mode == QUAD_SHADOW {
        return quad_shade_shadow(px, in.fill, in.border.xy, in.width, in.radii);
    }
    return quad_shade_rect(px, in.fill, in.border, in.width, in.radii, in.mode);
}

// The quad's premultiplied colour at the pixel, unclipped.
fn quad_shade(in: QuadOut) -> vec4<f32> {
    let px = quad_pixel(in.position.xy, in.frame, in.extent);
    let nx = px.nx;
    let ny = px.ny;
    let half = px.half;
    let p = px.p;
    let q = px.q;
    let mode = in.mode_clip.x & QUAD_MODE_MASK;
    if mode == QUAD_SHADOW {
        return quad_shade_shadow(px, in.fill, in.border.xy, in.params.x, in.radii);
    }
    if mode == QUAD_INSET {
        if in.border.x >= 0.0 && quad_misses(p, in.border.xy) {
            return vec4(0.0);
        }
        let sigma = in.params.x;
        let offset = in.params.yz;
        let spread = in.params.w;
        let mirror = (in.mode_clip.x & QUAD_MODE_MIRROR) != 0u;
        let hole_half = max(half - vec2(spread), vec2(0.0));
        let hole_radii = select(
            vec4(0.0),
            max(in.radii - vec4(spread), vec4(0.0)),
            in.radii > vec4(0.0),
        );
        let has_hole = hole_half.x > 0.0 && hole_half.y > 0.0;
        // Untouched interior early-out: a shadow adds nothing (< 0.2 LSB) at
        // a pixel deeper than `margin` inside its own cutout, so its blur is
        // skipped there, and a pixel both shadows skip draws nothing.
        let margin = select(1.0, 4.0 * sqrt(sigma * sigma + 1.0 / 12.0) + 1.0, sigma >= 0.25);
        var skip_first = false;
        var skip_second = !mirror;
        if has_hole {
            // A mirrored pair first tests the cutout unshifted, its margin
            // grown by the offset's length: moving a cutout changes its
            // distance by at most that, so past it both cutouts are past
            // their margin, with one distance taken, not two.
            if mirror && quad_hole_sdf(q, hole_half, hole_radii) < -(margin + length(offset)) {
                return vec4(0.0);
            }
            skip_first = quad_hole_sdf(q - offset, hole_half, hole_radii) < -margin;
            if mirror {
                // The mirrored shadow's cutout sits at the negated offset.
                skip_second = quad_hole_sdf(q + offset, hole_half, hole_radii) < -margin;
            }
            if skip_first && skip_second {
                return vec4(0.0);
            }
        }
        let outer = quad_cover(q, half, quad_radius(q, half, in.radii), nx, ny);
        if outer <= 0.0 {
            return vec4(0.0);
        }
        var first = outer;
        var second = outer;
        if has_hole {
            first = 0.0;
            if !skip_first {
                first = quad_inset_cover(q - offset, hole_half, hole_radii, sigma, nx, ny, outer);
            }
            second = 0.0;
            if !skip_second {
                second = quad_inset_cover(q + offset, hole_half, hole_radii, sigma, nx, ny, outer);
            }
        }
        let shade = in.fill * first;
        if !mirror {
            return shade;
        }
        // The mirrored shadow over the first, both premultiplied: blended
        // once, it is the two records' blends in order.
        let over = in.fill_end * second;
        return over + shade * (1.0 - over.a);
    }
    var fill = in.fill;
    if (in.mode_clip.x & QUAD_MODE_GRADIENT) != 0u {
        let t = clamp(0.5 + dot(q, in.params.yz), 0.0, 1.0);
        fill = quad_dither_gradient(mix(in.fill, in.fill_end, t), in.position.xy);
    }
    return quad_shade_rect(px, fill, in.border, in.params.x, in.radii, mode);
}
