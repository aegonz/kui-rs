//! How far a renderer frame is from the oracle's, by pixel class.

use std::fmt::{self, Write as _};

use image::RgbaImage;

use crate::canvas::decode;

/// What a pixel of the oracle's frame is, for comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelClass {
    /// Its 3x3 neighbourhood, cut to the frame, is one colour.
    Interior,
    /// Some neighbour differs: an anti-aliased or a colour edge.
    Edge,
}

/// How far a frame may be from the oracle's, in linear levels (0 to 255).
///
/// A channel's difference is 0 when the stored bytes differ by at most one,
/// since the GPU's sRGB encode may round either way. Otherwise alpha's is
/// the byte difference and a colour channel's is the difference of the two
/// decoded linear values times 255, rounded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OracleTolerance {
    /// The largest difference an interior pixel may have.
    pub interior: u8,
    /// The largest difference an edge pixel may have.
    pub edge: u8,
    /// How many edge pixels may exceed `edge`.
    pub edge_outliers: u32,
    /// The largest mean difference of a frame's edge pixels, in linear
    /// levels ([`OracleReport::mean_edge`]). The worst pixel alone passes
    /// an error that spreads over many edge pixels without growing; this
    /// fails it. `f32::INFINITY`: no bound, as in every constant here.
    ///
    /// The mean is over every pixel of the Edge class: a pixel whose 3 × 3
    /// neighbourhood in the oracle's frame is not uniform, so the empty
    /// ring around a thin line counts too (about as many pixels as its
    /// ink), and a difference of one stored byte counts 0. It reads lower
    /// than a mean over inked pixels alone, by a ratio that moves with the
    /// shape: read a bound from this gate itself, with its broken copy
    /// shown to fail, never from a mean worked out another way.
    pub edge_mean: f32,
}

impl OracleTolerance {
    /// Exact: flat colour on the pixel grid, and composites of it.
    pub const EXACT: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
    /// Lines whose ends lie on pixel edges: the renderer's box-filter
    /// coverage against tiny-skia's, which samples four rows a pixel, so
    /// an edge through a pixel can differ by an eighth of its coverage.
    ///
    /// The bound is the old core's oracle's (`LINE_EDGES`, calibrated on
    /// `raster_promotion` at 1x and 2x on 2026-10-17: worst edge 39). Here
    /// (2026-11-19, 1x and 2x, the pixel-fixed scene at four scales): worst
    /// edge 26 of 36,101 edge pixels.
    pub const LINE_EDGES: Self = Self {
        interior: 0,
        edge: 40,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
    /// Lines at any angle with ends anywhere: the box filter taken apart
    /// along and across the line, against tiny-skia's sampled area.
    ///
    /// Calibrated on `line_diagonal_and_off_grid_ends`,
    /// `line_caps_and_dashes` and `line_turned_and_stretched` at 1x and 2x
    /// (2026-11-19: worst edge 53, on a round cap, of 54,409 edge pixels);
    /// the plan bounds it at 64 levels with no outlier.
    pub const LINE_ENDS: Self = Self {
        interior: 0,
        edge: 64,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
    /// Rounded rects: the renderer's box filter at the analytic distance
    /// against tiny-skia's sampled coverage.
    ///
    /// The bound is the old core's oracle's (`SDF_EDGES`, calibrated on
    /// `rounded_rect` at 1x and 2x on 2026-10-24: worst edge 62). Here
    /// (2026-11-19, `quad_fill_and_radii`, `quad_border_ring` and
    /// `quad_turned_and_stretched` at 1x and 2x): worst edge 60, on a
    /// turned row, of 57,967 edge pixels.
    pub const SDF_EDGES: Self = Self {
        interior: 0,
        edge: 63,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
    /// Composites of flat content: translucent layers in painter's order.
    pub const COMPOSITE: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
    /// Shadows: the renderer's analytic blur (an erf across, six bands of
    /// exact Gaussian mass down, the pixel's filter as a Gaussian of its
    /// variance) against the oracle's sampled Gaussian of tiny-skia's
    /// coverage, averaged over each pixel.
    ///
    /// Calibrated on `quad_shadow`, `quad_shadow_wide_radii` (radii of 12
    /// and 24 sigma) and `quad_shadow_small_sigma` (0.3 to 0.8 px) at 1x
    /// and 2x (2026-11-19: worst edge 9, at a radius of 24 sigma, of
    /// 224,130 edge pixels; interior exact).
    pub const SHADOW: Self = Self {
        interior: 0,
        edge: 10,
        edge_outliers: 0,
        edge_mean: f32::INFINITY,
    };
}

/// The first pixel over its class's tolerance, in row-major order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OracleFailure {
    /// Column.
    pub x: u32,
    /// Row.
    pub y: u32,
    /// The pixel's class in the oracle's frame.
    pub class: PixelClass,
    /// Its difference, in linear levels.
    pub delta: u8,
    /// The oracle's texel.
    pub expected: [u8; 4],
    /// The renderer's texel.
    pub actual: [u8; 4],
}

/// The result of comparing a frame with the oracle's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OracleReport {
    /// Interior pixels over `interior`.
    pub interior_failures: u32,
    /// Edge pixels over `edge`.
    pub edge_failures: u32,
    /// The largest interior difference.
    pub worst_interior: u8,
    /// The largest edge difference.
    pub worst_edge: u8,
    /// Edge pixels, and how many differ by 0-7, 8-15, ... levels (bucket
    /// `delta / 8`): the distribution a tolerance is calibrated on.
    pub edge_pixels: u32,
    /// See `edge_pixels`.
    pub edge_histogram: [u32; 32],
    /// The sum of the edge pixels' differences, for their mean
    /// ([`Self::mean_edge`]).
    pub edge_sum: u64,
    /// A frame's edge pixels differed by more than `edge_mean` on average.
    pub mean_failed: bool,
    /// The sum and count of the edge pixels of the frame with the largest
    /// mean ([`Self::worst_mean_edge`]): a suite's mean can sit under the
    /// bound while one of its frames is over it.
    pub worst_frame_edge_sum: u64,
    /// See `worst_frame_edge_sum`.
    pub worst_frame_edge_pixels: u32,
    /// The first pixel over its tolerance.
    pub first_failure: Option<OracleFailure>,
    /// No interior failure, at most `edge_outliers` edge failures, and
    /// the edge pixels' mean difference at most `edge_mean`.
    pub passed: bool,
}

impl OracleReport {
    /// Fold `other` (another frame of the same suite) into this report.
    pub fn merge(&mut self, other: &Self) {
        self.interior_failures += other.interior_failures;
        self.edge_failures += other.edge_failures;
        self.worst_interior = self.worst_interior.max(other.worst_interior);
        self.worst_edge = self.worst_edge.max(other.worst_edge);
        self.edge_pixels += other.edge_pixels;
        for (mine, theirs) in self.edge_histogram.iter_mut().zip(other.edge_histogram) {
            *mine += theirs;
        }
        self.edge_sum += other.edge_sum;
        self.mean_failed |= other.mean_failed;
        if other.worst_mean_edge() > self.worst_mean_edge() {
            self.worst_frame_edge_sum = other.worst_frame_edge_sum;
            self.worst_frame_edge_pixels = other.worst_frame_edge_pixels;
        }
        if self.first_failure.is_none() {
            self.first_failure = other.first_failure;
        }
        self.passed &= other.passed;
    }

    /// The edge pixels' mean difference, in linear levels: 0 with no edge
    /// pixel. Merged reports give the whole suite's mean, while each
    /// frame's own decided its `mean_failed`. Its divisor is the whole Edge
    /// class (see [`OracleTolerance::edge_mean`]).
    pub fn mean_edge(&self) -> f64 {
        mean(self.edge_sum, self.edge_pixels)
    }

    /// The largest mean of one frame's edge pixels, in linear levels: the
    /// number `edge_mean` bounds, and the one to calibrate it on.
    pub fn worst_mean_edge(&self) -> f64 {
        mean(self.worst_frame_edge_sum, self.worst_frame_edge_pixels)
    }

    /// The edge distribution, as `levels:count` pairs of its non-empty
    /// buckets.
    pub fn histogram(&self) -> String {
        let mut out = String::new();
        for (bucket, count) in self.edge_histogram.iter().enumerate() {
            if *count > 0 {
                if !out.is_empty() {
                    out.push(' ');
                }
                let _ = write!(out, "{}-{}:{count}", bucket * 8, bucket * 8 + 7);
            }
        }
        out
    }
}

impl fmt::Display for OracleReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} interior and {} edge pixels over tolerance (worst {} and {} levels; \
             {} edge pixels, mean {:.2} levels: {})",
            self.interior_failures,
            self.edge_failures,
            self.worst_interior,
            self.worst_edge,
            self.edge_pixels,
            self.mean_edge(),
            self.histogram(),
        )?;
        if self.mean_failed {
            write!(
                f,
                "; a frame's edge mean, {:.2} levels, is over its bound",
                self.worst_mean_edge()
            )?;
        }
        if let Some(failure) = self.first_failure {
            write!(
                f,
                "; first at ({}, {}), {:?}: the oracle has {:?}, the renderer {:?}, {} levels apart",
                failure.x,
                failure.y,
                failure.class,
                failure.expected,
                failure.actual,
                failure.delta,
            )?;
        }
        Ok(())
    }
}

/// `sum / pixels`, 0 with no pixel.
fn mean(sum: u64, pixels: u32) -> f64 {
    if pixels == 0 {
        0.0
    } else {
        sum as f64 / f64::from(pixels)
    }
}

/// The largest channel difference of two texels, in linear levels.
pub fn delta(expected: [u8; 4], actual: [u8; 4]) -> u8 {
    expected
        .iter()
        .zip(actual)
        .enumerate()
        .map(|(channel, (&want, got))| {
            if want.abs_diff(got) <= 1 {
                0
            } else if channel == 3 {
                want.abs_diff(got)
            } else {
                ((decode(want) - decode(got)).abs() * 255.0).round() as u8
            }
        })
        .max()
        .unwrap_or(0)
}

/// Each pixel's class, in row-major order.
pub(crate) fn classify(expected: &RgbaImage) -> Vec<PixelClass> {
    let (width, height) = expected.dimensions();
    let uniform = |x: u32, y: u32| {
        let centre = expected.get_pixel(x, y);
        (y.saturating_sub(1)..=(y + 1).min(height - 1)).all(|row| {
            (x.saturating_sub(1)..=(x + 1).min(width - 1))
                .all(|column| expected.get_pixel(column, row) == centre)
        })
    };
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| {
            if uniform(x, y) {
                PixelClass::Interior
            } else {
                PixelClass::Edge
            }
        })
        .collect()
}

/// Compare `actual` with the oracle's `expected`, pixel by pixel.
pub(crate) fn compare(
    expected: &RgbaImage,
    classes: &[PixelClass],
    actual: &RgbaImage,
    tolerance: OracleTolerance,
) -> OracleReport {
    assert_eq!(
        expected.dimensions(),
        actual.dimensions(),
        "the oracle's frame and the renderer's differ in size"
    );
    // NaN would read as no bound, and a negative one fails every frame.
    debug_assert!(tolerance.edge_mean >= 0.0, "edge_mean is a bound in levels");
    let width = expected.width();
    let mut report = OracleReport::default();
    let pixels = expected.pixels().zip(actual.pixels());
    for (index, ((want, got), class)) in pixels.zip(classes).enumerate() {
        let difference = delta(want.0, got.0);
        let bound = match class {
            PixelClass::Interior => {
                report.worst_interior = report.worst_interior.max(difference);
                tolerance.interior
            }
            PixelClass::Edge => {
                report.worst_edge = report.worst_edge.max(difference);
                report.edge_pixels += 1;
                report.edge_sum += u64::from(difference);
                report.edge_histogram[usize::from(difference / 8)] += 1;
                tolerance.edge
            }
        };
        if difference <= bound {
            continue;
        }
        if *class == PixelClass::Interior {
            report.interior_failures += 1;
        } else {
            report.edge_failures += 1;
        }
        report.first_failure.get_or_insert(OracleFailure {
            x: index as u32 % width,
            y: index as u32 / width,
            class: *class,
            delta: difference,
            expected: want.0,
            actual: got.0,
        });
    }
    report.worst_frame_edge_sum = report.edge_sum;
    report.worst_frame_edge_pixels = report.edge_pixels;
    report.mean_failed = report.mean_edge() > f64::from(tolerance.edge_mean);
    report.passed = report.interior_failures == 0
        && report.edge_failures <= tolerance.edge_outliers
        && !report.mean_failed;
    report
}

#[cfg(test)]
mod tests {
    use image::Rgba;

    use super::*;

    #[test]
    fn a_step_of_one_stored_byte_always_matches() {
        assert_eq!(delta([10, 20, 30, 255], [11, 19, 30, 254]), 0);
        assert_eq!(delta([254, 0, 0, 255], [255, 0, 0, 255]), 0);
    }

    #[test]
    fn colour_is_compared_in_linear_levels_and_alpha_in_bytes() {
        assert_eq!(delta([250, 0, 0, 255], [255, 0, 0, 255]), 11);
        assert_eq!(delta([0, 0, 0, 255], [0, 10, 0, 255]), 1);
        assert_eq!(delta([0, 0, 0, 255], [0, 110, 0, 255]), 40);
        assert_eq!(delta([0, 0, 0, 200], [0, 0, 0, 210]), 10);
    }

    #[test]
    fn a_report_counts_failures_by_class_with_the_edge_distribution() {
        let mut expected = RgbaImage::new(4, 3);
        expected.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
        let classes = classify(&expected);
        assert_eq!(classes[0], PixelClass::Edge, "touches the red pixel");
        let mut big = RgbaImage::new(5, 5);
        big.put_pixel(4, 4, Rgba([0, 0, 255, 255]));
        assert_eq!(classify(&big)[6], PixelClass::Interior, "(1, 1)");
        let mut actual = expected.clone();
        actual.put_pixel(0, 2, Rgba([0, 0, 0, 40]));
        let report = compare(&expected, &classes, &actual, OracleTolerance::EXACT);
        assert_eq!((report.interior_failures, report.edge_failures), (0, 1));
        assert_eq!(report.worst_edge, 40);
        assert_eq!(report.edge_histogram[5], 1, "40 levels is bucket 40-47");
        assert_eq!(report.edge_pixels, 9, "the 3x3 block around (1, 1)");
        assert!(!report.passed);
        assert!(report.to_string().contains("40-47:1"), "{report}");
        let lenient = OracleTolerance {
            edge: 40,
            ..OracleTolerance::EXACT
        };
        assert!(compare(&expected, &classes, &actual, lenient).passed);
        let mut merged = OracleReport {
            passed: true,
            ..OracleReport::default()
        };
        merged.merge(&report);
        assert!(!merged.passed && merged.edge_failures == 1);
    }

    #[test]
    fn an_interior_failure_fails_whatever_the_edge_allowance() {
        let mut expected = RgbaImage::new(5, 5);
        for pixel in expected.pixels_mut() {
            *pixel = Rgba([0, 0, 255, 255]);
        }
        let classes = classify(&expected);
        let mut actual = expected.clone();
        actual.put_pixel(2, 2, Rgba([255, 0, 0, 255]));
        let tolerance = OracleTolerance {
            interior: 0,
            edge: 255,
            edge_outliers: 100,
            edge_mean: f32::INFINITY,
        };
        let report = compare(&expected, &classes, &actual, tolerance);
        assert_eq!(report.interior_failures, 1);
        assert!(!report.passed);
    }

    /// An 8 × 8 frame, its left half opaque white and its right half
    /// clear: columns 3 and 4 are its 16 edge pixels.
    fn half_white() -> RgbaImage {
        RgbaImage::from_fn(
            8,
            8,
            |x, _| {
                if x < 4 { Rgba([255; 4]) } else { Rgba([0; 4]) }
            },
        )
    }

    #[test]
    fn the_mean_gate_fails_an_error_that_spreads_without_growing() {
        let expected = half_white();
        let classes = classify(&expected);
        let edges = classes.iter().filter(|c| **c == PixelClass::Edge).count();
        assert_eq!(edges, 16);
        let gated = OracleTolerance {
            edge: 40,
            edge_mean: 5.0,
            ..OracleTolerance::EXACT
        };
        // Every edge pixel 30 levels off: under the worst bound, over the
        // mean one.
        let mut spread = expected.clone();
        for y in 0..8 {
            spread.put_pixel(3, y, Rgba([255, 255, 255, 225]));
            spread.put_pixel(4, y, Rgba([0, 0, 0, 30]));
        }
        let report = compare(&expected, &classes, &spread, gated);
        assert_eq!((report.edge_failures, report.worst_edge), (0, 30));
        assert_eq!(report.edge_sum, 16 * 30);
        assert!((report.mean_edge() - 30.0).abs() < 1e-9);
        assert!(report.mean_failed && !report.passed, "{report}");
        assert!(
            report
                .to_string()
                .contains("a frame's edge mean, 30.00 levels, is over its bound"),
            "{report}"
        );
        // The same frame with no mean bound passes on its worst pixel.
        let worst_only = OracleTolerance {
            edge_mean: f32::INFINITY,
            ..gated
        };
        assert!(compare(&expected, &classes, &spread, worst_only).passed);
        // One pixel 30 levels off is a mean of 30 / 16 = 1.875: it passes.
        let mut one = expected.clone();
        one.put_pixel(4, 2, Rgba([0, 0, 0, 30]));
        let report = compare(&expected, &classes, &one, gated);
        assert!((report.mean_edge() - 1.875).abs() < 1e-9);
        assert!(report.passed && !report.mean_failed, "{report}");
        // Interior pixels never enter the mean.
        let mut inside = expected.clone();
        inside.put_pixel(0, 4, Rgba([0, 0, 0, 255]));
        let lenient_inside = OracleTolerance {
            interior: 255,
            ..gated
        };
        let report = compare(&expected, &classes, &inside, lenient_inside);
        assert_eq!((report.worst_interior, report.edge_sum), (255, 0));
        assert!(report.passed, "{report}");
    }

    #[test]
    fn merged_reports_add_their_sums_and_keep_a_frames_mean_failure() {
        let expected = half_white();
        let classes = classify(&expected);
        let gated = OracleTolerance {
            edge: 40,
            edge_mean: 5.0,
            ..OracleTolerance::EXACT
        };
        let mut spread = expected.clone();
        for y in 0..8 {
            spread.put_pixel(4, y, Rgba([0, 0, 0, 20]));
        }
        let failing = compare(&expected, &classes, &spread, gated);
        let clean = compare(&expected, &classes, &expected, gated);
        assert!(!failing.passed && clean.passed);
        let mut all = OracleReport {
            passed: true,
            ..OracleReport::default()
        };
        all.merge(&failing);
        all.merge(&clean);
        assert_eq!((all.edge_pixels, all.edge_sum), (32, 8 * 20));
        // The suite's mean, 5 levels, is within the bound; the frame that
        // failed it still fails the suite.
        assert!((all.mean_edge() - 5.0).abs() < 1e-9);
        assert!(all.mean_failed && !all.passed);
        // The failing frame's own mean, 10 levels over its 16 edge pixels,
        // is kept and named.
        assert_eq!(
            (all.worst_frame_edge_sum, all.worst_frame_edge_pixels),
            (160, 16)
        );
        assert!((all.worst_mean_edge() - 10.0).abs() < 1e-9);
        assert!(
            all.to_string()
                .contains("a frame's edge mean, 10.00 levels"),
            "{all}"
        );
        assert_eq!(OracleReport::default().mean_edge(), 0.0);
    }
}
