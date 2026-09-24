//! Line antialiasing primitives shared between tessellation and pipeline setup.
//!
//! Provides the Gaussian reconstruction filter encoded as a 32-entry 1-D
//! coverage LUT, plus the constants the shader and tessellator agree on.
//!
//! The LUT samples the cumulative Gaussian (one-sigma = half a physical
//! pixel) across `[-LINE_AA_LUT_RANGE, +LINE_AA_LUT_RANGE]` physical pixels
//! centered on the line edge. The fragment shader maps a signed distance
//! `d` to LUT texel `t = clamp(0.5 + d / (2 * RANGE), 0, 1)` and samples R8
//! coverage with linear filtering, which approximates Gaussian-weighted
//! coverage at sub-pixel cost — the Impeller line shader pattern.

/// Number of LUT entries. 32 is the smallest size where linear filtering
/// between texels keeps reconstruction error below the 1/255 quantization
/// floor of the R8 output across the full `[-RANGE, +RANGE]` window.
pub const LINE_AA_LUT_SIZE: usize = 32;

/// Half-window of the LUT in physical pixels. Coverage outside this
/// window is clamped to 0 (outer) or 1 (inner). 1.5 pixels covers ~3-sigma
/// of the Gaussian (sigma = 0.5), so the LUT-quantized edge looks identical
/// to an unclamped analytic Gaussian within R8 precision.
pub const LINE_AA_LUT_RANGE: f32 = 1.5;

/// Reconstruction filter sigma in physical pixels. One-sigma = half a
/// pixel matches the natural box-and-Gaussian reconstruction radius used
/// in glyph rasterizers (cf. FreeType, Skia analytic AA). Increases beyond
/// 0.5 look too soft on Retina; decreases look aliased on 1x.
pub const LINE_AA_LUT_SIGMA: f32 = 0.5;

/// Signed-distance-to-LUT-texel coefficient consumed by the shader:
/// `t = clamp(0.5 + d * INV_LUT_RANGE_HALF, 0, 1)`.
///
/// Exposed so the renderer can stuff it into a uniform without recomputing
/// the same ratio across two crates.
pub const LINE_AA_INV_LUT_RANGE_HALF: f32 = 0.5 / LINE_AA_LUT_RANGE;

/// Generate the 1-D coverage LUT as 32 R8 entries.
///
/// Entry `i` encodes `0.5 * erfc(d_i / (sigma * sqrt(2)))` where `d_i`
/// spans `[-RANGE, +RANGE]` linearly across the LUT.
///
/// Coverage saturates to 1.0 at `d_i = -RANGE` (fully inside) and 0.0 at
/// `d_i = +RANGE` (fully outside). The 0.5 entry sits at `d_i = 0`, on
/// the geometric edge.
#[must_use]
pub fn generate_lut() -> [u8; LINE_AA_LUT_SIZE] {
    let mut lut = [0u8; LINE_AA_LUT_SIZE];
    let denom = (LINE_AA_LUT_SIZE - 1) as f32;
    for (i, slot) in lut.iter_mut().enumerate() {
        let t = i as f32 / denom;
        let d = (t * 2.0 - 1.0) * LINE_AA_LUT_RANGE;
        let coverage = gaussian_edge_coverage(d, LINE_AA_LUT_SIGMA).clamp(0.0, 1.0);
        *slot = (coverage * 255.0).round() as u8;
    }
    lut
}

/// Cumulative Gaussian coverage at signed distance `d`.
///
/// `coverage(d) = 0.5 * erfc(d / (sigma * sqrt(2)))`. Returns 1.0 deep
/// inside the line (`d -> -inf`), 0.5 at the geometric edge (`d = 0`),
/// and 0.0 outside (`d -> +inf`).
#[inline]
#[must_use]
pub fn gaussian_edge_coverage(d: f32, sigma: f32) -> f32 {
    let inv = 1.0 / (sigma * std::f32::consts::SQRT_2);
    0.5 * erfc(d * inv)
}

/// Complementary error function `erfc(x) = 1 - erf(x)`.
///
/// Uses Abramowitz & Stegun 7.1.26 (max abs error ~1.5e-7), pure-Rust so
/// the renderer does not pull in `libm`.
#[inline]
#[must_use]
#[allow(dead_code, reason = "wraps `erf`; kept symmetric for callers")]
pub fn erfc(x: f32) -> f32 {
    1.0 - erf(x)
}

/// Error function `erf(x)`. Abramowitz & Stegun 7.1.26.
#[inline]
#[must_use]
pub fn erf(x: f32) -> f32 {
    const A1: f32 = 0.254_829_6;
    const A2: f32 = -0.284_496_74;
    const A3: f32 = 1.421_413_8;
    const A4: f32 = -1.453_152_1;
    const A5: f32 = 1.061_405_4;
    const P: f32 = 0.327_591_1;

    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let xa = x.abs();
    let t = 1.0 / (1.0 + P * xa);
    let y = 1.0 - (((((A5 * t) + A4) * t + A3) * t + A2) * t + A1) * t * (-xa * xa).exp();
    sign * y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn erf_zero_is_zero() {
        assert!((erf(0.0)).abs() < 1e-6);
    }

    #[test]
    fn erf_is_odd() {
        for &x in &[0.25, 0.5, 1.0, std::f32::consts::SQRT_2, 2.0, 3.0] {
            assert!((erf(-x) + erf(x)).abs() < 1e-5, "erf not odd at {x}");
        }
    }

    #[test]
    fn erf_matches_known_values() {
        // erf(1) ≈ 0.842700793 — A&S 7.1.26 max abs error ~1.5e-7.
        assert!((erf(1.0) - 0.842_700_8).abs() < 1e-5);
        // erf(sqrt(2)) ≈ 0.9544997 — used by Gaussian one-sigma tests.
        assert!((erf(std::f32::consts::SQRT_2) - 0.954_499_7).abs() < 1e-5);
    }

    #[test]
    fn gaussian_coverage_centered_on_edge_is_half() {
        // Inside-positive convention: d=0 → coverage 0.5.
        assert!((gaussian_edge_coverage(0.0, 0.5) - 0.5).abs() < 1e-5);
    }

    #[test]
    fn gaussian_coverage_far_inside_is_one() {
        // sigma=0.5 → d=-1 is two sigma inside the edge.
        let inside = gaussian_edge_coverage(-1.0, 0.5);
        assert!((inside - 0.977).abs() < 1e-2, "got {inside}");
    }

    #[test]
    fn gaussian_coverage_far_outside_is_zero() {
        let outside = gaussian_edge_coverage(1.0, 0.5);
        assert!((outside - 0.023).abs() < 1e-2, "got {outside}");
    }

    #[test]
    fn lut_center_is_half_coverage() {
        let lut = generate_lut();
        // LUT has 32 entries spanning [-RANGE, +RANGE]. With 32 entries the
        // midpoint sits between indices 15 and 16; the linear interpolation
        // the shader does between those texels recovers coverage 0.5 exactly.
        let mid_low = lut[LINE_AA_LUT_SIZE / 2 - 1];
        let mid_high = lut[LINE_AA_LUT_SIZE / 2];
        let interpolated = f32::from(mid_low).midpoint(f32::from(mid_high));
        assert!(
            (interpolated - 127.5).abs() < 2.0,
            "midpoint of LUT should be ~127.5, got {interpolated}",
        );
    }

    #[test]
    fn lut_saturates_at_endpoints() {
        let lut = generate_lut();
        // Three sigma in either direction must saturate to 0/255 within R8.
        assert!(
            lut[0] >= 250,
            "left endpoint should be near 255, got {}",
            lut[0]
        );
        assert!(
            lut[LINE_AA_LUT_SIZE - 1] <= 5,
            "right endpoint should be near 0, got {}",
            lut[LINE_AA_LUT_SIZE - 1]
        );
    }

    #[test]
    fn lut_is_monotone_decreasing() {
        let lut = generate_lut();
        for window in lut.windows(2) {
            assert!(
                window[0] >= window[1],
                "LUT must be monotone decreasing: {window:?}"
            );
        }
    }

    #[test]
    fn inv_lut_range_half_round_trips() {
        // The shader applies `0.5 + d * INV_LUT_RANGE_HALF` to map `d` into
        // `[0, 1]`. At `d = +RANGE` this should be exactly 1.0.
        let t = 0.5 + LINE_AA_LUT_RANGE * LINE_AA_INV_LUT_RANGE_HALF;
        assert!((t - 1.0).abs() < 1e-6);
        let t_neg = 0.5 + (-LINE_AA_LUT_RANGE) * LINE_AA_INV_LUT_RANGE_HALF;
        assert!((t_neg - 0.0).abs() < 1e-6);
    }
}
