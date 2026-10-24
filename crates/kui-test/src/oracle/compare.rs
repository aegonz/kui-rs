//! How far a kui frame is from the oracle's, by pixel class.

use std::fmt;

use image::RgbaImage;

use super::canvas::decode;

/// What a pixel of the oracle's frame is, for comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelClass {
    /// Its 3x3 neighbourhood, cut to the frame, is one colour.
    Interior,
    /// Some neighbour differs: an antialiased or a colour edge.
    Edge,
    /// Inside the soft fringe kui's line pipeline draws beside a line, which
    /// tiny-skia does not draw ([`LINE_FRINGE_PX`](super::LINE_FRINGE_PX)).
    /// Not compared.
    Fringe,
}

/// How far a frame may be from the oracle's, in linear levels (0 to 255).
///
/// A channel's difference is 0 when the stored bytes differ by at most one,
/// since the GPU's sRGB encode may round either way. Otherwise alpha's is
/// the byte difference and a colour channel's is the difference of the two
/// decoded linear values times 255, rounded.
///
/// Near black a linear level spans many stored bytes, so a dark colour
/// channel has more slack in bytes than a bright one: a stored 0 against
/// a stored 6 differs by 0 levels, and the 40 levels of `LINE_EDGES` let
/// a stored 0 become 110.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OracleTolerance {
    /// The largest difference an interior pixel may have.
    pub interior: u8,
    /// The largest difference an edge pixel may have.
    pub edge: u8,
    /// How many edge pixels may exceed `edge`.
    pub edge_outliers: u32,
}

impl OracleTolerance {
    /// Exact: flat colour on the pixel grid, and composites of it.
    pub const EXACT: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
    };
    /// Text: kui's own glyph bitmaps, composited by the oracle.
    ///
    /// Calibrated on `text_flat` at 1x and 2x (measured worst interior 0
    /// and edge 0, on 2026-10-17).
    pub const TEXT: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
    };
    /// Lines and sharp rects' strokes: the ramp kui draws along a stroke's
    /// sides (LineAA's beside a line, the unified pipeline's feather on a
    /// sharp rect's stroke) against tiny-skia's box coverage.
    ///
    /// It holds only for lines whose ends lie on pixel edges. LineAA cuts
    /// an end where pixel centres fall, with no ramp, and tiny-skia covers
    /// the end's pixels by area, so an end off the pixel grid, as a
    /// diagonal line's ends are, differs there by up to about 128 levels.
    ///
    /// Calibrated on `raster_promotion` at 1x and 2x (measured worst
    /// interior 0, and edge 39 at 2x, on 2026-10-17).
    pub const LINE_EDGES: Self = Self {
        interior: 0,
        edge: 40,
        edge_outliers: 0,
    };
    /// Rounded rects: kui's SDF ramp against tiny-skia's box coverage.
    ///
    /// Calibrated on `rounded_rect` at 1x and 2x (measured worst interior 0
    /// and edge 62, on 2026-10-24).
    pub const SDF_EDGES: Self = Self {
        interior: 0,
        edge: 63,
        edge_outliers: 0,
    };
    /// Offscreen composites of flat content: groups, masks, supersampling.
    ///
    /// Calibrated on `compositing_group`, `drawing_group`, `mask_group`,
    /// `vector_supersample` and `text_compositing_group` at 1x and 2x
    /// (measured worst interior 0 and edge 0, on 2026-10-23).
    pub const COMPOSITE: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
    };
    /// Blurs: the gaussian's sums, rounded at each of its two stores.
    ///
    /// Calibrated on `blur_group` and `backdrop_blur` at 1x and 2x
    /// (measured worst interior 0 and edge 0, on 2026-10-23).
    pub const BLUR: Self = Self {
        interior: 0,
        edge: 0,
        edge_outliers: 0,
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
    /// kui's texel.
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
    /// The first pixel over its tolerance.
    pub first_failure: Option<OracleFailure>,
    /// No interior failure, and at most `edge_outliers` edge failures.
    pub passed: bool,
}

impl fmt::Display for OracleReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} interior and {} edge pixels over tolerance (worst {} and {} levels)",
            self.interior_failures, self.edge_failures, self.worst_interior, self.worst_edge,
        )?;
        if let Some(failure) = self.first_failure {
            write!(
                f,
                "; first at ({}, {}), {:?}: the oracle has {:?}, kui {:?}, {} levels apart",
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

/// The largest channel difference of two texels, in linear levels.
pub(super) fn delta(expected: [u8; 4], actual: [u8; 4]) -> u8 {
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

/// Each pixel's class, in row-major order. `fringe` marks the line fringe.
pub(super) fn classify(expected: &RgbaImage, fringe: &[bool]) -> Vec<PixelClass> {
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
            if fringe[(y * width + x) as usize] {
                PixelClass::Fringe
            } else if uniform(x, y) {
                PixelClass::Interior
            } else {
                PixelClass::Edge
            }
        })
        .collect()
}

/// Compare `actual` with the oracle's `expected`, pixel by pixel.
pub(super) fn compare(
    expected: &RgbaImage,
    classes: &[PixelClass],
    actual: &RgbaImage,
    tolerance: OracleTolerance,
) -> OracleReport {
    assert_eq!(
        expected.dimensions(),
        actual.dimensions(),
        "the oracle's frame and kui's differ in size"
    );
    let width = expected.width();
    let mut report = OracleReport::default();
    let pixels = expected.pixels().zip(actual.pixels());
    for (index, ((want, got), class)) in pixels.zip(classes).enumerate() {
        let difference = delta(want.0, got.0);
        let bound = match class {
            PixelClass::Fringe => continue,
            PixelClass::Interior => {
                report.worst_interior = report.worst_interior.max(difference);
                tolerance.interior
            }
            PixelClass::Edge => {
                report.worst_edge = report.worst_edge.max(difference);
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
    report.passed =
        report.interior_failures == 0 && report.edge_failures <= tolerance.edge_outliers;
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn a_step_of_one_stored_byte_always_matches() {
        assert_eq!(delta([10, 20, 30, 255], [11, 19, 30, 254]), 0);
        assert_eq!(delta([254, 0, 0, 255], [255, 0, 0, 255]), 0);
    }

    #[test]
    fn colour_is_compared_in_linear_levels_and_alpha_in_bytes() {
        // Near white a stored step is a large linear one; near black a small one.
        assert_eq!(delta([250, 0, 0, 255], [255, 0, 0, 255]), 11);
        assert_eq!(delta([0, 0, 0, 255], [0, 10, 0, 255]), 1);
        assert_eq!(delta([0, 0, 0, 255], [0, 6, 0, 255]), 0);
        assert_eq!(delta([0, 0, 0, 255], [0, 110, 0, 255]), 40);
        assert_eq!(delta([128, 0, 0, 255], [130, 0, 0, 255]), 2);
        assert_eq!(delta([0, 0, 0, 200], [0, 0, 0, 210]), 10);
    }

    /// A 4x3 frame: a red 2x1 bar at (1, 1) on transparent.
    fn bar() -> RgbaImage {
        let mut image = RgbaImage::new(4, 3);
        image.put_pixel(1, 1, Rgba([255, 0, 0, 255]));
        image.put_pixel(2, 1, Rgba([255, 0, 0, 255]));
        image
    }

    #[test]
    fn a_pixel_is_interior_where_its_neighbourhood_is_one_colour() {
        let mut image = RgbaImage::new(5, 5);
        image.put_pixel(4, 4, Rgba([0, 0, 255, 255]));
        let mut fringe = vec![false; 25];
        fringe[0] = true;
        let classes = classify(&image, &fringe);
        assert_eq!(classes[0], PixelClass::Fringe);
        assert_eq!(classes[6], PixelClass::Interior, "(1, 1)");
        assert_eq!(
            classes[18],
            PixelClass::Edge,
            "(3, 3) touches the blue corner"
        );
        assert_eq!(classes[24], PixelClass::Edge, "(4, 4) is the blue corner");
    }

    #[test]
    fn a_report_counts_failures_by_class_and_skips_the_fringe() {
        let expected = bar();
        let mut fringe = vec![false; 12];
        fringe[3] = true;
        let classes = classify(&expected, &fringe);
        let mut actual = expected.clone();
        actual.put_pixel(3, 0, Rgba([0, 0, 255, 255])); // fringe: not compared
        actual.put_pixel(0, 2, Rgba([0, 0, 0, 40])); // an edge pixel, 40 levels off
        let report = compare(&expected, &classes, &actual, OracleTolerance::EXACT);
        assert_eq!((report.interior_failures, report.edge_failures), (0, 1));
        assert_eq!(report.worst_edge, 40);
        assert!(!report.passed);
        let failure = report.first_failure.expect("a failure");
        assert_eq!(
            (failure.x, failure.y, failure.class),
            (0, 2, PixelClass::Edge)
        );

        let lenient = OracleTolerance {
            edge: 40,
            ..OracleTolerance::EXACT
        };
        assert!(compare(&expected, &classes, &actual, lenient).passed);
    }

    #[test]
    fn an_interior_failure_fails_whatever_the_edge_allowance() {
        let mut expected = RgbaImage::new(5, 5);
        for pixel in expected.pixels_mut() {
            *pixel = Rgba([0, 0, 255, 255]);
        }
        let classes = classify(&expected, &[false; 25]);
        let mut actual = expected.clone();
        actual.put_pixel(2, 2, Rgba([255, 0, 0, 255]));
        let tolerance = OracleTolerance {
            interior: 0,
            edge: 255,
            edge_outliers: 100,
        };
        let report = compare(&expected, &classes, &actual, tolerance);
        assert_eq!(report.interior_failures, 1);
        assert!(!report.passed);
        assert!(report.to_string().contains("(2, 2)"), "{report}");
    }
}
