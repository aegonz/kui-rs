//! Styling types for colors, strokes, shadows, and text.
//!
//! This module provides the fundamental styling types used throughout kui:
//!
//! - [`Color`] - RGBA color with utilities for manipulation
//! - [`Stroke`] - Line/border stroke styling
//! - [`DashPattern`] - Dash pattern for dashed/dotted lines
//! - [`LineStyle`] - Combined stroke and dash pattern
//! - [`Shadow`] - Box shadow / glow / inset highlight
//! - [`TextStyle`] - Text rendering configuration (placeholder)
//!
//! # Example
//!
//! ```
//! use kui::style::{Color, Stroke, LineStyle, DashPattern, Shadow};
//!
//! // Create colors
//! let red = Color::rgb(255, 0, 0);
//! let semi_transparent = Color::rgba(0, 0, 255, 128);
//! let from_hex = Color::from_hex(0xFF8800);
//!
//! // Create strokes
//! let solid = Stroke::new(Color::WHITE, 2.0);
//!
//! // Create line styles
//! let dashed = LineStyle::dashed(Color::WHITE, 1.0, 4.0, 4.0);
//! let dotted = LineStyle::dotted(Color::WHITE, 1.0, 2.0);
//!
//! // Create shadows
//! let drop = Shadow::new(0.0, 4.0, 8.0, Color::rgba(0, 0, 0, 128));
//! let ring = Shadow::ring(2.0, Color::rgba(0, 120, 255, 96));
//! ```

mod focus_ring;
pub(crate) mod paint;
mod shadow;
mod stroke;

pub use focus_ring::FocusRingStyle;
pub use kui_text::{
    FontFamily, FontStyle, FontWeight, NUMERIC_FEATURES, ShapeAttrs, TextDecoration, TextOverflow,
    TextShaping, TextStyle, font_family,
};
pub use kui_types::Color;
pub(crate) use kui_types::srgb_to_linear;
pub use paint::{GradientStop, Paint, RadialSize, ResolvedRadii, UnitPoint};
pub use shadow::Shadow;
pub use stroke::{DashPattern, LineCap, LineJoin, LineStyle, Stroke};
