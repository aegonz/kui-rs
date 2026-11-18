//! Public style / escape-behavior types for the text-field surface.

use std::sync::Arc;

use crate::layout::{EdgeInsets, Size};
use crate::style::{Color, FontFamily, Stroke};

/// Visual configuration for [`TextField`].
#[derive(Debug, Clone, PartialEq)]
pub struct TextFieldStyle {
    /// Background color.
    pub background: Color,
    /// Background color when disabled.
    pub background_disabled: Color,
    /// Background color when focused. Falls back to `background` if a theme
    /// leaves it untouched.
    pub background_focused: Color,
    /// Border stroke in the normal state.
    pub border: Stroke,
    /// Border stroke when the cursor is hovering over the field. Falls
    /// back to `border` if a theme leaves it untouched.
    pub border_hovered: Stroke,
    /// Border stroke when the field is focused.
    pub border_focused: Stroke,
    /// Border stroke when the field is in error state.
    pub border_error: Stroke,
    /// Shadows applied in the default state. Empty for no shadow.
    pub shadow: Vec<crate::style::Shadow>,
    /// Shadows applied when hovered.
    pub shadow_hovered: Vec<crate::style::Shadow>,
    /// Shadows applied when focused (typical use: a 3px accent ring).
    pub shadow_focused: Vec<crate::style::Shadow>,
    /// Shadows applied in the error state.
    pub shadow_error: Vec<crate::style::Shadow>,
    /// Shadows applied when disabled.
    pub shadow_disabled: Vec<crate::style::Shadow>,
    /// Text color.
    pub text_color: Color,
    /// Text color when focused. Falls back to `text_color` if untouched.
    pub text_color_focused: Color,
    /// Placeholder text color.
    pub placeholder_color: Color,
    /// Disabled text color.
    pub disabled_text_color: Color,
    /// Selection highlight color.
    pub selection_color: Color,
    /// Insets around the text.
    pub padding: EdgeInsets,
    /// Minimum size.
    pub min_size: Size,
    /// Corner radius.
    pub corner_radius: f32,
    /// Font size.
    pub font_size: f32,
    /// Font family for the field's value + placeholder text. `None` uses the
    /// ambient/default UI font (unchanged behavior).
    pub font_family: Option<FontFamily>,
}

impl Default for TextFieldStyle {
    fn default() -> Self {
        Self {
            background: Color::rgb(0x18, 0x18, 0x25),
            background_disabled: Color::rgb(0x11, 0x11, 0x1b),
            background_focused: Color::rgb(0x18, 0x18, 0x25),
            border: Stroke::new(Color::rgb(0x45, 0x47, 0x5a), 1.0),
            border_hovered: Stroke::new(Color::rgb(0x6c, 0x70, 0x86), 1.0),
            border_focused: Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 1.0),
            border_error: Stroke::new(Color::rgb(0xf3, 0x8b, 0xa8), 1.0),
            shadow: Vec::new(),
            shadow_hovered: Vec::new(),
            shadow_focused: Vec::new(),
            shadow_error: Vec::new(),
            shadow_disabled: Vec::new(),
            text_color: Color::rgb(0xcd, 0xd6, 0xf4),
            text_color_focused: Color::rgb(0xcd, 0xd6, 0xf4),
            placeholder_color: Color::rgb(0x6c, 0x70, 0x86),
            disabled_text_color: Color::rgb(0x7f, 0x84, 0x9c),
            selection_color: Color::rgba(0x89, 0xb4, 0xfa, 0x66),
            padding: EdgeInsets::symmetric(10.0, 8.0),
            min_size: Size::new(180.0, 34.0),
            corner_radius: 6.0,
            font_size: 14.0,
            font_family: None,
        }
    }
}

impl TextFieldStyle {
    /// Create a default text field style.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the minimum width.
    #[must_use]
    pub fn min_width(mut self, width: f32) -> Self {
        self.min_size.width = width;
        self
    }

    /// This style with EVERY box visual stripped — transparent
    /// backgrounds, no borders, no shadows, across all states (normal /
    /// hovered / focused / error / disabled), corner radius zeroed.
    /// Text, caret, selection, placeholder, padding, and sizing are
    /// preserved.
    ///
    /// For fields embedded in a composite that draws the box itself —
    /// an icon + field pill, a segmented input. The host owns all
    /// chrome, including the focus ring: observe the field's
    /// [`FocusState`](crate::state::FocusState) and apply the theme's
    /// [`FocusRingStyle`](crate::style::FocusRingStyle) to the host's
    /// own background so the ring wraps the whole group. Stripping here
    /// in one call is what keeps a host from missing a stateful field —
    /// the classic leaks are `background_focused` (paints nothing until
    /// focused, then a box-within-a-box) and `shadow_focused` (a theme
    /// focus halo the field draws behind its transparent body, which
    /// fills the whole field on the GPU).
    ///
    /// The shadow vectors use [`Self::CLEARED_SHADOW`] rather than an
    /// empty `Vec`: the builder's per-field style merge only overrides a
    /// theme value when the caller's differs from the *default*, and the
    /// default shadow vectors are already empty — so an empty vector
    /// here would be a no-op and the theme's focus halo would survive.
    /// A single fully-transparent, zero-size shadow differs from the
    /// default, overrides the theme, and paints nothing.
    #[must_use]
    pub fn embedded(mut self) -> Self {
        self.background = Color::TRANSPARENT;
        self.background_disabled = Color::TRANSPARENT;
        self.background_focused = Color::TRANSPARENT;
        self.border = Stroke::new(Color::TRANSPARENT, 0.0);
        self.border_hovered = Stroke::new(Color::TRANSPARENT, 0.0);
        self.border_focused = Stroke::new(Color::TRANSPARENT, 0.0);
        self.border_error = Stroke::new(Color::TRANSPARENT, 0.0);
        self.shadow = Self::cleared_shadow();
        self.shadow_hovered = Self::cleared_shadow();
        self.shadow_focused = Self::cleared_shadow();
        self.shadow_error = Self::cleared_shadow();
        self.shadow_disabled = Self::cleared_shadow();
        self.corner_radius = 0.0;
        self
    }

    /// A shadow vector that overrides a theme's shadows with nothing —
    /// see [`Self::embedded`]. One transparent, zero-size, zero-spread
    /// shadow: differs from the default empty vector (so the style merge
    /// applies it) yet paints no pixels.
    fn cleared_shadow() -> Vec<crate::style::Shadow> {
        vec![crate::style::Shadow::ring(0.0, Color::TRANSPARENT)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `embedded()` must strip every box visual in every state. If a
    /// new box-chrome field is added to [`TextFieldStyle`], add it to
    /// `embedded()` AND here — a missed stateful field resurfaces as a
    /// box-within-a-box the moment that state activates.
    #[test]
    fn embedded_strips_every_box_visual_in_every_state() {
        let style = TextFieldStyle::default().embedded();
        for (name, color) in [
            ("background", style.background),
            ("background_disabled", style.background_disabled),
            ("background_focused", style.background_focused),
        ] {
            assert_eq!(color.a, 0, "{name} must be transparent");
        }
        for (name, stroke) in [
            ("border", &style.border),
            ("border_hovered", &style.border_hovered),
            ("border_focused", &style.border_focused),
            ("border_error", &style.border_error),
        ] {
            assert_eq!(stroke.width, 0.0, "{name} must be zero-width");
            assert_eq!(stroke.color.a, 0, "{name} must be transparent");
        }
        // Shadows must paint nothing — but NOT be empty vectors: an empty
        // vector cannot override a theme's shadows in the builder's style
        // merge (empty == the default), so the theme's focus halo would
        // survive. See `embedded_shadows_override_a_theme_focus_halo`.
        for (name, shadows) in [
            ("shadow", &style.shadow),
            ("shadow_hovered", &style.shadow_hovered),
            ("shadow_focused", &style.shadow_focused),
            ("shadow_error", &style.shadow_error),
            ("shadow_disabled", &style.shadow_disabled),
        ] {
            assert!(!shadows.is_empty(), "{name} must override, not be empty");
            assert!(
                shadows.iter().all(|s| s.color.a == 0),
                "{name} must paint nothing (transparent)"
            );
        }
        assert_eq!(style.corner_radius, 0.0);

        // Ink and layout survive: the field still renders its text.
        let default = TextFieldStyle::default();
        assert_eq!(style.text_color, default.text_color);
        assert_eq!(style.selection_color, default.selection_color);
        assert_eq!(style.padding, default.padding);
        assert_eq!(style.min_size, default.min_size);
    }

    /// The regression that motivated `cleared_shadow`: an embedded field's
    /// shadows must differ from the DEFAULT (empty) so the builder's
    /// per-field merge applies them over a theme that sets a focus halo.
    /// An empty vector equals the default and is silently dropped, leaving
    /// the theme's halo — which a transparent-background embedded field
    /// then draws as a full-field fill on the GPU.
    #[test]
    fn embedded_shadows_override_a_theme_focus_halo() {
        let default = TextFieldStyle::default();
        let embedded = default.clone().embedded();
        // The merge keeps a caller field only when it differs from default.
        assert_ne!(
            embedded.shadow_focused, default.shadow_focused,
            "embedded shadow_focused must differ from default so it overrides a theme halo"
        );
        // And what it overrides WITH must be invisible.
        assert!(embedded.shadow_focused.iter().all(|s| s.color.a == 0));
    }
}

/// Callback type fired by [`TextField`] on every user-driven value mutation.
pub type OnChangeCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// Escape-key behavior for [`TextField`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextFieldEscapeBehavior {
    /// Escape is ignored by the text field.
    #[default]
    Ignore,
    /// Escape clears the field value when it is non-empty.
    Clear,
    /// Escape clears the field value when non-empty, otherwise clears focus.
    ClearOrBlur,
}
