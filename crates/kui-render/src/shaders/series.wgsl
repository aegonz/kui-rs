// Series draws (kind 6): lines, areas, and areas with a line on top.
//
// A record draws 16 device columns of one series as one triangle strip: 17
// column edges, two vertices each (34), and for an area 6 more for a solid
// quad over its inside. The vertex stage finds the points within reach of
// its column, maps them through the plot row, and works out the ink's top
// and bottom edge (and an area's fill edge) at 9 positions across the
// column, 8 straight pieces; it hands them on as flat values. The pixel
// stage integrates each edge over its pixel row in closed form, with no
// loop and no buffer read but the clip share every kind reads.
//
// Every sample position belongs to one run of points: a gap marker (a
// point whose y is NaN, at the middle of the gap) ends the run on its left
// for the positions left of it and starts one for those right of it. A
// lone point between two markers draws a dot. Joins and ends are round.
//
// A column reads at most SERIES_COLUMN_SEGMENTS (4,096) segments, from the
// left of its reach (the line's width plus 4 px about it): a column whose
// reach holds more may draw without the ink of the rest. kui-core counts a
// series that dense (a debug build panics), and F-1300 is the scheduled fix;
// a series thinned to 4 points a px never comes near it. The solid quad
// under an area's chunk reads at most SERIES_QUAD_SEGMENTS: past that the
// chunk has no quad, and its columns draw the fill themselves.
//
// Screen y grows down: "top" is the smaller y. The plot row may scale, flip
// and move, not turn: x and y are mapped separately. Its clip box, as its
// ancestors' clips and the target cut it, is where the columns start
// (column 0 at the floor of its left edge) and end; a record past the
// right edge draws nothing. A dashed line draws solid, a gradient area in
// its first colour, and a band fill nothing until their pipeline comes.

// The pipeline: SERIES_PIPELINE_GENERAL draws each record by its own
// flags, SERIES_PIPELINE_LINE only lines, SERIES_PIPELINE_AREA only flat
// areas. With no default, a pipeline made without it fails.
override SERIES_PIPELINE: u32;

// The 8 pieces' left ends across a column, on two vec4 lanes; the ninth
// position is the column's right edge.
const SERIES_P0 = vec4<f32>(0.0, 0.125, 0.25, 0.375);
const SERIES_P1 = vec4<f32>(0.5, 0.625, 0.75, 0.875);
// No ink: a top edge below every pixel, and its mirror.
const SERIES_NONE: f32 = 1e30;
// A range header's third word: the point count in its low bits, the
// block's power of two above them (store/ranges.rs COUNT_BITS).
const SERIES_COUNT_BITS: u32 = 27u;
// A record's strip: 17 column edges, two vertices each.
const SERIES_STRIP: u32 = 34u;
// How much further than its reach (px) a segment's part that the column
// before holds is taken: far more than x's rounding on any target (an ulp
// of 16,384 is 1/512 px).
const SERIES_BEFORE_SLACK: f32 = 0.015625;
// The segments the walk for an area chunk's solid quad reads, at most: the
// walk runs on each of the quad's vertices, so a dense chunk gives up the
// quad (its columns draw the fill) rather than read thousands of segments.
const SERIES_QUAD_SEGMENTS: u32 = 160u;
// What a record draws, inside the shader.
const SERIES_DRAW_LINE: u32 = 0u;
const SERIES_DRAW_AREA: u32 = 1u;
const SERIES_DRAW_BOTH: u32 = 2u;
const SERIES_DRAW_NONE: u32 = 3u;

// One record's series as its vertices read it, in device pixels.
struct Series {
    // The range's block in the points slab, the first point's place in
    // it, the block's size less one, and the point count.
    block: u32,
    start: u32,
    mask: u32,
    count: u32,
    // SERIES_DRAW_*.
    draw: u32,
    // Half the line's width.
    half: f32,
    // Points to pixels: x = ax * x + bx, y = ay * y + by.
    ax: f32,
    bx: f32,
    ay: f32,
    by: f32,
    // The first column, the clip box's right edge (on the target), the
    // rows a strip stays inside, and the area's baseline (a whole pixel).
    col0: f32,
    col_end: f32,
    top: f32,
    bottom: f32,
    baseline: f32,
    // The clip box, and whether its top and bottom edges hold whole rows.
    clip: vec4<f32>,
    whole_rows: bool,
    row: u32,
    line: vec4<f32>,
    fill: vec4<f32>,
    // The line's own alpha, before the row's opacity: how much the line
    // covers the fill under it (series_compose).
    line_alpha: f32,
}

// A column's edges at its 9 positions (pieces 0-3 on `*0`, 4-7 on `*1`, the
// right edge on `*8`): the ink's top `t` and bottom `b`, the fill edge `f`;
// the positions a gap marker has closed (`k*`); the column before's ink
// box (`before_*`) and this column's (`lo`, `hi`).
struct SeriesColumn {
    t0: vec4<f32>,
    t1: vec4<f32>,
    t8: f32,
    b0: vec4<f32>,
    b1: vec4<f32>,
    b8: f32,
    f0: vec4<f32>,
    f1: vec4<f32>,
    f8: f32,
    k0: vec4<bool>,
    k1: vec4<bool>,
    k8: bool,
    before_lo: f32,
    before_hi: f32,
    lo: f32,
    hi: f32,
    // Bit j: piece j (between positions j and j + 1) has its ends on two
    // sides of a gap marker, so it draws nothing (1.13 §4.2 rule 3).
    cut: u32,
}

struct SeriesReach4 {
    t: vec4<f32>,
    b: vec4<f32>,
    f: vec4<f32>,
}

struct SeriesReach1 {
    t: f32,
    b: f32,
    f: f32,
}

// What a strip vertex works out before its pipeline hands it on.
struct SeriesVertex {
    pos: vec4<f32>,
    c: SeriesColumn,
    // 1 on an area's solid quad.
    solid: f32,
    baseline: f32,
    line: vec4<f32>,
    fill: vec4<f32>,
    line_alpha: f32,
    clip_row: u32,
}

// Whether `v`'s bits are a NaN: shaders may assume no NaN, so the test is
// on the bits.
fn series_nan(v: f32) -> bool {
    let b = bitcast<u32>(v);
    return (b & 0x7f800000u) == 0x7f800000u && (b & 0x007fffffu) != 0u;
}

// Point `i` (0 to count - 1) of `s`.
fn series_point(s: Series, i: u32) -> vec2<f32> {
    return kui_series_points[s.block + ((s.start + i) & s.mask)];
}

fn series_x(s: Series, i: u32) -> f32 {
    return s.ax * series_point(s, i).x + s.bx;
}

fn series_draw_of(draw: SeriesDrawRec) -> u32 {
    if SERIES_PIPELINE == SERIES_PIPELINE_LINE {
        return SERIES_DRAW_LINE;
    }
    if SERIES_PIPELINE == SERIES_PIPELINE_AREA {
        return SERIES_DRAW_AREA;
    }
    let mode = (draw.flags & SERIES_MODE_MASK) >> SERIES_MODE_SHIFT;
    if mode == SERIES_MODE_LINE {
        return SERIES_DRAW_LINE;
    }
    if mode == SERIES_MODE_AREA {
        return select(SERIES_DRAW_AREA, SERIES_DRAW_BOTH, (draw.flags & SERIES_AREA_LINE) != 0u);
    }
    return SERIES_DRAW_NONE;
}

// The series record `draw` reads. A range index past the headers slab, a
// header with no points (one never written, or the zeroed stand-in), and a
// row of opacity 0 give no points.
fn series_of(draw: SeriesDrawRec) -> Series {
    var s: Series;
    s.draw = series_draw_of(draw);
    s.count = 0u;
    var base_y = 0.0;
    if draw.range < arrayLength(&kui_series_headers) {
        let h = kui_series_headers[draw.range];
        let order = h.z >> SERIES_COUNT_BITS;
        s.block = h.x;
        s.start = h.y;
        s.mask = (1u << order) - 1u;
        s.count = min(h.z & ((1u << SERIES_COUNT_BITS) - 1u), s.mask + 1u);
        base_y = bitcast<f32>(h.w);
    }
    let row = kui_rows[draw.row];
    if row.opacity <= 0.0 {
        s.count = 0u;
    }
    s.row = draw.row;
    s.ax = row.affine[0].x;
    s.ay = row.affine[1].y;
    s.bx = row.affine[2].x;
    s.by = row.affine[2].y;
    let v = kui_globals.viewport;
    s.clip = row.clip_box;
    s.col0 = floor(max(s.clip.x, 0.0));
    s.col_end = min(s.clip.z, v.x);
    let top = max(s.clip.y, 0.0);
    let bottom = min(s.clip.w, v.y);
    s.top = floor(top);
    s.bottom = ceil(bottom);
    s.whole_rows = s.top == top && s.bottom == bottom;
    s.baseline = floor(s.ay * (draw.baseline - base_y) + s.by + 0.5);
    let first = kui_paint(draw.paint, (draw.flags & FLAG_LIT0) != 0u) * row.opacity;
    s.half = 0.5 * draw.width;
    s.line = vec4<f32>(0.0);
    s.fill = vec4<f32>(0.0);
    s.line_alpha = 0.0;
    if s.draw == SERIES_DRAW_LINE {
        s.line = first;
    } else if s.draw == SERIES_DRAW_AREA {
        s.fill = first;
        s.half = 0.0;
    } else if s.draw == SERIES_DRAW_BOTH {
        s.fill = first;
        let stroke = kui_paint(draw.stroke, (draw.flags & SERIES_STROKE_LITERAL) != 0u);
        s.line = stroke * row.opacity;
        s.line_alpha = stroke.a;
    } else {
        s.count = 0u;
    }
    return s;
}

// The last point at or left of `left` (or the first point): a guess from
// the place of `left` over the range's extent, at most 4 steps, then a
// binary search.
fn series_find(s: Series, left: f32) -> u32 {
    let last = s.count - 1u;
    let x0 = series_x(s, 0u);
    let x1 = series_x(s, last);
    let t = clamp((left - x0) / max(x1 - x0, 1e-6), 0.0, 1.0);
    var i = min(u32(t * f32(last)), last);
    for (var n = 0; n < 4; n++) {
        if i > 0u && series_x(s, i) > left {
            i -= 1u;
        } else if i < last && series_x(s, i + 1u) <= left {
            i += 1u;
        } else {
            return i;
        }
    }
    if (i == 0u || series_x(s, i) <= left) && (i == last || series_x(s, i + 1u) > left) {
        return i;
    }
    var lo = 0u;
    var hi = last;
    while lo < hi {
        let mid = (lo + hi + 1u) / 2u;
        if series_x(s, mid) <= left {
            lo = mid;
        } else {
            hi = mid - 1u;
        }
    }
    return lo;
}

// One segment (a to e, in pixels) at four positions: the highest ink is at
// `clamp(x - h sin θ, a.x, e.x)` and the lowest at `clamp(x + h sin θ, ...)`,
// each with its round end. A closed or out-of-reach position keeps its edges.
fn series_reach4(px: vec4<f32>, closed: vec4<bool>, t: vec4<f32>, b: vec4<f32>, f: vec4<f32>, a: vec2<f32>, e: vec2<f32>, h: f32, sin_t: f32, slope: f32, vertical: bool, fill: bool) -> SeriesReach4 {
    let skip = closed | (px < vec4<f32>(a.x - h)) | (px > vec4<f32>(e.x + h));
    let u = clamp(px - h * sin_t, vec4<f32>(a.x), vec4<f32>(e.x));
    let du = u - px;
    let v = clamp(px + h * sin_t, vec4<f32>(a.x), vec4<f32>(e.x));
    let dv = v - px;
    let ru = sqrt(max(h * h - du * du, vec4<f32>(0.0)));
    var nt: vec4<f32>;
    var nb: vec4<f32>;
    if vertical {
        nt = vec4<f32>(min(a.y, e.y)) - ru;
        nb = vec4<f32>(max(a.y, e.y)) + ru;
    } else {
        nt = a.y + (u - a.x) * slope - ru;
        nb = a.y + (v - a.x) * slope + sqrt(max(h * h - dv * dv, vec4<f32>(0.0)));
    }
    var o: SeriesReach4;
    o.t = select(min(t, nt), t, skip);
    o.b = select(max(b, nb), b, skip);
    o.f = f;
    if fill {
        let on = !skip & (px >= vec4<f32>(a.x)) & (px <= vec4<f32>(e.x));
        o.f = select(f, a.y + (px - a.x) * slope, on);
    }
    return o;
}

// The same at one position (the column's right edge).
fn series_reach1(px: f32, closed: bool, t: f32, b: f32, f: f32, a: vec2<f32>, e: vec2<f32>, h: f32, sin_t: f32, slope: f32, vertical: bool, fill: bool) -> SeriesReach1 {
    var o: SeriesReach1;
    o.t = t;
    o.b = b;
    o.f = f;
    if closed || px < a.x - h || px > e.x + h {
        return o;
    }
    let u = clamp(px - h * sin_t, a.x, e.x);
    let du = u - px;
    let v = clamp(px + h * sin_t, a.x, e.x);
    let dv = v - px;
    if vertical {
        let r = sqrt(max(h * h - du * du, 0.0));
        o.t = min(t, min(a.y, e.y) - r);
        o.b = max(b, max(a.y, e.y) + r);
    } else {
        o.t = min(t, a.y + (u - a.x) * slope - sqrt(max(h * h - du * du, 0.0)));
        o.b = max(b, a.y + (v - a.x) * slope + sqrt(max(h * h - dv * dv, 0.0)));
    }
    if fill && px >= a.x && px <= e.x {
        o.f = a.y + (px - a.x) * slope;
    }
    return o;
}

// Segment a to e (in pixels; a == e is a lone point's dot) added to column
// `c` at `x`.
fn series_segment(c: ptr<function, SeriesColumn>, x: f32, a: vec2<f32>, e: vec2<f32>, h: f32, want_before: bool, fill: bool) {
    let d = e - a;
    let len = max(length(d), 1e-6);
    let sin_t = d.y / len;
    let slope = d.y / max(d.x, 1e-6);
    let vertical = d.x <= 1e-6;
    if want_before && e.x >= x - 1.0 - h && a.x <= x + h {
        // The column before (x - 1 to x) holds the ink of the part of the
        // segment within h of it: a steep segment many columns wide is not
        // as tall there as it is whole. The part reaches SERIES_BEFORE_SLACK
        // further each side, for x's rounding far from the origin, and
        // stays inside the segment's own y range.
        var y0 = a.y;
        var y1 = e.y;
        if !vertical {
            let lo_y = min(a.y, e.y);
            let hi_y = max(a.y, e.y);
            let xl = x - 1.0 - h - SERIES_BEFORE_SLACK;
            let xr = x + h + SERIES_BEFORE_SLACK;
            if a.x < xl {
                y0 = clamp(a.y + (xl - a.x) * slope, lo_y, hi_y);
            }
            if e.x > xr {
                y1 = clamp(a.y + (xr - a.x) * slope, lo_y, hi_y);
            }
        }
        (*c).before_lo = min((*c).before_lo, min(y0, y1) - h);
        (*c).before_hi = max((*c).before_hi, max(y0, y1) + h);
    }
    let q0 = series_reach4(x + SERIES_P0, (*c).k0, (*c).t0, (*c).b0, (*c).f0, a, e, h, sin_t, slope, vertical, fill);
    (*c).t0 = q0.t;
    (*c).b0 = q0.b;
    (*c).f0 = q0.f;
    let q1 = series_reach4(x + SERIES_P1, (*c).k1, (*c).t1, (*c).b1, (*c).f1, a, e, h, sin_t, slope, vertical, fill);
    (*c).t1 = q1.t;
    (*c).b1 = q1.b;
    (*c).f1 = q1.f;
    let q8 = series_reach1(x + 1.0, (*c).k8, (*c).t8, (*c).b8, (*c).f8, a, e, h, sin_t, slope, vertical, fill);
    (*c).t8 = q8.t;
    (*c).b8 = q8.b;
    (*c).f8 = q8.f;
}

// A gap marker at pixel x `xm`: the positions right of it start again, the
// positions left of it take nothing more.
fn series_marker(c: ptr<function, SeriesColumn>, x: f32, xm: f32) {
    let r0 = x + SERIES_P0 >= vec4<f32>(xm);
    let r1 = x + SERIES_P1 >= vec4<f32>(xm);
    let r8 = x + 1.0 >= xm;
    (*c).t0 = select((*c).t0, vec4<f32>(SERIES_NONE), r0);
    (*c).t1 = select((*c).t1, vec4<f32>(SERIES_NONE), r1);
    (*c).t8 = select((*c).t8, SERIES_NONE, r8);
    (*c).b0 = select((*c).b0, vec4<f32>(-SERIES_NONE), r0);
    (*c).b1 = select((*c).b1, vec4<f32>(-SERIES_NONE), r1);
    (*c).b8 = select((*c).b8, -SERIES_NONE, r8);
    (*c).f0 = select((*c).f0, vec4<f32>(SERIES_NONE), r0);
    (*c).f1 = select((*c).f1, vec4<f32>(SERIES_NONE), r1);
    (*c).f8 = select((*c).f8, SERIES_NONE, r8);
    (*c).k0 = (*c).k0 | !r0;
    (*c).k1 = (*c).k1 | !r1;
    (*c).k8 = (*c).k8 || !r8;
    // Piece j spans x + j/8 to x + (j+1)/8; a marker past its left end and
    // at or before its right end leaves its ends in two runs.
    let j = ceil((xm - x) * 8.0) - 1.0;
    if j >= 0.0 && j < 8.0 {
        (*c).cut |= 1u << u32(j);
    }
}

fn series_px(s: Series, p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(s.ax * p.x + s.bx, s.ay * p.y + s.by);
}

// A position nothing reaches closes on its neighbour's middle; before the
// first reached position, that one's middle: (top, bottom, the middle on).
fn series_settle(t: f32, b: f32, mid: f32) -> vec3<f32> {
    if t > b {
        return vec3<f32>(mid, mid, mid);
    }
    return vec3<f32>(t, b, 0.5 * (t + b));
}

fn series_min9(v0: vec4<f32>, v1: vec4<f32>, v8: f32) -> f32 {
    let m = min(v0, v1);
    return min(min(min(m.x, m.y), min(m.z, m.w)), v8);
}

fn series_max9(v0: vec4<f32>, v1: vec4<f32>, v8: f32) -> f32 {
    let m = max(v0, v1);
    return max(max(max(m.x, m.y), max(m.z, m.w)), v8);
}

// The column at pixel x `x`: its edges at the 9 positions, and its ink box;
// with `want_before`, the column before's ink box too. `fill`: the record
// draws an area (the fill edge is worked out).
fn series_column(s: Series, x: f32, want_before: bool, fill: bool) -> SeriesColumn {
    var c: SeriesColumn;
    let h = s.half;
    c.t0 = vec4<f32>(SERIES_NONE);
    c.t1 = vec4<f32>(SERIES_NONE);
    c.t8 = SERIES_NONE;
    c.b0 = vec4<f32>(-SERIES_NONE);
    c.b1 = vec4<f32>(-SERIES_NONE);
    c.b8 = -SERIES_NONE;
    c.f0 = vec4<f32>(SERIES_NONE);
    c.f1 = vec4<f32>(SERIES_NONE);
    c.f8 = SERIES_NONE;
    c.k0 = vec4<bool>(false);
    c.k1 = vec4<bool>(false);
    c.k8 = false;
    c.before_lo = SERIES_NONE;
    c.before_hi = -SERIES_NONE;
    c.cut = 0u;
    let lead = select(0.0, 1.0, want_before);
    let left = x - lead - h - 1.0;
    let right = x + 1.0 + h + 1.0;
    let last = s.count - 1u;
    var i = series_find(s, left);
    // A marker the walk starts on is never a segment's end: its split is
    // made here (a gap before the first run closes the positions left of it).
    let first = series_point(s, i);
    if series_nan(first.y) {
        series_marker(&c, x, s.ax * first.x + s.bx);
    }
    // Cut short at SERIES_COLUMN_SEGMENTS with points still in reach, the
    // column keeps what it read (see the file's head).
    var ended = true;
    for (var n = 0u; n < SERIES_COLUMN_SEGMENTS; n++) {
        if i >= last {
            break;
        }
        let pa = series_point(s, i);
        let a = series_px(s, pa);
        if a.x >= right {
            ended = false;
            break;
        }
        let pb = series_point(s, i + 1u);
        i += 1u;
        if series_nan(pb.y) {
            // A point before a marker is its run's end: its dot (once more
            // for a run of two or more, a lone point's only ink).
            if !series_nan(pa.y) {
                series_segment(&c, x, a, a, h, want_before, fill);
            }
            series_marker(&c, x, s.ax * pb.x + s.bx);
            continue;
        }
        if series_nan(pa.y) {
            continue;
        }
        series_segment(&c, x, a, series_px(s, pb), h, want_before, fill);
    }
    // The last point alone (the only point, or one after a marker): its dot.
    if ended && i == last {
        let p = series_point(s, last);
        if !series_nan(p.y) && (last == 0u || series_nan(series_point(s, last - 1u).y)) {
            let a = series_px(s, p);
            if a.x < right {
                series_segment(&c, x, a, a, h, want_before, fill);
            }
        }
    }
    var mid = 0.0;
    if c.t8 <= c.b8 {
        mid = 0.5 * (c.t8 + c.b8);
    }
    if c.t1.w <= c.b1.w {
        mid = 0.5 * (c.t1.w + c.b1.w);
    }
    if c.t1.z <= c.b1.z {
        mid = 0.5 * (c.t1.z + c.b1.z);
    }
    if c.t1.y <= c.b1.y {
        mid = 0.5 * (c.t1.y + c.b1.y);
    }
    if c.t1.x <= c.b1.x {
        mid = 0.5 * (c.t1.x + c.b1.x);
    }
    if c.t0.w <= c.b0.w {
        mid = 0.5 * (c.t0.w + c.b0.w);
    }
    if c.t0.z <= c.b0.z {
        mid = 0.5 * (c.t0.z + c.b0.z);
    }
    if c.t0.y <= c.b0.y {
        mid = 0.5 * (c.t0.y + c.b0.y);
    }
    if c.t0.x <= c.b0.x {
        mid = 0.5 * (c.t0.x + c.b0.x);
    }
    let seen = any(c.t0 <= c.b0) || any(c.t1 <= c.b1) || c.t8 <= c.b8;
    var q = series_settle(c.t0.x, c.b0.x, mid);
    c.t0.x = q.x;
    c.b0.x = q.y;
    q = series_settle(c.t0.y, c.b0.y, q.z);
    c.t0.y = q.x;
    c.b0.y = q.y;
    q = series_settle(c.t0.z, c.b0.z, q.z);
    c.t0.z = q.x;
    c.b0.z = q.y;
    q = series_settle(c.t0.w, c.b0.w, q.z);
    c.t0.w = q.x;
    c.b0.w = q.y;
    q = series_settle(c.t1.x, c.b1.x, q.z);
    c.t1.x = q.x;
    c.b1.x = q.y;
    q = series_settle(c.t1.y, c.b1.y, q.z);
    c.t1.y = q.x;
    c.b1.y = q.y;
    q = series_settle(c.t1.z, c.b1.z, q.z);
    c.t1.z = q.x;
    c.b1.z = q.y;
    q = series_settle(c.t1.w, c.b1.w, q.z);
    c.t1.w = q.x;
    c.b1.w = q.y;
    q = series_settle(c.t8, c.b8, q.z);
    c.t8 = q.x;
    c.b8 = q.y;
    c.lo = SERIES_NONE;
    c.hi = -SERIES_NONE;
    if seen {
        c.lo = series_min9(c.t0, c.t1, c.t8);
        c.hi = series_max9(c.b0, c.b1, c.b8);
    }
    if fill {
        // A position with no point under it (outside the runs) fills nothing:
        // its fill edge sits on the baseline.
        c.f0 = select(c.f0, vec4<f32>(s.baseline), c.f0 >= vec4<f32>(SERIES_NONE));
        c.f1 = select(c.f1, vec4<f32>(s.baseline), c.f1 >= vec4<f32>(SERIES_NONE));
        c.f8 = select(c.f8, s.baseline, c.f8 >= SERIES_NONE);
        c.lo = min(min(c.lo, series_min9(c.f0, c.f1, c.f8)), s.baseline);
        c.hi = max(max(c.hi, series_max9(c.f0, c.f1, c.f8)), s.baseline);
    }
    return c;
}

// The top row of the solid quad under chunk `x0` of an area, or
// SERIES_NONE: kept to chunks whose 16 columns are whole and inside the
// series' first and last points, with no gap, and whose ink stays above the
// baseline (a chunk whose line crosses it draws its columns alone).
fn series_chunk_low(s: Series, x0: f32) -> f32 {
    let last = s.count - 1u;
    if s.count < 2u || x0 + 16.0 > s.col_end || series_x(s, 0u) > x0 || series_x(s, last) < x0 + 16.0 {
        return SERIES_NONE;
    }
    let h = s.half;
    var i = series_find(s, x0 - h - 1.0);
    var low = -SERIES_NONE;
    for (var n = 0u; n < SERIES_QUAD_SEGMENTS; n++) {
        if i >= last {
            break;
        }
        if series_x(s, i) >= x0 + 16.0 + h + 1.0 {
            break;
        }
        let pa = series_point(s, i);
        let pb = series_point(s, i + 1u);
        i += 1u;
        if series_nan(pa.y) || series_nan(pb.y) {
            return SERIES_NONE;
        }
        let y = max(s.ay * pa.y + s.by, s.ay * pb.y + s.by);
        low = max(low, y + select(0.0, h, s.draw == SERIES_DRAW_BOTH));
    }
    // A walk cut short at SERIES_QUAD_SEGMENTS left points unread: no quad.
    if i < last && series_x(s, i) < x0 + 16.0 + h + 1.0 {
        return SERIES_NONE;
    }
    return ceil(low);
}

// The fragment stage clips to the row's box unless the chunk's columns and
// rows all lie whole inside it.
fn series_clip_row(s: Series, x0: f32) -> u32 {
    let inside = s.whole_rows && x0 >= s.clip.x && min(x0 + 16.0, ceil(s.col_end)) <= s.clip.z;
    return select(s.row, KUI_NO_CLIP, inside);
}

fn series_area(s: Series) -> bool {
    return s.draw == SERIES_DRAW_AREA || s.draw == SERIES_DRAW_BOTH;
}

// Strip vertex `k` (column edge 0-16), its top (`up`) or bottom.
fn series_strip_vertex(s: Series, x0: f32, k: u32, up: bool) -> SeriesVertex {
    var o: SeriesVertex;
    let fill = series_area(s);
    let x = min(x0 + f32(k), ceil(s.col_end));
    let starts = k < 16u && x < s.col_end;
    var lo = SERIES_NONE;
    var hi = -SERIES_NONE;
    o.clip_row = series_clip_row(s, x0);
    if starts {
        let c = series_column(s, x, k > 0u, fill);
        o.c = c;
        o.baseline = s.baseline;
        o.line = s.line;
        o.fill = s.fill;
        o.line_alpha = s.line_alpha;
        lo = min(c.lo, c.before_lo);
        hi = max(c.hi, c.before_hi);
    } else {
        // The strip's right edge: the box of the column before alone.
        let c = series_column(s, x, true, fill);
        lo = c.before_lo;
        hi = c.before_hi;
        if fill {
            lo = min(min(lo, c.f0.x), s.baseline);
            hi = max(max(hi, c.f0.x), s.baseline);
        }
    }
    if lo > hi {
        lo = s.top;
        hi = s.top;
    }
    var y = select(ceil(hi) + 1.0, floor(lo) - 1.0, up);
    if !up && fill {
        let quad_top = series_chunk_low(s, x0);
        if quad_top < s.baseline {
            y = max(quad_top, floor(lo) - 1.0);
        }
    }
    o.pos = kui_to_clip(vec2<f32>(x, clamp(y, s.top, s.bottom)));
    return o;
}

fn series_off_clip() -> SeriesVertex {
    var o: SeriesVertex;
    o.pos = vec4<f32>(2.0, 2.0, 0.0, 1.0);
    o.clip_row = KUI_NO_CLIP;
    return o;
}

// Vertex `vi` of record `record`'s strip.
fn series_vertex(record: u32, vi: u32) -> SeriesVertex {
    let draw = kui_series_draws[record];
    let s = series_of(draw);
    let x0 = s.col0 + f32(draw.chunk) * 16.0;
    if s.count == 0u || x0 >= s.col_end {
        return series_off_clip();
    }
    if vi >= SERIES_STRIP {
        if !series_area(s) {
            // A line drawn by a pipeline with an area's 40 vertices: on the
            // strip's last edge, so every triangle past it has no area.
            var o: SeriesVertex;
            o.clip_row = KUI_NO_CLIP;
            o.pos = kui_to_clip(vec2<f32>(min(x0 + 16.0, ceil(s.col_end)), s.top));
            return o;
        }
        if vi == SERIES_STRIP {
            return series_strip_vertex(s, x0, 16u, true);
        }
        var o: SeriesVertex;
        o.clip_row = series_clip_row(s, x0);
        let top = max(series_chunk_low(s, x0), s.top);
        let bottom = min(s.baseline, s.bottom);
        if top >= bottom {
            o.pos = kui_to_clip(vec2<f32>(x0, s.top));
            return o;
        }
        let corner = max(vi, SERIES_STRIP + 2u) - (SERIES_STRIP + 2u);
        let right = corner >= 2u;
        let x = select(x0, x0 + 16.0, right);
        o.pos = kui_to_clip(vec2<f32>(x, select(top, bottom, (corner & 1u) == 1u)));
        o.solid = 1.0;
        o.fill = s.fill;
        return o;
    }
    return series_strip_vertex(s, x0, vi / 2u, (vi & 1u) == 1u);
}

// ------------------------------------------------------------ pixel stage

// The integral of clamp(s, 0, 1): 0 below 0, s^2 / 2 on [0, 1], s - 1/2 above.
fn series_anti4(s: vec4<f32>) -> vec4<f32> {
    let c = clamp(s, vec4<f32>(0.0), vec4<f32>(1.0));
    return 0.5 * c * c + max(s - 1.0, vec4<f32>(0.0));
}

// The mean of clamp(s, 0, 1) for s linear from a to b on four pieces (the
// midpoint's below 1e-3; no lane divides by 0).
fn series_mean4(a: vec4<f32>, b: vec4<f32>) -> vec4<f32> {
    let d = b - a;
    let small = abs(d) < vec4<f32>(1e-3);
    let mid = clamp(0.5 * (a + b), vec4<f32>(0.0), vec4<f32>(1.0));
    return select((series_anti4(b) - series_anti4(a)) / select(d, vec4<f32>(1.0), small), mid, small);
}

// Each piece's weight: 0 for a piece a gap marker cuts, else 1 (pieces
// 0-3, then 4-7).
struct SeriesWeights {
    w0: vec4<f32>,
    w1: vec4<f32>,
    // The share of the pixel's width the uncut pieces hold.
    full: f32,
}

fn series_weights(cut: f32) -> SeriesWeights {
    let bits = vec4<u32>(u32(cut));
    var o: SeriesWeights;
    o.w0 = select(vec4<f32>(1.0), vec4<f32>(0.0), ((bits >> vec4<u32>(0u, 1u, 2u, 3u)) & vec4<u32>(1u)) != vec4<u32>(0u));
    o.w1 = select(vec4<f32>(1.0), vec4<f32>(0.0), ((bits >> vec4<u32>(4u, 5u, 6u, 7u)) & vec4<u32>(1u)) != vec4<u32>(0u));
    o.full = 0.125 * (dot(o.w0, vec4<f32>(1.0)) + dot(o.w1, vec4<f32>(1.0)));
    return o;
}

// The share of pixel row [r, r + 1] above an edge, over the uncut pieces.
fn series_above8(e0: vec4<f32>, e1: vec4<f32>, e8: f32, r: f32, w: SeriesWeights) -> f32 {
    let m0 = series_mean4(e0 - r, vec4<f32>(e0.yzw, e1.x) - r);
    let m1 = series_mean4(e1 - r, vec4<f32>(e1.yzw, e8) - r);
    return 0.125 * (dot(m0, w.w0) + dot(m1, w.w1));
}

// The line's ink in row `r`, with the row shortcut on the bounds (t_lo,
// t_hi, b_lo, b_hi) of the 9 settled positions: a row clear of both edges,
// or inside both, needs no integral; a row only one edge crosses needs
// that edge's.
fn series_line_rows(t0: vec4<f32>, t1: vec4<f32>, t8: f32, b0: vec4<f32>, b1: vec4<f32>, b8: f32, bounds: vec4<f32>, r: f32, w: SeriesWeights) -> f32 {
    if r + 1.0 <= bounds.x || r >= bounds.w {
        return 0.0;
    }
    let top_done = r >= bounds.y;
    let bottom_full = r + 1.0 <= bounds.z;
    if top_done && bottom_full {
        return w.full;
    }
    if top_done {
        return clamp(series_above8(b0, b1, b8, r, w), 0.0, 1.0);
    }
    if bottom_full {
        return clamp(w.full - series_above8(t0, t1, t8, r, w), 0.0, 1.0);
    }
    return clamp(series_above8(b0, b1, b8, r, w) - series_above8(t0, t1, t8, r, w), 0.0, 1.0);
}

// The fill's ink in row `r`: between the fill edge and the baseline (a
// whole row), on either side of it, each piece on its own. `fb` is the fill
// edge's (lowest, highest) over the 9 positions.
fn series_fill_rows(f0: vec4<f32>, f1: vec4<f32>, f8: f32, fb: vec2<f32>, baseline: f32, r: f32, w: SeriesWeights) -> f32 {
    let base = clamp(baseline - r, 0.0, 1.0);
    if r >= fb.y {
        return base * w.full;
    }
    if r + 1.0 <= fb.x {
        return (1.0 - base) * w.full;
    }
    let m0 = series_mean4(f0 - r, vec4<f32>(f0.yzw, f1.x) - r);
    let m1 = series_mean4(f1 - r, vec4<f32>(f1.yzw, f8) - r);
    return 0.125 * (dot(abs(base - m0), w.w0) + dot(abs(base - m1), w.w1));
}

// A line over a fill, one blend: the line's colour over the fill's. Both
// colours carry the row's opacity, and the line covers the fill by its own
// alpha (`line_alpha`, before the opacity): the pair takes the opacity
// once, as one record does.
fn series_compose(line: f32, fill: f32, line_rgba: vec4<f32>, line_alpha: f32, fill_rgba: vec4<f32>) -> vec4<f32> {
    return line_rgba * line + fill_rgba * fill * (1.0 - line_alpha * line);
}

fn series_bounds(c: SeriesColumn) -> vec4<f32> {
    return vec4<f32>(series_min9(c.t0, c.t1, c.t8), series_max9(c.t0, c.t1, c.t8), series_min9(c.b0, c.b1, c.b8), series_max9(c.b0, c.b1, c.b8));
}

fn series_fill_bounds(c: SeriesColumn) -> vec2<f32> {
    return vec2<f32>(series_min9(c.f0, c.f1, c.f8), series_max9(c.f0, c.f1, c.f8));
}

// ------------------------------------------------- the general pipeline

struct SeriesOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) t0: vec4<f32>,
    @location(1) @interpolate(flat) t1: vec4<f32>,
    @location(2) @interpolate(flat) b0: vec4<f32>,
    @location(3) @interpolate(flat) b1: vec4<f32>,
    @location(4) @interpolate(flat) f0: vec4<f32>,
    @location(5) @interpolate(flat) f1: vec4<f32>,
    // (t8, b8, f8, solid)
    @location(6) @interpolate(flat) e: vec4<f32>,
    // (baseline, f_lo, f_hi, cut pieces)
    @location(7) @interpolate(flat) g: vec4<f32>,
    @location(8) @interpolate(flat) line: vec4<f32>,
    @location(9) @interpolate(flat) fill: vec4<f32>,
    // (t_lo, t_hi, b_lo, b_hi)
    @location(10) @interpolate(flat) bounds: vec4<f32>,
    @location(11) @interpolate(flat) clip_row: u32,
    @location(12) @interpolate(flat) line_alpha: f32,
}

fn series_out(v: SeriesVertex) -> SeriesOut {
    var o: SeriesOut;
    o.position = v.pos;
    o.t0 = v.c.t0;
    o.t1 = v.c.t1;
    o.b0 = v.c.b0;
    o.b1 = v.c.b1;
    o.f0 = v.c.f0;
    o.f1 = v.c.f1;
    o.e = vec4<f32>(v.c.t8, v.c.b8, v.c.f8, v.solid);
    o.g = vec4<f32>(v.baseline, series_fill_bounds(v.c), f32(v.c.cut));
    o.line = v.line;
    o.fill = v.fill;
    o.line_alpha = v.line_alpha;
    o.bounds = series_bounds(v.c);
    o.clip_row = v.clip_row;
    return o;
}

@vertex
fn vs_direct(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesOut {
    return series_out(series_vertex(instance, vi));
}

@vertex
fn vs_ordered(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return series_out(series_off_clip());
    }
    return series_out(series_vertex(record, vi));
}

@fragment
fn fs_series(o: SeriesOut) -> @location(0) vec4<f32> {
    let share = kui_clip_share(o.position.xy, o.clip_row);
    if o.e.w > 0.5 {
        return o.fill * share;
    }
    let r = floor(o.position.y);
    let w = series_weights(o.g.w);
    var line = 0.0;
    if o.line.a > 0.0 {
        line = series_line_rows(o.t0, o.t1, o.e.x, o.b0, o.b1, o.e.y, o.bounds, r, w);
    }
    var fill = 0.0;
    if o.fill.a > 0.0 {
        fill = series_fill_rows(o.f0, o.f1, o.e.z, o.g.yz, o.g.x, r, w);
    }
    return series_compose(line, fill, o.line, o.line_alpha, o.fill) * share;
}

// ------------------------------------------------ the lines' pipeline

struct SeriesLineOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) t0: vec4<f32>,
    @location(1) @interpolate(flat) t1: vec4<f32>,
    @location(2) @interpolate(flat) b0: vec4<f32>,
    @location(3) @interpolate(flat) b1: vec4<f32>,
    // (t8, b8, cut pieces)
    @location(4) @interpolate(flat) e: vec3<f32>,
    @location(5) @interpolate(flat) line: vec4<f32>,
    @location(6) @interpolate(flat) bounds: vec4<f32>,
    @location(7) @interpolate(flat) clip_row: u32,
}

fn series_line_out(v: SeriesVertex) -> SeriesLineOut {
    var o: SeriesLineOut;
    o.position = v.pos;
    o.t0 = v.c.t0;
    o.t1 = v.c.t1;
    o.b0 = v.c.b0;
    o.b1 = v.c.b1;
    o.e = vec3<f32>(v.c.t8, v.c.b8, f32(v.c.cut));
    o.line = v.line;
    o.bounds = series_bounds(v.c);
    o.clip_row = v.clip_row;
    return o;
}

@vertex
fn vs_direct_line(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesLineOut {
    return series_line_out(series_vertex(instance, vi));
}

@vertex
fn vs_ordered_line(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesLineOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return series_line_out(series_off_clip());
    }
    return series_line_out(series_vertex(record, vi));
}

@fragment
fn fs_series_line(o: SeriesLineOut) -> @location(0) vec4<f32> {
    let r = floor(o.position.y);
    let line = series_line_rows(o.t0, o.t1, o.e.x, o.b0, o.b1, o.e.y, o.bounds, r, series_weights(o.e.z));
    return o.line * line * kui_clip_share(o.position.xy, o.clip_row);
}

// ------------------------------------------------ the areas' pipeline

struct SeriesAreaOut {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) f0: vec4<f32>,
    @location(1) @interpolate(flat) f1: vec4<f32>,
    // (f8, baseline, f_lo, f_hi)
    @location(2) @interpolate(flat) e: vec4<f32>,
    // (solid, cut pieces)
    @location(3) @interpolate(flat) solid: vec2<f32>,
    @location(4) @interpolate(flat) fill: vec4<f32>,
    @location(5) @interpolate(flat) clip_row: u32,
}

fn series_area_out(v: SeriesVertex) -> SeriesAreaOut {
    var o: SeriesAreaOut;
    o.position = v.pos;
    o.f0 = v.c.f0;
    o.f1 = v.c.f1;
    o.e = vec4<f32>(v.c.f8, v.baseline, series_fill_bounds(v.c));
    o.solid = vec2<f32>(v.solid, f32(v.c.cut));
    o.fill = v.fill;
    o.clip_row = v.clip_row;
    return o;
}

@vertex
fn vs_direct_area(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesAreaOut {
    return series_area_out(series_vertex(instance, vi));
}

@vertex
fn vs_ordered_area(@builtin(vertex_index) vi: u32, @builtin(instance_index) instance: u32) -> SeriesAreaOut {
    let record = fetch_index(instance);
    if kui_skipped(record) {
        return series_area_out(series_off_clip());
    }
    return series_area_out(series_vertex(record, vi));
}

@fragment
fn fs_series_area(o: SeriesAreaOut) -> @location(0) vec4<f32> {
    let share = kui_clip_share(o.position.xy, o.clip_row);
    if o.solid.x > 0.5 {
        return o.fill * share;
    }
    let r = floor(o.position.y);
    return o.fill * series_fill_rows(o.f0, o.f1, o.e.x, o.e.zw, o.e.y, r, series_weights(o.solid.y)) * share;
}
