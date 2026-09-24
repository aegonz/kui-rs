//! Tessellation utilities for the GPU renderer.
//!
//! Provides constants and utility functions used by the unified renderer.

use crate::style::Color;

/// Feathering amount for anti-aliased edges (in pixels).
pub const FEATHERING: f32 = 1.0;

/// Get adaptive segment count based on radius.
/// Larger circles need more segments for smooth edges.
pub fn segments_for_radius(radius: f32) -> u32 {
    if radius <= 2.0 {
        8
    } else if radius <= 5.0 {
        16
    } else if radius < 18.0 {
        32
    } else if radius < 50.0 {
        64
    } else {
        128
    }
}

/// Convert sRGB color to linear RGB for GPU.
pub fn color_to_linear(color: Color) -> [f32; 4] {
    let [r, g, b, a] = color.to_f32();
    let to_linear = |c: f32| {
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    [to_linear(r), to_linear(g), to_linear(b), a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_adaptive_segment_count() {
        assert_eq!(segments_for_radius(1.0), 8);
        assert_eq!(segments_for_radius(2.0), 8);
        assert_eq!(segments_for_radius(3.0), 16);
        assert_eq!(segments_for_radius(5.0), 16);
        assert_eq!(segments_for_radius(10.0), 32);
        assert_eq!(segments_for_radius(17.9), 32);
        assert_eq!(segments_for_radius(30.0), 64);
        assert_eq!(segments_for_radius(49.9), 64);
        assert_eq!(segments_for_radius(50.0), 128);
        assert_eq!(segments_for_radius(100.0), 128);
    }

    #[test]
    fn test_color_to_linear() {
        use crate::style::Color;

        let black = color_to_linear(Color::BLACK);
        assert!((black[0] - 0.0).abs() < 0.001);
        assert!((black[3] - 1.0).abs() < 0.001);

        let white = color_to_linear(Color::WHITE);
        assert!((white[0] - 1.0).abs() < 0.001);

        let gray = color_to_linear(Color::rgb(128, 128, 128));
        assert!(gray[0] < 0.5); // Linear mid-gray is darker than 0.5
    }
}
