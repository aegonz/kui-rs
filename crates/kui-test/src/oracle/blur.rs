//! `blur.wgsl`'s separable gaussian on the CPU. tiny-skia 0.12 has no blur.
//!
//! `fs_blur` takes σ = max(R/3, 0.5) and ⌈R⌉ taps either side, at most 32,
//! weights them by exp(-x²/2σ²) and divides by their sum. It samples one
//! texel per tap, clamped to the texture's edge, and passes across, then
//! down, storing to an sRGB scratch texture after each pass. Below a radius
//! of half a pixel it copies.

use super::canvas::{Canvas, PixelRect};

/// `fs_blur`'s `MAX_HALF_TAPS`.
const MAX_HALF_TAPS: i32 = 32;

/// How many pixels a blur of `radius` physical pixels reaches either way.
pub(super) fn reach(radius: f32) -> i32 {
    if radius < 0.5 {
        0
    } else {
        (radius.ceil() as i32).min(MAX_HALF_TAPS)
    }
}

/// The normalised weights of taps `-reach..=reach`.
pub(super) fn weights(radius: f32) -> Vec<f32> {
    let half = reach(radius);
    let sigma = (radius / 3.0).max(0.5);
    let two_sigma_squared = 2.0 * sigma * sigma;
    let raw: Vec<f32> = (-half..=half)
        .map(|tap| {
            let distance = tap as f32;
            (-(distance * distance) / two_sigma_squared).exp()
        })
        .collect();
    let sum: f32 = raw.iter().sum();
    raw.into_iter().map(|weight| weight / sum).collect()
}

/// `source` blurred by `radius` physical pixels, as kui's two blur passes
/// leave it.
pub(super) fn gaussian(source: &Canvas, radius: f32) -> Canvas {
    if radius < 0.5 || source.area().is_empty() {
        return source.clone();
    }
    let weights = weights(radius);
    let across = pass(source, &weights, [1, 0]);
    pass(&across, &weights, [0, 1])
}

fn pass(source: &Canvas, weights: &[f32], step: [i32; 2]) -> Canvas {
    let area: PixelRect = source.area();
    let half = (weights.len() / 2) as i32;
    let mut out = Canvas::new(area);
    for y in area.top..area.bottom {
        for x in area.left..area.right {
            let mut sum = [0.0_f32; 4];
            for (tap, weight) in (-half..=half).zip(weights) {
                let column = (x + tap * step[0]).clamp(area.left, area.right - 1);
                let row = (y + tap * step[1]).clamp(area.top, area.bottom - 1);
                for (total, value) in sum.iter_mut().zip(source.linear(column, row)) {
                    *total += value * weight;
                }
            }
            out.store(x, y, sum);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_weights_are_fs_blur_s() {
        let weights = weights(1.0);
        let want = [0.106_507, 0.786_986, 0.106_507];
        assert_eq!(weights.len(), 3);
        for (got, want) in weights.iter().zip(want) {
            assert!((got - want).abs() < 1e-5, "{weights:?}");
        }
        assert_eq!(super::weights(6.0).len(), 13);
        assert_eq!(super::weights(40.0).len(), 65, "at most 32 taps a side");
        assert_eq!(
            (reach(0.4), reach(1.0), reach(2.5), reach(40.0)),
            (0, 1, 3, 32)
        );
        assert!(
            (super::weights(6.0)[6] - 0.199_676).abs() < 1e-5,
            "σ = R/3 = 2 once R/3 passes half a pixel"
        );
        assert_eq!(
            (reach(0.5), reach(1.2)),
            (1, 2),
            "half a pixel takes a tap, and part of a pixel a whole one"
        );
    }

    #[test]
    fn a_radius_below_half_a_pixel_changes_nothing() {
        let mut canvas = Canvas::new(PixelRect::frame(3, 3));
        canvas.store(1, 1, [1.0; 4]);
        assert_eq!(gaussian(&canvas, 0.4).to_image(), canvas.to_image());
    }

    /// `fs_blur` copies only below half a pixel. At half a pixel σ is
    /// already at its floor of 0.5 and the kernel takes one tap a side, as
    /// at one pixel.
    #[test]
    fn half_a_pixel_blurs_as_one_pixel_does() {
        let mut canvas = Canvas::new(PixelRect::frame(3, 3));
        canvas.store(1, 1, [1.0; 4]);
        let blurred = gaussian(&canvas, 0.5).to_image();
        assert_eq!(blurred.get_pixel(1, 1).0, [206, 206, 206, 158]);
        assert_eq!(blurred, gaussian(&canvas, 1.0).to_image());
    }

    /// One white pixel blurred by 3 px (σ = 1). The across pass is stored
    /// to sRGB bytes before the down pass reads it, so the pixel above the
    /// centre and the pixel left of it, equal in exact arithmetic, differ
    /// by how that store rounded the centre and its neighbour.
    #[test]
    fn the_across_pass_is_stored_before_the_down_pass_reads_it() {
        let mut canvas = Canvas::new(PixelRect::frame(9, 9));
        canvas.store(4, 4, [1.0; 4]);
        let blurred = gaussian(&canvas, 3.0).to_image();
        assert_eq!(blurred.get_pixel(4, 4).0, [111, 111, 111, 41]);
        assert_eq!(blurred.get_pixel(4, 3).0, [87, 87, 87, 25], "above");
        assert_eq!(blurred.get_pixel(3, 4).0, [88, 88, 88, 25], "left");
    }

    /// One white pixel, blurred across and then down, each pass stored to
    /// sRGB bytes as kui's scratch textures store it.
    #[test]
    fn a_pixel_spreads_one_pixel_each_way() {
        let mut canvas = Canvas::new(PixelRect::frame(9, 9));
        canvas.store(4, 4, [1.0; 4]);
        let blurred = gaussian(&canvas, 1.0).to_image();
        let alpha = |x, y| blurred.get_pixel(x, y).0[3];
        assert_eq!(
            [
                alpha(4, 4),
                alpha(5, 4),
                alpha(4, 5),
                alpha(5, 5),
                alpha(6, 4)
            ],
            [158, 21, 21, 3, 0]
        );
    }

    #[test]
    fn the_edge_texel_is_repeated_past_the_edge() {
        let mut canvas = Canvas::new(PixelRect::frame(3, 1));
        for x in 0..3 {
            canvas.store(x, 0, [1.0; 4]);
        }
        let blurred = gaussian(&canvas, 2.0).to_image();
        assert!(
            blurred.pixels().all(|pixel| pixel.0 == [255; 4]),
            "{blurred:?}"
        );
    }

    /// One white pixel in the corner of a canvas whose first pixel is not
    /// the frame's origin, blurred by 2 px. The taps past both edges read
    /// the corner texel itself: dropping them and renormalising would give
    /// 197 and 143 at the corner, mirroring the texels inside 207 and 160.
    #[test]
    fn a_corner_texel_is_repeated_past_both_edges_of_its_canvas() {
        let mut canvas = Canvas::new(PixelRect::new(-2, -3, 3, 2));
        canvas.store(-2, -3, [1.0; 4]);
        let blurred = gaussian(&canvas, 2.0).to_image();
        assert_eq!(blurred.get_pixel(0, 0).0, [209, 209, 209, 163]);
        assert_eq!(blurred.get_pixel(1, 0).0, [112, 112, 112, 41]);
    }
}
