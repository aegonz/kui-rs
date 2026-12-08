// Lines: each LineRec an anti-aliased segment with butt, square or round
// caps and an optional dash pattern from the dash table, under its row.
//
// The stroke lives in a frame: an origin and two device covectors U and V
// whose dot products with (pixel - origin) give the along and across
// coordinates u and v, in the frame's units.
// - Without PIXEL_FIXED the frame is the row's local units (U and V are
//   the local axes pulled back through the inverse affine), so the stroke
//   is the local stroke mapped by the row, as the record's footprint
//   assumes: width, caps and dashes scale with the row.
// - A pixel-fixed line is stroked on the device, between its transformed
//   ends.
// - A snapped line that is horizontal or vertical on the device is
//   stroked on the device too, with a whole-pixel width (halves up, at
//   least 1), its centre on a pixel centre (odd widths) or edge (even),
//   and its ends on pixel edges. Under LINE_SNAP_ON_SCALE it snaps only
//   under a row on the window's scale, where a glyph run snaps.
// - A line hung from a baseline (LINE_BASELINE: a text decoration) is the
//   stroke from a's x to b's x at b's height. Snapped, its baseline (a's
//   height) goes to a pixel edge as a glyph origin does, the stroke keeps
//   its device distance below it and its exact width, and its ends go to
//   pixel edges. Its caps reach no further along the line
//   than its footprint holds: the record's local reach as the row stretches
//   it along, plus the pixel its ends' snap and the fringe leave. Where half
//   the snapped width reaches further (a row stretched more across than
//   along), the frame is squashed along by that ratio, so a round cap is an
//   ellipse; dashes keep their device lengths.
//
// Coverage is the pixel's box filter (aa.wgsl), taken apart along and
// across: the pixel square's projections come from each covector's two
// components. A butt or square end multiplies the across share by the
// along share; a round cap uses the distance to the dash's segment, with
// the kernel of its gradient's direction, at most the share of its
// square-capped box (a dash under a pixel covers less than its half
// planes). Dashes near the pixel are summed, each clipped to the line and
// capped.
//
// Taken apart, the shares can both be positive at a pixel the stroke
// misses: under a row that stretches one axis more than the other a
// slanted stroke's frame is sheared on the device, and its corners' shares
// reach pixels past them; a round cap's share, taken along its gradient,
// does too. A pixel whose square misses the stroke's own device box (with
// its caps; for round caps the box of its end ellipses) covers nothing, so
// it draws nothing; that keeps every drawn pixel inside the record's
// footprint.

const LINE_BUTT: u32 = 0u;
const LINE_SQUARE: u32 = 1u;
const LINE_ROUND: u32 = 2u;

// Two device coordinates closer than this are the same, for deciding
// whether a snapped line is horizontal or vertical.
const LINE_AXIS_EPSILON: f32 = 1.0e-3;

// How far a square cap's corner reaches from the end, in half widths, at
// any angle: the record's footprint grows its ends by this much.
const LINE_SQUARE_REACH: f32 = 1.41421356;

// The most dash periods a pixel sums, centred on the pixel's own.
const LINE_MAX_PERIODS: i32 = 16;

// How near a row's affine must be to the scale times the identity, as a
// share of the scale, for a LINE_SNAP_ON_SCALE line to snap: glyph.wgsl's
// GLYPH_SCALE_EPSILON, so the line snaps exactly where its glyphs do.
const LINE_SCALE_EPSILON: f32 = 1.0e-5;

struct LineOut {
    @builtin(position) position: vec4<f32>,
    // Linear premultiplied, with the row's opacity.
    @location(0) @interpolate(flat) color: vec4<f32>,
    // The origin, then U.
    @location(1) @interpolate(flat) frame: vec4<f32>,
    // V, the length and the half width.
    @location(2) @interpolate(flat) shape: vec4<f32>,
    // On, off, on, off; all 0 for a solid line.
    @location(3) @interpolate(flat) dashes: vec4<f32>,
    @location(4) @interpolate(flat) cap: u32,
    // The row whose clip box the strip crosses, or KUI_NO_CLIP.
    @location(5) @interpolate(flat) clip_row: u32,
    // The stroke's device box: its least corner, then its greatest.
    @location(6) @interpolate(flat) stroke_box: vec4<f32>,
}

fn line_nothing() -> LineOut {
    var out: LineOut;
    out.position = vec4(2.0, 2.0, 0.0, 1.0);
    return out;
}

fn line_perp(t: vec2<f32>) -> vec2<f32> {
    return vec2(-t.y, t.x);
}

// Whether the row's axes `ex` and `ey` are the window's `scale` times the
// identity, as glyph.wgsl's glyph_on_scale decides.
fn line_on_scale(ex: vec2<f32>, ey: vec2<f32>, scale: vec2<f32>) -> bool {
    let tolerance = abs(scale) * LINE_SCALE_EPSILON;
    return abs(ex.x - scale.x) <= tolerance.x && abs(ex.y) <= tolerance.x
        && abs(ey.x) <= tolerance.y && abs(ey.y - scale.y) <= tolerance.y;
}

// The centre of a snapped line of whole-pixel `width` across the axis at
// `v`: a pixel centre for an odd width, a pixel edge for an even one.
fn line_snap_centre(v: f32, width: f32) -> f32 {
    if (u32(width) & 1u) == 1u {
        return floor(v) + 0.5;
    }
    return floor(v + 0.5);
}

@vertex
fn vs_direct(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> LineOut {
    return line_vertex(vertex, instance);
}

@vertex
fn vs_ordered(
    @builtin(vertex_index) vertex: u32,
    @builtin(instance_index) instance: u32,
) -> LineOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return line_nothing();
    }
    return line_vertex(vertex, record);
}

// Corner `vertex` of line `record`'s strip, dropped when it lies outside
// its row's clip box.
fn line_vertex(vertex: u32, record: u32) -> LineOut {
    let line = kui_lines[record];
    let cap = (line.flags & LINE_CAP_MASK) >> LINE_CAP_SHIFT;
    if cap > LINE_ROUND || !(line.width > 0.0) {
        return line_nothing();
    }
    let row = kui_rows[line.row];
    let m = mat2x2(row.affine[0], row.affine[1]);
    // A line hung from a baseline is stroked at b's height.
    let hung = (line.flags & LINE_BASELINE) != 0u;
    let ab = select(line.ab, line.ab.xwzw, hung);
    var a = kui_to_device(row, ab.xy);
    var b = kui_to_device(row, ab.zw);
    let fixed = (line.flags & FLAG_PIXEL_FIXED) != 0u;
    let horizontal = abs(a.y - b.y) <= LINE_AXIS_EPSILON;
    let vertical = abs(a.x - b.x) <= LINE_AXIS_EPSILON;
    let snaps = (line.flags & FLAG_SNAP) != 0u
        && ((line.flags & LINE_SNAP_ON_SCALE) == 0u
            || line_on_scale(row.affine[0], row.affine[1], kui_globals.scale));
    let snapped = snaps && horizontal != vertical;
    var origin: vec2<f32>;
    var u_cov: vec2<f32>;
    var v_cov: vec2<f32>;
    var u_axis: vec2<f32>;
    var v_axis: vec2<f32>;
    var len: f32;
    var width: f32;
    // The frame's device length per unit along: below 1 where a snapped
    // line's caps are squashed into its footprint.
    var squash = 1.0;
    if snapped || fixed {
        width = line.width;
        if snapped && hung {
            // Its exact width; its baseline on the pixel edge a glyph's
            // origin snaps to, the stroke as far below it as it was.
            if !fixed {
                width = line.width * abs(determinant(m)) / length(m[0]);
            }
            let base = kui_to_device(row, line.ab.xy);
            let y = kui_snap(base).y + (a.y - base.y);
            a = vec2(kui_snap(a).x, y);
            b = vec2(kui_snap(b).x, y);
        } else if snapped {
            if !fixed {
                // The local width as the row stretches it across the line,
                // and the footprint's reach as it stretches it along.
                let t = normalize(ab.zw - ab.xy);
                let along = length(m * t);
                width = line.width * abs(determinant(m)) / along;
                let reach = line.width * 0.5 * select(1.0, LINE_SQUARE_REACH, cap == LINE_SQUARE);
                let snapped_half = max(floor(width + 0.5), 1.0) * 0.5;
                squash = min(1.0, (reach * along + 1.0) / snapped_half);
            }
            width = max(floor(width + 0.5), 1.0);
            if horizontal {
                let y = line_snap_centre((a.y + b.y) * 0.5, width);
                a = vec2(kui_snap(a).x, y);
                b = vec2(kui_snap(b).x, y);
            } else {
                let x = line_snap_centre((a.x + b.x) * 0.5, width);
                a = vec2(x, kui_snap(a).y);
                b = vec2(x, kui_snap(b).y);
            }
        }
        let d = b - a;
        let t = select(vec2(1.0, 0.0), d / length(d), length(d) > 0.0);
        len = length(d) / squash;
        origin = a;
        u_cov = t / squash;
        v_cov = line_perp(t);
        u_axis = t * squash;
        v_axis = v_cov;
    } else {
        let det = determinant(m);
        if !(abs(det) > 0.0) {
            return line_nothing();
        }
        let inverse = mat2x2(m[1][1], -m[0][1], -m[1][0], m[0][0]) * (1.0 / det);
        let d = ab.zw - ab.xy;
        len = length(d);
        let t = select(vec2(1.0, 0.0), d / len, len > 0.0);
        let n = line_perp(t);
        origin = a;
        // u = t . inverse (p - a) = (t * inverse) . (p - a).
        u_cov = t * inverse;
        v_cov = n * inverse;
        u_axis = m * t;
        v_axis = m * n;
        width = line.width;
    }
    if len == 0.0 && cap == LINE_BUTT {
        return line_nothing();
    }
    let half = width * 0.5;
    let ext = select(half, 0.0, cap == LINE_BUTT);
    // One device pixel past the stroke, in the frame's units.
    let mu = length(u_cov);
    let mv = length(v_cov);
    let u_span = vec2(-ext - mu, len + ext + mu);
    let v_span = vec2(-half - mv, half + mv);
    let middle = origin + u_axis * (u_span.x + u_span.y) * 0.5 + v_axis * (v_span.x + v_span.y) * 0.5;
    let reach = abs(u_axis) * (u_span.y - u_span.x) * 0.5 + abs(v_axis) * (v_span.y - v_span.x) * 0.5;
    if kui_clip_misses(middle, reach, row.clip_box) {
        return line_nothing();
    }
    let corner = vec2(f32(vertex & 1u), f32(vertex >> 1u));
    let u = mix(u_span.x, u_span.y, corner.x);
    let v = mix(v_span.x, v_span.y, corner.y);
    var out: LineOut;
    out.position = kui_to_clip(origin + u_axis * u + v_axis * v);
    out.clip_row = kui_clip_row(middle, reach, row.clip_box, line.row);
    out.color = kui_paint(line.color, (line.flags & FLAG_LIT0) != 0u) * row.opacity;
    out.frame = vec4(origin, u_cov);
    out.shape = vec4(v_cov, len, half);
    // A round cap is the frame's image of a disc: an ellipse whose device
    // box is the half width times the lengths of the frame map's rows. The
    // corners come from the ends, so each edge is exact to its own
    // coordinate's precision, however long the line.
    let far = origin + u_axis * len;
    let rows = vec2(length(vec2(u_axis.x, v_axis.x)), length(vec2(u_axis.y, v_axis.y)));
    let box_ends = select(abs(u_axis) * ext + abs(v_axis) * half, rows * half, cap == LINE_ROUND);
    out.stroke_box = vec4(min(origin, far) - box_ends, max(origin, far) + box_ends);
    let dash = (line.flags & LINE_DASH_MASK) >> LINE_DASH_SHIFT;
    var dashes = vec4(0.0);
    if dash != 0u && len > 0.0 {
        let entry = kui_dashes[dash].intervals;
        let period = entry.x + entry.y + entry.z + entry.w;
        // Negative or NaN lengths fail the first test, infinite ones the
        // second: such a pattern draws solid.
        if all(entry >= vec4(0.0)) && period > 0.0 && period < 1.0e30 {
            dashes = entry * (width / squash);
        }
    }
    out.dashes = dashes;
    out.cap = cap;
    return out;
}

// The coverage of the dash from `s0` to `s1` along, at frame position `uv`.
fn line_dash(
    uv: vec2<f32>,
    s0: f32,
    s1: f32,
    half: f32,
    cap: u32,
    u_cov: vec2<f32>,
    v_cov: vec2<f32>,
) -> f32 {
    let ext = select(half, 0.0, cap == LINE_BUTT);
    let along = kui_box_span(uv.x, s0 - ext, s1 + ext, abs(u_cov));
    let boxed = along * kui_box_span(uv.y, -half, half, abs(v_cov));
    if cap == LINE_ROUND {
        let g = vec2(uv.x - clamp(uv.x, s0, s1), uv.y);
        let dist = length(g);
        let dir = select(vec2(0.0, 1.0), g / dist, dist > 0.0);
        let k = abs(dir.x * u_cov + dir.y * v_cov);
        return min(kui_box_cdf(half - dist, k) - kui_box_cdf(-half - dist, k), boxed);
    }
    return boxed;
}

@fragment
fn fs_line(in: LineOut) -> @location(0) vec4<f32> {
    return line_shade(in) * kui_clip_share(in.position.xy, in.clip_row);
}

// The line's premultiplied colour at the pixel, unclipped.
fn line_shade(in: LineOut) -> vec4<f32> {
    // The pixel square misses the stroke's device box.
    let p_box = in.position.xy;
    if any(p_box <= in.stroke_box.xy - 0.5) || any(p_box >= in.stroke_box.zw + 0.5) {
        return vec4(0.0);
    }
    let u_cov = in.frame.zw;
    let v_cov = in.shape.xy;
    let len = in.shape.z;
    let half = in.shape.w;
    let p = in.position.xy - in.frame.xy;
    let uv = vec2(dot(p, u_cov), dot(p, v_cov));
    let d = in.dashes;
    let period = d.x + d.y + d.z + d.w;
    if period <= 0.0 {
        return in.color * line_dash(uv, 0.0, len, half, in.cap, u_cov, v_cov);
    }
    // The periods whose dashes, capped, can reach the pixel.
    let reach = half + length(u_cov) + length(v_cov);
    let own = i32(floor(uv.x / period));
    let first = max(max(i32(floor((uv.x - reach) / period)), 0), own - LINE_MAX_PERIODS / 2);
    let last = min(i32(floor((uv.x + reach) / period)), first + LINE_MAX_PERIODS - 1);
    var cover = 0.0;
    for (var k = first; k <= last; k++) {
        let start = f32(k) * period;
        // The pattern's two on intervals; a dash starts before the end or
        // not at all, and stops at it.
        let s0 = start;
        let s1 = start + d.x;
        if s0 < len && s1 > s0 {
            cover += line_dash(uv, s0, min(s1, len), half, in.cap, u_cov, v_cov);
        }
        let t0 = start + d.x + d.y;
        let t1 = t0 + d.z;
        if t0 < len && t1 > t0 {
            cover += line_dash(uv, t0, min(t1, len), half, in.cap, u_cov, v_cov);
        }
    }
    return in.color * min(cover, 1.0);
}
