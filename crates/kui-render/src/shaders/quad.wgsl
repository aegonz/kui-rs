// Quads: each QuadRec a rounded rect with a fill and an inset border
// (variant 0), or an analytically blurred shadow box (variant 1), under its
// row's transform. Variants 2 and 3 are reserved and draw nothing.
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
// @builtin(position) gives exactly. Three modes:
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
//   so a hairline divider draws.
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
    @builtin(position) position: vec4<f32>,
    // Linear premultiplied, with the row's opacity.
    @location(0) @interpolate(flat) fill: vec4<f32>,
    // A shadow's: its device box's half size, past the centre, under a
    // row that shears, else -1.
    @location(1) @interpolate(flat) border: vec4<f32>,
    // The centre, then the x sides' unit normal.
    @location(2) @interpolate(flat) frame: vec4<f32>,
    // The y sides' unit normal, then the half distances across.
    @location(3) @interpolate(flat) extent: vec4<f32>,
    // tl, tr, br, bl in device pixels.
    @location(4) @interpolate(flat) radii: vec4<f32>,
    // The border width (or the shadow's sigma), and the mode.
    @location(5) @interpolate(flat) width: f32,
    @location(6) @interpolate(flat) mode: u32,
    // The row whose clip box the strip crosses, or KUI_NO_CLIP.
    @location(7) @interpolate(flat) clip_row: u32,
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
    return quad_vertex(vertex, instance);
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
    return quad_vertex(vertex, record);
}

// Corner `vertex` of quad `record`'s strip, clipped to its row's box.
fn quad_vertex(vertex: u32, record: u32) -> QuadOut {
    let quad = kui_quads[record];
    let variant = (quad.flags & QUAD_VARIANT_MASK) >> QUAD_VARIANT_SHIFT;
    let row = kui_rows[quad.row];
    let ex = row.affine[0];
    let ey = row.affine[1];
    let scale = vec2(length(ex), length(ey));
    if variant > 1u || !(scale.x > 0.0 && scale.y > 0.0) {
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
    let unit = select(s, 1.0, (quad.flags & FLAG_PIXEL_FIXED) != 0u);
    let lo = min(quad.rect.xy, quad.rect.zw);
    let hi = max(quad.rect.xy, quad.rect.zw);
    var centre = kui_to_device(row, (lo + hi) * 0.5);
    var half = (hi - lo) * 0.5 * scale;
    let tl_tr = unpack2x16float(quad.radii.x);
    let br_bl = unpack2x16float(quad.radii.y);
    var radii = max(vec4(tl_tr, br_bl), vec4(0.0)) * s;
    var width = max(quad.border_w, 0.0) * unit;
    var mode = QUAD_SOFT;
    // A shadow's device box under a row that shears: none.
    var shadow_box = vec2(-1.0);
    if variant == 1u {
        let aux = unpack2x16float(quad.aux);
        let spread = aux.y * unit;
        if sine < 1.0 {
            // The box its footprint holds: the rect's mapped box, grown in
            // local units by the spread and three sigma (pixel-fixed: on
            // the device, by that reach times the square root of 2).
            let far = max(aux.y + 3.0 * abs(aux.x), 0.0);
            if (quad.flags & FLAG_PIXEL_FIXED) != 0u {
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
    } else if (quad.flags & FLAG_SNAP) != 0u && sine == 1.0 && quad_on_axes(ux)
        && quad_on_axes(uy) {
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
        if width > 0.0 {
            width = max(floor(width + 0.5), 1.0);
        }
        if all(radii == vec4(0.0)) {
            mode = QUAD_HARD;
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
        }
    }
    // Into the frame: lengths across the sides.
    half *= sine;
    radii *= sine;
    width *= sine;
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
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u)) * 2.0 - 1.0;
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
    if boxed || (sine == 1.0 && quad_on_axes(ux) && quad_on_axes(uy)) {
        p = kui_clip_clamp(p, row.clip_box);
    }
    var out: QuadOut;
    out.position = kui_to_clip(p);
    out.clip_row = kui_clip_row(centre, ext, row.clip_box, quad.row);
    out.fill = kui_paint(quad.fill, (quad.flags & FLAG_LIT0) != 0u) * row.opacity;
    if mode == QUAD_SHADOW {
        out.border = vec4(shadow_box, 0.0, 0.0);
    } else {
        out.border = kui_paint(quad.border, (quad.flags & FLAG_LIT1) != 0u) * row.opacity;
    }
    // Each pair of sides' unit normal, pointing as its coordinate grows:
    // x's sides run along uy, y's along ux.
    let flip = select(1.0, -1.0, cross < 0.0);
    out.frame = vec4(centre, vec2(uy.y, -uy.x) * flip);
    out.extent = vec4(vec2(-ux.y, ux.x) * flip, half);
    out.radii = radii;
    out.width = width;
    out.mode = mode;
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
    let lower = quad_erf4((vec4(start) + step * vec4(0.0, 1.0, 2.0, 3.0)) * scale);
    let upper = quad_erf4(vec4(start + step * vec3(3.0, 4.0, 5.0), end) * scale);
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

@fragment
fn fs_quad(in: QuadOut) -> @location(0) vec4<f32> {
    return quad_shade(in) * kui_clip_share(in.position.xy, in.clip_row);
}

// Whether the pixel at `p` from the centre misses the device box of half
// size `box`: its square lies past it.
fn quad_misses(p: vec2<f32>, box: vec2<f32>) -> bool {
    return any(abs(p) >= box + vec2(0.5));
}

// The quad's premultiplied colour at the pixel, unclipped.
fn quad_shade(in: QuadOut) -> vec4<f32> {
    let centre = in.frame.xy;
    let nx = in.frame.zw;
    let ny = in.extent.xy;
    let half = in.extent.zw;
    let p = in.position.xy - centre;
    let q = vec2(dot(p, nx), dot(p, ny));
    if in.mode == QUAD_SHADOW {
        if in.border.x >= 0.0 && quad_misses(p, in.border.xy) {
            return vec4(0.0);
        }
        if in.width < 0.25 {
            return in.fill * quad_cover(q, half, quad_radius(q, half, in.radii), nx, ny);
        }
        return in.fill * quad_shadow(q, half, in.width, in.radii);
    }
    var outer = 1.0;
    var inner = 1.0;
    let inset = half - vec2(in.width);
    if in.mode == QUAD_HARD {
        if in.width <= 0.0 {
            return in.fill;
        }
        inner = select(0.0, 1.0, all(abs(q) < inset));
    } else {
        if in.mode == QUAD_SHEARED {
            // The device box: the unit columns are the normals turned
            // back, and a step across is 1 / sine along.
            let sine = abs(nx.x * ny.y - nx.y * ny.x);
            if quad_misses(p, (abs(ny.yx) * half.x + abs(nx.yx) * half.y) / sine) {
                return vec4(0.0);
            }
        }
        let radius = quad_radius(q, half, in.radii);
        outer = quad_cover(q, half, radius, nx, ny);
        if in.width <= 0.0 {
            return in.fill * outer;
        }
        let inner_radius = max(quad_radius(q, vec2(1.0e9), in.radii) - in.width, 0.0);
        inner = quad_cover(q, inset, inner_radius, nx, ny);
    }
    // The border over the fill, both premultiplied.
    let ring = max(outer - inner, 0.0);
    let border = in.border * ring;
    return border + in.fill * outer * (1.0 - border.a);
}
