//! Per-attribute styling environment values.
//!
//! These types are inserted by the styling modifiers (`.foreground_color`,
//! `.font`, `.tint`, `.line_limit`, `.truncation_mode`,
//! `.minimum_scale_factor`) and consumed by primitive views (`TextView`,
//! `SymbolView`) at build time. Each attribute is its own environment slot
//! keyed by `TypeId`, so an inner override merges by attribute — exactly
//! the SwiftUI `EnvironmentValues` semantics.
//!
//! # Precedence
//!
//! When a primitive resolves an effective style, it consults sources in this
//! order and uses the first one that has a value:
//!
//! 1. **Explicit** — values set directly on the primitive builder
//!    (`TextView::new("x").color(Color::RED)`).
//! 2. **Environment** — values inserted by a styling modifier
//!    (`some_view.foreground_color(Color::RED)`).
//! 3. **Control style** — the surrounding control's
//!    [`ControlContentStyle`](super::ControlContentStyle) defaults.
//! 4. **Type default** — `TextStyle::default()`.
//!
//! # Atom-by-atom font inheritance
//!
//! Font attributes are split into independent slots
//! (`EnvFontFamily`, `EnvFontSize`, `EnvFontWeight`, `EnvFontItalic`). This
//! lets `.font_size(20).font_weight(FontWeight::Bold)` stack atomically,
//! preserving any other inherited atom from a higher ancestor. The full
//! `.font(spec)` modifier composes these by inserting every atom the spec
//! has set.

use crate::style::{Color, FontFamily, FontWeight, TextOverflow};

/// Foreground color cascading through the environment.
///
/// Read by `TextView` for `style.color` and by `SymbolView` for monochrome
/// tinting when [`Tint`] is not set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForegroundColor(pub Color);

/// Tint color for icons / symbols.
///
/// Distinct from [`ForegroundColor`] because some controls want their text
/// to inherit and their icons to tint independently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tint(pub Color);

/// Inherited font family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvFontFamily(pub FontFamily);

/// Inherited font size in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EnvFontSize(pub f32);

/// Inherited font weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvFontWeight(pub FontWeight);

/// Inherited italic flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvFontItalic(pub bool);

/// Maximum number of lines a `TextView` may wrap onto. `0` means unlimited.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineLimit(pub u32);

/// Truncation mode for text that exceeds bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TruncationMode(pub TextOverflow);

/// Smallest fraction of `font_size` that the layout may shrink text to in
/// order to fit a single-line bound. `1.0` disables shrinking.
///
/// The current implementation uses a two-step scan — render at full size
/// first, fall back to the minimum scale if the proposal cannot contain
/// the natural width. This ships the SwiftUI semantics without a binary
/// search; if real-world usage demands intermediate scales, swap in a
/// bounded binary search inside `TextElement::layout`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinimumScaleFactor(pub f32);

/// Sparse font specification.
///
/// Every set field overrides the corresponding inherited atom; unset fields
/// fall through. Used as the parameter to `.font(...)` so callers can
/// express "size + weight, inherit family and italic" in one modifier.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EnvFont {
    /// Font family (e.g. `"Inter"`).
    pub family: Option<FontFamily>,
    /// Font size in pixels.
    pub size: Option<f32>,
    /// Font weight.
    pub weight: Option<FontWeight>,
    /// `true` for italic.
    pub italic: Option<bool>,
}

impl EnvFont {
    /// Construct a sparse spec with only `family` set.
    #[inline]
    pub fn family_only(family: impl Into<FontFamily>) -> Self {
        Self {
            family: Some(family.into()),
            size: None,
            weight: None,
            italic: None,
        }
    }

    /// Construct a sparse spec with only `size` set.
    #[inline]
    #[must_use]
    pub const fn size_only(size: f32) -> Self {
        Self {
            family: None,
            size: Some(size),
            weight: None,
            italic: None,
        }
    }

    /// Construct a sparse spec with only `weight` set.
    #[inline]
    #[must_use]
    pub const fn weight_only(weight: FontWeight) -> Self {
        Self {
            family: None,
            size: None,
            weight: Some(weight),
            italic: None,
        }
    }

    /// Construct a sparse spec with only `italic` set.
    #[inline]
    #[must_use]
    pub const fn italic_only(italic: bool) -> Self {
        Self {
            family: None,
            size: None,
            weight: None,
            italic: Some(italic),
        }
    }

    /// Construct a fully-specified font spec.
    #[inline]
    pub fn new(family: impl Into<FontFamily>, size: f32, weight: FontWeight, italic: bool) -> Self {
        Self {
            family: Some(family.into()),
            size: Some(size),
            weight: Some(weight),
            italic: Some(italic),
        }
    }

    /// Set the family.
    #[inline]
    #[must_use]
    pub fn with_family(mut self, family: impl Into<FontFamily>) -> Self {
        self.family = Some(family.into());
        self
    }

    /// Set the size.
    #[inline]
    #[must_use]
    pub const fn with_size(mut self, size: f32) -> Self {
        self.size = Some(size);
        self
    }

    /// Set the weight.
    #[inline]
    #[must_use]
    pub const fn with_weight(mut self, weight: FontWeight) -> Self {
        self.weight = Some(weight);
        self
    }

    /// Set the italic flag.
    #[inline]
    #[must_use]
    pub const fn with_italic(mut self, italic: bool) -> Self {
        self.italic = Some(italic);
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{Color, FontFamily, FontWeight, TextOverflow};

    #[test]
    fn foreground_color_value() {
        let c = ForegroundColor(Color::RED);
        assert_eq!(c.0, Color::RED);
    }

    #[test]
    fn tint_value() {
        let t = Tint(Color::BLUE);
        assert_eq!(t.0, Color::BLUE);
    }

    #[test]
    fn line_limit_value() {
        let l = LineLimit(3);
        assert_eq!(l.0, 3);
    }

    #[test]
    fn truncation_mode_value() {
        let m = TruncationMode(TextOverflow::Ellipsis);
        assert_eq!(m.0, TextOverflow::Ellipsis);
    }

    #[test]
    fn minimum_scale_factor_value() {
        let f = MinimumScaleFactor(0.5);
        assert!((f.0 - 0.5).abs() < f32::EPSILON);
    }

    #[test]
    fn env_font_family_size_weight_italic_constructors_are_sparse() {
        let f = EnvFont::family_only("Inter");
        assert_eq!(f.family.map(FontFamily::name), Some("Inter"));
        assert!(f.size.is_none());
        assert!(f.weight.is_none());
        assert!(f.italic.is_none());

        let s = EnvFont::size_only(20.0);
        assert!(s.family.is_none());
        assert_eq!(s.size, Some(20.0));

        let w = EnvFont::weight_only(FontWeight::Bold);
        assert_eq!(w.weight, Some(FontWeight::Bold));
        assert!(w.italic.is_none());

        let i = EnvFont::italic_only(true);
        assert_eq!(i.italic, Some(true));
    }

    #[test]
    fn env_font_full_constructor() {
        let f = EnvFont::new("Inter", 16.0, FontWeight::Medium, false);
        assert_eq!(f.family.map(FontFamily::name), Some("Inter"));
        assert_eq!(f.size, Some(16.0));
        assert_eq!(f.weight, Some(FontWeight::Medium));
        assert_eq!(f.italic, Some(false));
    }

    #[test]
    fn env_font_with_setters_compose() {
        let f = EnvFont::default()
            .with_family("Inter")
            .with_size(20.0)
            .with_weight(FontWeight::Bold)
            .with_italic(true);
        assert_eq!(f.family.map(FontFamily::name), Some("Inter"));
        assert_eq!(f.size, Some(20.0));
        assert_eq!(f.weight, Some(FontWeight::Bold));
        assert_eq!(f.italic, Some(true));
    }

    #[test]
    fn env_font_default_is_fully_unset() {
        let f = EnvFont::default();
        assert!(f.family.is_none());
        assert!(f.size.is_none());
        assert!(f.weight.is_none());
        assert!(f.italic.is_none());
    }

    #[test]
    fn env_font_weight_atom_round_trips() {
        let env_w = EnvFontWeight(FontWeight::SemiBold);
        assert_eq!(env_w.0, FontWeight::SemiBold);
    }

    #[test]
    fn env_font_italic_atom_round_trips() {
        assert!(EnvFontItalic(true).0);
        assert!(!EnvFontItalic(false).0);
    }

    #[test]
    fn env_font_family_atom_round_trips() {
        let f = EnvFontFamily("Inter".into());
        assert_eq!(f.0.name(), "Inter");
    }

    #[test]
    fn env_font_size_atom_round_trips() {
        let s = EnvFontSize(18.0);
        assert!((s.0 - 18.0).abs() < f32::EPSILON);
    }
}
