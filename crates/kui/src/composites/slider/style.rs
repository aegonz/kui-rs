//! Visual styles for [`Slider`], [`VerticalSlider`], and [`Stepper`].
//!
//! [`Slider`]: super::Slider
//! [`VerticalSlider`]: super::VerticalSlider
//! [`Stepper`]: super::Stepper

use crate::style::{Color, Shadow, Stroke};

/// Visual style for [`Slider`] and [`VerticalSlider`].
///
/// [`Slider`]: super::Slider
/// [`VerticalSlider`]: super::VerticalSlider
#[derive(Debug, Clone, PartialEq)]
pub struct SliderStyle {
    /// Track thickness (height for horizontal, width for vertical).
    pub track_thickness: f32,
    /// Track corner radius.
    pub track_corner_radius: f32,
    /// Thumb diameter.
    pub thumb_diameter: f32,
    /// Track background.
    pub track_color: Color,
    /// Filled portion (from `min` to current value).
    pub fill_color: Color,
    /// Thumb fill.
    pub thumb_color: Color,
    /// Thumb fill when disabled.
    pub thumb_color_disabled: Color,
    /// Thumb border.
    pub thumb_border: Stroke,
    /// Thumb shadows when idle.
    pub thumb_shadows: Vec<Shadow>,
    /// Focus ring shadow drawn when `focus_visible == true`.
    pub focus_ring: Vec<Shadow>,
}

impl Default for SliderStyle {
    fn default() -> Self {
        Self {
            track_thickness: 4.0,
            track_corner_radius: 2.0,
            thumb_diameter: 14.0,
            track_color: Color::rgb(0x2a, 0x2a, 0x3a),
            fill_color: Color::rgb(0x89, 0xb4, 0xfa),
            thumb_color: Color::rgb(0xee, 0xf2, 0xff),
            thumb_color_disabled: Color::rgb(0x6c, 0x70, 0x86),
            thumb_border: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            thumb_shadows: vec![Shadow::new(0.0, 1.0, 2.0, Color::rgba(0, 0, 0, 0x55))],
            focus_ring: vec![Shadow::ring(2.0, Color::rgba(0x89, 0xb4, 0xfa, 0x4d))],
        }
    }
}

/// Visual style for [`Stepper`].
///
/// [`Stepper`]: super::Stepper
#[derive(Debug, Clone, PartialEq)]
pub struct StepperStyle {
    /// Corner radius of the rounded plus/minus buttons.
    pub corner_radius: f32,
    /// Width of each button (square).
    pub button_size: f32,
    /// Spacing between minus, label, plus.
    pub spacing: f32,
    /// Background of an enabled button.
    pub button_background: Color,
    /// Background when hovered.
    pub button_background_hovered: Color,
    /// Background when disabled.
    pub button_background_disabled: Color,
    /// Border of the buttons.
    pub border: Stroke,
    /// Border when disabled.
    pub border_disabled: Stroke,
    /// Plus / minus glyph color.
    pub glyph_color: Color,
    /// Plus / minus stroke width.
    pub glyph_stroke_width: f32,
    /// Width reserved for the value label.
    pub label_min_width: f32,
}

impl Default for StepperStyle {
    fn default() -> Self {
        Self {
            corner_radius: 4.0,
            button_size: 24.0,
            spacing: 4.0,
            button_background: Color::rgb(0x18, 0x18, 0x25),
            button_background_hovered: Color::rgb(0x1f, 0x1f, 0x2e),
            button_background_disabled: Color::rgb(0x11, 0x11, 0x1b),
            border: Stroke::new(Color::rgb(0x6c, 0x70, 0x86), 1.0),
            border_disabled: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            glyph_color: Color::rgb(0xee, 0xf2, 0xff),
            glyph_stroke_width: 1.5,
            label_min_width: 32.0,
        }
    }
}
