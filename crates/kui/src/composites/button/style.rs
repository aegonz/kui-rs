//! Button style configuration and builders.

use crate::layout::{CornerRadii, EdgeInsets, Size};
use crate::style::{Color, Shadow, Stroke};

/// Sizing behavior on a single axis.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ButtonAxisSizing {
    /// Uses intrinsic content size (plus padding/min size).
    #[default]
    Content,
    /// Expands to fill available space from parent proposals.
    FillParent,
    /// Forces a fixed size on this axis (subject to parent constraints).
    Fixed(f32),
}

/// Button corner treatment.
///
/// Note: this enum carries `CornerRadii` which holds `f32`, so it is
/// `PartialEq` but not `Eq` — the surrounding `ButtonStyle` has the
/// same constraint for the same reason (it has `f32` fields like
/// `corner_radius` and `font_size`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ButtonShape {
    /// Uses the configured corner radius.
    #[default]
    Rounded,
    /// Pill/capsule shape, radius = half of rendered height.
    Capsule,
    /// No rounding.
    Rectangle,
    /// Per-corner radii. Useful for segmented controls where the
    /// first segment rounds its left edge, the last rounds its right
    /// edge, and middle segments stay square so they sit flush
    /// against their neighbours and the outer group surface.
    CustomRadii(CornerRadii),
}

/// Button style configuration.
#[derive(Debug, Clone, PartialEq)]
pub struct ButtonStyle {
    /// Background color in normal state.
    pub background: Color,
    /// Background color when hovered.
    pub background_hovered: Color,
    /// Background color when pressed.
    pub background_pressed: Color,
    /// Text color.
    pub text_color: Color,
    /// Text (and icon) color when hovered. `None` falls back to
    /// [`Self::text_color`], i.e. the ink does not change on hover.
    pub text_color_hovered: Option<Color>,
    /// Focus ring stroke drawn outside the button bounds.
    pub focus_ring: Stroke,
    /// Gap between the button edge and focus ring.
    pub focus_ring_offset: f32,
    /// Shadows drawn unconditionally behind the button background, at rest.
    ///
    /// Unlike [`Self::focus_shadows`] (gated on visible focus), these render
    /// every frame — use them for an ambient glow the design shows at all
    /// times. Drawn behind the fill, on the button bounds.
    pub resting_shadows: Vec<Shadow>,
    /// Shadows drawn around the offset focus ring.
    pub focus_shadows: Vec<Shadow>,
    /// Stroke drawn on the button edge while focus is visible.
    pub focus_keyline: Option<Stroke>,
    /// Border stroke on the button edge at rest. `None` = no border.
    pub border: Option<Stroke>,
    /// Border stroke while hovered; falls back to [`Self::border`] when `None`.
    pub border_hovered: Option<Stroke>,
    /// Border stroke while pressed; falls back to [`Self::border`] when `None`.
    pub border_pressed: Option<Stroke>,
    /// Corner radius.
    pub corner_radius: f32,
    /// Shape treatment.
    pub shape: ButtonShape,
    /// Padding around the label.
    pub padding: EdgeInsets,
    /// Minimum size.
    pub min_size: Size,
    /// Font size for the label.
    pub font_size: f32,
    /// Width sizing behavior.
    pub width_sizing: ButtonAxisSizing,
    /// Height sizing behavior.
    pub height_sizing: ButtonAxisSizing,
}

impl Default for ButtonStyle {
    fn default() -> Self {
        Self {
            background: Color::rgb(0x45, 0x47, 0x5a), // Catppuccin Surface1
            background_hovered: Color::rgb(0x58, 0x5b, 0x70), // Catppuccin Surface2
            background_pressed: Color::rgb(0x31, 0x32, 0x44), // Catppuccin Surface0
            text_color: Color::rgb(0xcd, 0xd6, 0xf4), // Catppuccin Text
            text_color_hovered: None,
            resting_shadows: Vec::new(),
            focus_ring: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 2.0),
            focus_ring_offset: 2.0,
            focus_shadows: vec![Shadow::drop(
                0.0,
                0.0,
                8.0,
                Color::rgba(0x89, 0xb4, 0xfa, 0x66),
            )],
            focus_keyline: None,
            border: None,
            border_hovered: None,
            border_pressed: None,
            corner_radius: 6.0,
            shape: ButtonShape::Rounded,
            // Default rung matches `ControlSize::Regular` — Bootstrap-default,
            // Material-2-standard chrome (~32pt tall). Compact toolbars opt down
            // via `view.control_size(Small)` (env-wide) or
            // `Button::control_size(Mini)` (per-button); primary CTAs can reach
            // for `Large` for a beefier touch target.
            padding: EdgeInsets::symmetric(16.0, 8.0),
            min_size: Size::new(60.0, 32.0),
            font_size: 14.0,
            width_sizing: ButtonAxisSizing::Content,
            height_sizing: ButtonAxisSizing::Content,
        }
    }
}

impl ButtonStyle {
    /// Create a new button style with default values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the background color.
    #[must_use]
    pub fn background(mut self, color: Color) -> Self {
        self.background = color;
        self
    }

    /// Set the hover background color.
    #[must_use]
    pub fn background_hovered(mut self, color: Color) -> Self {
        self.background_hovered = color;
        self
    }

    /// Set the pressed background color.
    #[must_use]
    pub fn background_pressed(mut self, color: Color) -> Self {
        self.background_pressed = color;
        self
    }

    /// Set the text color.
    #[must_use]
    pub fn text_color(mut self, color: Color) -> Self {
        self.text_color = color;
        self
    }

    /// Set the hovered text (and icon) color.
    ///
    /// When the pointer is over the button its content recolors to this
    /// value; leaving it unset (`None`) keeps [`Self::text_color`] on hover.
    #[must_use]
    pub fn text_color_hovered(mut self, color: Color) -> Self {
        self.text_color_hovered = Some(color);
        self
    }

    /// Set the focus ring stroke.
    #[must_use]
    pub fn focus_ring(mut self, stroke: Stroke) -> Self {
        self.focus_ring = stroke;
        self
    }

    /// Set the gap between button edge and focus ring.
    #[must_use]
    pub fn focus_ring_offset(mut self, offset: f32) -> Self {
        self.focus_ring_offset = offset.max(0.0);
        self
    }

    /// Append one resting shadow (drawn behind the background at rest).
    #[must_use]
    pub fn resting_shadow(mut self, shadow: Shadow) -> Self {
        self.resting_shadows.push(shadow);
        self
    }

    /// Replace the resting shadow stack.
    #[must_use]
    pub fn resting_shadows(mut self, shadows: Vec<Shadow>) -> Self {
        self.resting_shadows = shadows;
        self
    }

    /// Append one focus shadow.
    #[must_use]
    pub fn focus_shadow(mut self, shadow: Shadow) -> Self {
        self.focus_shadows.push(shadow);
        self
    }

    /// Replace the focus shadow stack.
    #[must_use]
    pub fn focus_shadows(mut self, shadows: Vec<Shadow>) -> Self {
        self.focus_shadows = shadows;
        self
    }

    /// Set the button-edge keyline shown while focus is visible.
    #[must_use]
    pub fn focus_keyline(mut self, stroke: Option<Stroke>) -> Self {
        self.focus_keyline = stroke;
        self
    }

    /// Set the resting border stroke (drawn on the button edge at rest).
    #[must_use]
    pub fn border(mut self, stroke: Stroke) -> Self {
        self.border = Some(stroke);
        self
    }

    /// Set the hover border stroke. Drawn on the button edge while the pointer
    /// is over the button; falls back to [`Self::border`] when unset.
    #[must_use]
    pub fn border_hovered(mut self, stroke: Stroke) -> Self {
        self.border_hovered = Some(stroke);
        self
    }

    /// Set the pressed border stroke; falls back to [`Self::border`] when unset.
    #[must_use]
    pub fn border_pressed(mut self, stroke: Stroke) -> Self {
        self.border_pressed = Some(stroke);
        self
    }

    /// Set the corner radius.
    #[must_use]
    pub fn corner_radius(mut self, radius: f32) -> Self {
        self.corner_radius = radius;
        self.shape = ButtonShape::Rounded;
        self
    }

    /// Set the corner treatment.
    #[must_use]
    pub fn shape(mut self, shape: ButtonShape) -> Self {
        self.shape = shape;
        self
    }

    /// Set the padding.
    #[must_use]
    pub fn padding(mut self, padding: EdgeInsets) -> Self {
        self.padding = padding;
        self
    }

    /// Set the minimum size.
    #[must_use]
    pub fn min_size(mut self, size: Size) -> Self {
        self.min_size = size;
        self
    }

    /// Set button label font size.
    #[must_use]
    pub fn font_size(mut self, font_size: f32) -> Self {
        self.font_size = font_size;
        self
    }

    /// Set width sizing behavior.
    #[must_use]
    pub fn width_sizing(mut self, sizing: ButtonAxisSizing) -> Self {
        self.width_sizing = sizing;
        self
    }

    /// Set height sizing behavior.
    #[must_use]
    pub fn height_sizing(mut self, sizing: ButtonAxisSizing) -> Self {
        self.height_sizing = sizing;
        self
    }

    /// Expand width to parent proposal when constrained.
    #[must_use]
    pub fn fill_width(mut self) -> Self {
        self.width_sizing = ButtonAxisSizing::FillParent;
        self
    }

    /// Expand height to parent proposal when constrained.
    #[must_use]
    pub fn fill_height(mut self) -> Self {
        self.height_sizing = ButtonAxisSizing::FillParent;
        self
    }

    /// Expand both axes to parent proposals when constrained.
    #[must_use]
    pub fn fill(mut self) -> Self {
        self.width_sizing = ButtonAxisSizing::FillParent;
        self.height_sizing = ButtonAxisSizing::FillParent;
        self
    }

    /// Force a fixed width.
    #[must_use]
    pub fn fixed_width(mut self, width: f32) -> Self {
        self.width_sizing = ButtonAxisSizing::Fixed(width);
        self
    }

    /// Force a fixed height.
    #[must_use]
    pub fn fixed_height(mut self, height: f32) -> Self {
        self.height_sizing = ButtonAxisSizing::Fixed(height);
        self
    }

    /// Force fixed width and height.
    #[must_use]
    pub fn fixed_size(mut self, width: f32, height: f32) -> Self {
        self.width_sizing = ButtonAxisSizing::Fixed(width);
        self.height_sizing = ButtonAxisSizing::Fixed(height);
        self
    }

    /// Apply a preset control size from the framework `ControlSize` ladder.
    /// This pins the button to that rung explicitly — bypassing any
    /// `Environment::control_size()` modifier above it.
    #[must_use]
    pub fn control_size(mut self, size: crate::environment::ControlSize) -> Self {
        self.padding = size.padding();
        self.min_size = size.min_size();
        self.font_size = size.font_size();
        self
    }

    /// Create a primary button style (highlighted).
    pub fn primary() -> Self {
        Self {
            background: Color::rgb(0x89, 0xb4, 0xfa), // Catppuccin Blue
            background_hovered: Color::rgb(0x74, 0xc7, 0xec), // Catppuccin Sapphire
            background_pressed: Color::rgb(0x89, 0xdc, 0xeb), // Catppuccin Sky
            text_color: Color::rgb(0x1e, 0x1e, 0x2e), // Catppuccin Base
            ..Self::default()
        }
    }

    /// Create a destructive button style (for delete actions).
    pub fn destructive() -> Self {
        Self {
            background: Color::rgb(0xf3, 0x8b, 0xa8), // Catppuccin Red
            background_hovered: Color::rgb(0xeb, 0xa0, 0xac), // Catppuccin Maroon
            background_pressed: Color::rgb(0xf5, 0xc2, 0xe7), // Catppuccin Pink
            text_color: Color::rgb(0x1e, 0x1e, 0x2e), // Catppuccin Base
            ..Self::default()
        }
    }
}
