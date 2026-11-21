// Quads: each QuadRec a rounded rect with a fill and an inset border
// (variant 0), or an analytically blurred shadow box (variant 1), under its
// row's transform. Variants 2 and 3 are reserved and draw nothing.
//
// The vertex shader puts the quad in a device-space frame: its centre, its
// unit axes (the row's columns, taken as perpendicular: paint never makes
// a row that shears), its half size along them, and corner radii and a
// border width in device pixels. Radii scale by the row's smaller axis
// scale, and so does the border unless the record is pixel-fixed.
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

const QUAD_SOFT: u32 = 0u;
const QUAD_HARD: u32 = 1u;
const QUAD_SHADOW: u32 = 2u;
// How far off a device axis a frame's unit axis may be and still snap.
const QUAD_AXIS_EPSILON: f32 = 1.0e-4;

struct QuadOut {
    @builtin(position) position: vec4<f32>,
    // Linear premultiplied, with the row's opacity.
    @location(0) @interpolate(flat) fill: vec4<f32>,
    @location(1) @interpolate(flat) border: vec4<f32>,
    // The centre, then the unit x axis.
    @location(2) @interpolate(flat) frame: vec4<f32>,
    // The unit y axis, then the half size.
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

// Whether a frame's x axis lies on a device axis: the row is a whole
// number of quarter turns, the only rows a quad snaps under. Under any
// other turn the device box is larger than the quad, and snapping it
// would grow the quad.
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
    // How far past the half size the quad's pixels reach.
    var reach = 1.0;
    if variant == 1u {
        let aux = unpack2x16float(quad.aux);
        let spread = aux.y * unit;
        half = max(half + vec2(spread), vec2(0.0));
        radii = select(vec4(0.0), max(radii + vec4(spread), vec4(0.0)), radii > vec4(0.0));
        width = abs(aux.x) * unit;
        mode = QUAD_SHADOW;
        reach = 3.0 * width + 1.0;
    } else if (quad.flags & FLAG_SNAP) != 0u && quad_on_axes(ux) {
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
            reach = 0.0;
        }
    }
    if !(half.x > 0.0 && half.y > 0.0) {
        return quad_nothing();
    }
    let strip = half + vec2(reach);
    let ext = abs(ux) * strip.x + abs(uy) * strip.y;
    if kui_clip_misses(centre, ext, row.clip_box) {
        return quad_nothing();
    }
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u)) * 2.0 - 1.0;
    let offset = corner * strip;
    var p = centre + ux * offset.x + uy * offset.y;
    if quad_on_axes(ux) && quad_on_axes(uy) {
        p = kui_clip_clamp(p, row.clip_box);
    }
    var out: QuadOut;
    out.position = kui_to_clip(p);
    out.clip_row = kui_clip_row(centre, ext, row.clip_box, quad.row);
    out.fill = kui_paint(quad.fill, (quad.flags & FLAG_LIT0) != 0u) * row.opacity;
    out.border = kui_paint(quad.border, (quad.flags & FLAG_LIT1) != 0u) * row.opacity;
    out.frame = vec4(centre, ux);
    out.extent = vec4(uy, half);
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

// The rounded rect's coverage at `q` (in the frame whose unit axes on the
// device are `ux` and `uy`), with the radius of `q`'s corner. 0 for a rect
// with no area.
fn quad_cover(
    q: vec2<f32>,
    half: vec2<f32>,
    radius: f32,
    ux: vec2<f32>,
    uy: vec2<f32>,
) -> f32 {
    if !(half.x > 0.0 && half.y > 0.0) {
        return 0.0;
    }
    let r = clamp(radius, 0.0, min(half.x, half.y));
    let d = abs(q) - (half - vec2(r));
    let boxed =
        kui_box_span(q.x, -half.x, half.x, abs(ux)) * kui_box_span(q.y, -half.y, half.y, abs(uy));
    if r > 0.0 && d.x > 0.0 && d.y > 0.0 {
        // Past the arc's centre: the share inside the arc's tangent half
        // plane, at most the box's. The gradient points away from the
        // centre, in q's quadrant (select, not sign, which is 0 on an
        // axis).
        let len = length(d);
        let n = d / len * select(vec2(-1.0), vec2(1.0), q >= vec2(0.0));
        return min(kui_box_cdf(r - len, abs(n.x * ux + n.y * uy)), boxed);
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

// The quad's premultiplied colour at the pixel, unclipped.
fn quad_shade(in: QuadOut) -> vec4<f32> {
    let centre = in.frame.xy;
    let ux = in.frame.zw;
    let uy = in.extent.xy;
    let half = in.extent.zw;
    let p = in.position.xy - centre;
    let q = vec2(dot(p, ux), dot(p, uy));
    if in.mode == QUAD_SHADOW {
        if in.width < 0.25 {
            return in.fill * quad_cover(q, half, quad_radius(q, half, in.radii), ux, uy);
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
        let radius = quad_radius(q, half, in.radii);
        outer = quad_cover(q, half, radius, ux, uy);
        if in.width <= 0.0 {
            return in.fill * outer;
        }
        let inner_radius = max(quad_radius(q, vec2(1.0e9), in.radii) - in.width, 0.0);
        inner = quad_cover(q, inset, inner_radius, ux, uy);
    }
    // The border over the fill, both premultiplied.
    let ring = max(outer - inner, 0.0);
    let border = in.border * ring;
    return border + in.fill * outer * (1.0 - border.a);
}
