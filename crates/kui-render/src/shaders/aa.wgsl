// Box-filter anti-aliasing, shared by the kinds: how much of a pixel lies
// on the inner side of an edge.
//
// A pixel's unit square, projected onto an edge's normal, spreads over a
// trapezoid whose sides are the normal's two device components, |n.x| and
// |n.y| (for a frame axis, the axis's components). Its cumulative area at
// the edge's signed distance from the pixel centre is the share of the
// pixel inside a half plane, exactly; spans and products of spans give
// strips and axis-aligned boxes exactly too. The result depends on the
// pixel's position alone, never on its 2x2 neighbours (fwidth), so a shape
// moved by whole pixels draws the same pixels moved.

// The share of a pixel inside a half plane whose edge is `x` from the
// pixel's centre (positive: the centre is inside), for a pixel square that
// projects onto the edge's normal with sides `k`.
fn kui_box_cdf(x: f32, k: vec2<f32>) -> f32 {
    let p = max(k.x, k.y);
    let q = min(k.x, k.y);
    let outer = 0.5 * (p + q);
    if x <= -outer {
        return 0.0;
    }
    if x >= outer {
        return 1.0;
    }
    if q <= 1.0e-4 * p {
        return clamp(0.5 + x / p, 0.0, 1.0);
    }
    let inner = 0.5 * (p - q);
    if x < -inner {
        let e = x + outer;
        return e * e / (2.0 * p * q);
    }
    if x > inner {
        let e = outer - x;
        return 1.0 - e * e / (2.0 * p * q);
    }
    return 0.5 + x / p;
}

// The share of a pixel at coordinate `x` along an axis that lies between
// `lo` and `hi` on it.
fn kui_box_span(x: f32, lo: f32, hi: f32, k: vec2<f32>) -> f32 {
    return kui_box_cdf(hi - x, k) - kui_box_cdf(lo - x, k);
}
