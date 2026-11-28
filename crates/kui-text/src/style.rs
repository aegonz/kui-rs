//! Text styling types: the font, size, weight, colour, decoration,
//! alignment and shaping mode that the text system shapes and measures
//! with and that the shaped-text cache keys on.

use kui_types::{Align2, Color};

use crate::family::FontFamily;

/// Font weight for text rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontWeight {
    /// Thin (100)
    Thin,
    /// Extra Light (200)
    ExtraLight,
    /// Light (300)
    Light,
    /// Normal/Regular (400)
    #[default]
    Normal,
    /// Medium (500)
    Medium,
    /// Semi Bold (600)
    SemiBold,
    /// Bold (700)
    Bold,
    /// Extra Bold (800)
    ExtraBold,
    /// Black (900)
    Black,
}

impl FontWeight {
    /// Convert to numeric weight (100-900).
    #[inline]
    pub const fn to_numeric(self) -> u16 {
        match self {
            Self::Thin => 100,
            Self::ExtraLight => 200,
            Self::Light => 300,
            Self::Normal => 400,
            Self::Medium => 500,
            Self::SemiBold => 600,
            Self::Bold => 700,
            Self::ExtraBold => 800,
            Self::Black => 900,
        }
    }

    /// Create from numeric weight (rounds to nearest).
    #[inline]
    pub const fn from_numeric(weight: u16) -> Self {
        match weight {
            0..=150 => Self::Thin,
            151..=250 => Self::ExtraLight,
            251..=350 => Self::Light,
            351..=450 => Self::Normal,
            451..=550 => Self::Medium,
            551..=650 => Self::SemiBold,
            651..=750 => Self::Bold,
            751..=850 => Self::ExtraBold,
            _ => Self::Black,
        }
    }
}

/// Font style (normal or italic).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FontStyle {
    /// Normal upright text.
    #[default]
    Normal,
    /// Italic text.
    Italic,
}

/// Text decoration (underline, strikethrough).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TextDecoration {
    /// Underline the text.
    pub underline: bool,
    /// Strike through the text.
    pub strikethrough: bool,
}

impl TextDecoration {
    /// No decoration.
    pub const NONE: Self = Self {
        underline: false,
        strikethrough: false,
    };

    /// Underlined text.
    pub const UNDERLINE: Self = Self {
        underline: true,
        strikethrough: false,
    };

    /// Strikethrough text.
    pub const STRIKETHROUGH: Self = Self {
        underline: false,
        strikethrough: true,
    };
}

/// What text does when it is wider, or has more lines, than it may show.
///
/// Text clips nowhere itself: a container that clips its children (a
/// scroll viewport) cuts whatever is drawn past it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextOverflow {
    /// Cut the text to fit and end it in an ellipsis (three periods): a
    /// single line is cut at its width, and text capped at `max_lines`
    /// lines is cut at the end of its last line. Text that fits is shaped
    /// and drawn as it is. Text with no line cap (`max_lines` 0) wraps and
    /// is never cut.
    ///
    /// Text is cut only at a finite width its layout gives it: a child of a
    /// row with no flex factor is measured with an unbounded width, so its
    /// line stays whole; give it a flex factor (in a bounded row) or a sized
    /// box to bound it.
    #[default]
    Ellipsis,
    /// Never cut. A single line keeps its whole width whatever width it is
    /// given, so it draws past its box when it is wider; wrapping text
    /// still breaks at its width and keeps its first `max_lines` lines,
    /// with no mark where it stops. For text whose owner places it, as a
    /// text field scrolls its line.
    Visible,
}

/// Glyph shaping mode for text layout.
///
/// Selects how aggressively the shaper rewrites glyph runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextShaping {
    /// Full OpenType shaping: ligatures, kerning, contextual alternates,
    /// and complex scripts. This is the default and what most UI text wants.
    #[default]
    Advanced,
    /// Minimal shaping: each character is mapped 1:1 to its glyph.
    /// Disables ligatures, contextual substitutions, and kerning. Useful
    /// for password masks and other contexts where you need predictable,
    /// literal glyph layout.
    Basic,
    /// Full shaping with these OpenType features: `calt`, `liga`, `clig`,
    /// `kern` and `rand` off, `tnum` on, where the font has them. For prices and other
    /// figures that change in place: a digit's advance does not depend on
    /// its neighbours.
    ///
    /// A numeric style gets the engine's numeric table (0 shapes per
    /// changed figure, `TextEngine::numeric`) only when it is single-line,
    /// `max_lines(1)`: the default `max_lines` (0) wraps, and a numeric
    /// style that can wrap is shaped, warned about once and counted
    /// (`TextEngine::wrapping_numeric_styles`).
    Numeric,
}

/// The OpenType features [`TextShaping::Numeric`] hands the shaper, as
/// (tag, value): 0 turns a feature off, 1 on. A feature the font lacks
/// does nothing.
///
/// `rand` is off because the shaper enables random alternates by default
/// and they depend on position.
pub(crate) const NUMERIC_FEATURES: [([u8; 4], u32); 6] = [
    (*b"calt", 0),
    (*b"liga", 0),
    (*b"clig", 0),
    (*b"kern", 0),
    (*b"rand", 0),
    (*b"tnum", 1),
];

/// Every style field that changes a shape, apart from the font size: the
/// part of a [`TextStyle`] the shaped-text cache keys on.
///
/// The cache's key is built by destructuring this struct without `..`, so a
/// field added here and left out of the key does not compile.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapeAttrs {
    /// Font family. `None` uses the environment's default family, else the
    /// system sans-serif font.
    pub family: Option<FontFamily>,
    /// Font weight.
    pub weight: FontWeight,
    /// Font style (normal/italic).
    pub style: FontStyle,
    /// Shaping mode (advanced/basic/numeric).
    pub shaping: TextShaping,
    /// Overflow behavior.
    pub overflow: TextOverflow,
    /// Maximum number of lines (0 = unlimited).
    pub max_lines: u32,
    /// Line height multiplier (1.0 = single spaced).
    pub line_height: f32,
    /// Letter spacing in pixels (0.0 = normal).
    pub letter_spacing: f32,
}

impl Default for ShapeAttrs {
    fn default() -> Self {
        Self {
            family: None,
            weight: FontWeight::Normal,
            style: FontStyle::Normal,
            shaping: TextShaping::Advanced,
            overflow: TextOverflow::Ellipsis,
            max_lines: 0,
            line_height: 1.4,
            letter_spacing: 0.0,
        }
    }
}

/// Complete text style configuration. `Copy`: copying one allocates
/// nothing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextStyle {
    /// Every field that changes the shape apart from the size.
    pub shape: ShapeAttrs,
    /// Font size in pixels.
    pub font_size: f32,
    /// Text color.
    pub color: Color,
    /// Text decoration (underline, strikethrough).
    pub decoration: TextDecoration,
    /// Text alignment within its bounds.
    pub align: Align2,
}

impl Default for TextStyle {
    fn default() -> Self {
        Self {
            shape: ShapeAttrs::default(),
            font_size: 14.0,
            color: Color::WHITE,
            decoration: TextDecoration::NONE,
            align: Align2::LEFT_TOP,
        }
    }
}

impl TextStyle {
    /// Create a new text style with default values.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the font family.
    ///
    /// A name is interned on each call; code that names a family on every
    /// rebuild passes [`font_family!`](crate::font_family) instead. The
    /// name should match a font installed on the system or loaded via
    /// `App::font()`.
    ///
    /// # Example
    ///
    /// ```ignore
    /// TextStyle::new().font_family("Inter")
    /// TextStyle::new().font_family(font_family!("JetBrainsMono Nerd Font"))
    /// ```
    #[inline]
    pub fn font_family(mut self, family: impl Into<FontFamily>) -> Self {
        self.shape.family = Some(family.into());
        self
    }

    /// Set the font size.
    #[inline]
    pub fn font_size(mut self, size: f32) -> Self {
        self.font_size = size;
        self
    }

    /// Set the text color.
    #[inline]
    pub fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// Set the font weight.
    #[inline]
    pub fn weight(mut self, weight: FontWeight) -> Self {
        self.shape.weight = weight;
        self
    }

    /// Set the font style.
    #[inline]
    pub fn style(mut self, style: FontStyle) -> Self {
        self.shape.style = style;
        self
    }

    /// Set italic style.
    #[inline]
    pub fn italic(mut self) -> Self {
        self.shape.style = FontStyle::Italic;
        self
    }

    /// Set bold weight.
    #[inline]
    pub fn bold(mut self) -> Self {
        self.shape.weight = FontWeight::Bold;
        self
    }

    /// Set the text decoration.
    #[inline]
    pub fn decoration(mut self, decoration: TextDecoration) -> Self {
        self.decoration = decoration;
        self
    }

    /// Add underline.
    #[inline]
    pub fn underline(mut self) -> Self {
        self.decoration.underline = true;
        self
    }

    /// Add strikethrough.
    #[inline]
    pub fn strikethrough(mut self) -> Self {
        self.decoration.strikethrough = true;
        self
    }

    /// Set line height multiplier.
    #[inline]
    pub fn line_height(mut self, height: f32) -> Self {
        self.shape.line_height = height;
        self
    }

    /// Set letter spacing.
    #[inline]
    pub fn letter_spacing(mut self, spacing: f32) -> Self {
        self.shape.letter_spacing = spacing;
        self
    }

    /// Set text alignment.
    #[inline]
    pub fn align(mut self, align: Align2) -> Self {
        self.align = align;
        self
    }

    /// Set overflow behavior.
    #[inline]
    pub fn overflow(mut self, overflow: TextOverflow) -> Self {
        self.shape.overflow = overflow;
        self
    }

    /// Set the most lines the text may take: 0 wraps with no cap and is
    /// never cut, 1 is one line, more wraps up to that many. Under the
    /// default overflow, one line is cut to its width and the last allowed
    /// line ends in an ellipsis; [`TextOverflow::Visible`] cuts neither.
    #[inline]
    pub fn max_lines(mut self, max: u32) -> Self {
        self.shape.max_lines = max;
        self
    }

    /// A single line that ellipsizes when it is wider than its box: the
    /// default overflow with `max_lines(1)`, and it sets the overflow back
    /// to [`TextOverflow::Ellipsis`] if it was changed.
    #[inline]
    pub fn single_line(mut self) -> Self {
        self.shape.max_lines = 1;
        self.shape.overflow = TextOverflow::Ellipsis;
        self
    }

    /// Set the shaping mode.
    #[inline]
    pub fn shaping(mut self, shaping: TextShaping) -> Self {
        self.shape.shaping = shaping;
        self
    }

    /// Disable ligatures, contextual substitutions, and kerning.
    ///
    /// Equivalent to `shaping(TextShaping::Basic)`. Useful for password masks
    /// and other text where shaper rewrites are undesirable.
    #[inline]
    pub fn disable_ligatures(mut self) -> Self {
        self.shape.shaping = TextShaping::Basic;
        self
    }

    /// Shape for figures that change in place, and never cut them.
    ///
    /// Sets `shaping(TextShaping::Numeric)` and
    /// `overflow(TextOverflow::Visible)`: a figure cut short reads as
    /// another, smaller figure. Add `max_lines(1)`: it keeps the figure on
    /// one line, so one wider than its box draws past it whole (with the
    /// default `max_lines(0)` it wraps at its box), and it gives the
    /// numeric table ([`TextShaping::Numeric`]). It sets the overflow, so
    /// order counts: a later `.single_line()` or
    /// `.overflow(TextOverflow::Ellipsis)` cuts it like any label, and
    /// `.single_line().numeric()` does not cut.
    /// `shaping(TextShaping::Numeric)` alone keeps the overflow it had.
    #[inline]
    pub fn numeric(mut self) -> Self {
        self.shape.shaping = TextShaping::Numeric;
        self.shape.overflow = TextOverflow::Visible;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui_types::Align2;

    #[test]
    fn test_font_weight_all_values() {
        assert_eq!(FontWeight::Thin.to_numeric(), 100);
        assert_eq!(FontWeight::ExtraLight.to_numeric(), 200);
        assert_eq!(FontWeight::Light.to_numeric(), 300);
        assert_eq!(FontWeight::Normal.to_numeric(), 400);
        assert_eq!(FontWeight::Medium.to_numeric(), 500);
        assert_eq!(FontWeight::SemiBold.to_numeric(), 600);
        assert_eq!(FontWeight::Bold.to_numeric(), 700);
        assert_eq!(FontWeight::ExtraBold.to_numeric(), 800);
        assert_eq!(FontWeight::Black.to_numeric(), 900);
    }

    #[test]
    fn test_font_weight_from_numeric() {
        assert_eq!(FontWeight::from_numeric(0), FontWeight::Thin);
        assert_eq!(FontWeight::from_numeric(150), FontWeight::Thin);
        assert_eq!(FontWeight::from_numeric(151), FontWeight::ExtraLight);
        assert_eq!(FontWeight::from_numeric(250), FontWeight::ExtraLight);
        assert_eq!(FontWeight::from_numeric(251), FontWeight::Light);
        assert_eq!(FontWeight::from_numeric(350), FontWeight::Light);
        assert_eq!(FontWeight::from_numeric(351), FontWeight::Normal);
        assert_eq!(FontWeight::from_numeric(450), FontWeight::Normal);
        assert_eq!(FontWeight::from_numeric(451), FontWeight::Medium);
        assert_eq!(FontWeight::from_numeric(550), FontWeight::Medium);
        assert_eq!(FontWeight::from_numeric(551), FontWeight::SemiBold);
        assert_eq!(FontWeight::from_numeric(650), FontWeight::SemiBold);
        assert_eq!(FontWeight::from_numeric(651), FontWeight::Bold);
        assert_eq!(FontWeight::from_numeric(750), FontWeight::Bold);
        assert_eq!(FontWeight::from_numeric(751), FontWeight::ExtraBold);
        assert_eq!(FontWeight::from_numeric(850), FontWeight::ExtraBold);
        assert_eq!(FontWeight::from_numeric(851), FontWeight::Black);
        assert_eq!(FontWeight::from_numeric(1000), FontWeight::Black);
    }

    #[test]
    fn test_font_style() {
        assert_eq!(FontStyle::default(), FontStyle::Normal);
        let _ = FontStyle::Italic;
    }

    #[test]
    #[allow(clippy::assertions_on_constants)]
    fn test_text_decoration() {
        assert_eq!(TextDecoration::default(), TextDecoration::NONE);
        assert!(!TextDecoration::NONE.underline);
        assert!(!TextDecoration::NONE.strikethrough);
        assert!(TextDecoration::UNDERLINE.underline);
        assert!(!TextDecoration::UNDERLINE.strikethrough);
        assert!(!TextDecoration::STRIKETHROUGH.underline);
        assert!(TextDecoration::STRIKETHROUGH.strikethrough);
    }

    /// Text ellipsizes unless it is asked not to: a single-line label cut
    /// to its box says so.
    #[test]
    fn text_ellipsizes_by_default() {
        assert_eq!(TextOverflow::default(), TextOverflow::Ellipsis);
        assert_eq!(ShapeAttrs::default().overflow, TextOverflow::Ellipsis);
        let label = TextStyle::default().max_lines(1);
        assert_eq!(label.shape.overflow, TextOverflow::Ellipsis);
        assert_eq!(label, TextStyle::default().single_line());
        // The control: the mode that never cuts is still there.
        let visible = label.overflow(TextOverflow::Visible);
        assert_eq!(visible.shape.overflow, TextOverflow::Visible);
        assert_ne!(visible, label);
        assert_eq!(visible.single_line(), label, "single_line ellipsizes again");
    }

    #[test]
    fn a_numeric_style_is_never_cut_unless_asked() {
        let figure = TextStyle::default().numeric();
        assert_eq!(figure.shape.shaping, TextShaping::Numeric);
        assert_eq!(figure.shape.overflow, TextOverflow::Visible);
        let one_line = TextStyle::default().max_lines(1).numeric();
        assert_eq!(one_line.shape.overflow, TextOverflow::Visible);
        assert_eq!(one_line, TextStyle::default().numeric().max_lines(1));
        // Asked: a later single_line or Ellipsis cuts it.
        let cut = TextStyle::default().numeric().single_line();
        assert_eq!(cut.shape.overflow, TextOverflow::Ellipsis);
        assert_eq!(cut.shape.shaping, TextShaping::Numeric);
        let ellipsis = TextStyle::default()
            .numeric()
            .overflow(TextOverflow::Ellipsis);
        assert_eq!(ellipsis.shape.overflow, TextOverflow::Ellipsis);
        // Order counts: numeric() after single_line() sets Visible again.
        let late = TextStyle::default().single_line().numeric();
        assert_eq!(late.shape.overflow, TextOverflow::Visible);
        // The control: the shaping verb alone keeps the default.
        let shaped = TextStyle::default().shaping(TextShaping::Numeric);
        assert_eq!(shaped.shape.overflow, TextOverflow::Ellipsis);
        assert_ne!(shaped, figure);
    }

    #[test]
    fn test_text_style_default() {
        let style = TextStyle::default();
        assert_eq!(style.shape.family, None);
        assert_eq!(style.font_size, 14.0);
        assert_eq!(style.color, Color::WHITE);
        assert_eq!(style.shape.weight, FontWeight::Normal);
        assert_eq!(style.shape.style, FontStyle::Normal);
        assert_eq!(style.decoration, TextDecoration::NONE);
        assert_eq!(style.shape.line_height, 1.4);
        assert_eq!(style.shape.letter_spacing, 0.0);
        assert_eq!(style.align, Align2::LEFT_TOP);
        assert_eq!(style.shape.overflow, TextOverflow::Ellipsis);
        assert_eq!(style.shape.max_lines, 0);
        assert_eq!(style.shape.shaping, TextShaping::Advanced);
    }

    #[test]
    fn test_text_shaping_default_is_advanced() {
        assert_eq!(TextShaping::default(), TextShaping::Advanced);
    }

    #[test]
    fn test_text_style_shaping_setter() {
        let style = TextStyle::new().shaping(TextShaping::Basic);
        assert_eq!(style.shape.shaping, TextShaping::Basic);
    }

    #[test]
    fn test_text_style_numeric_helper() {
        let style = TextStyle::new().numeric();
        assert_eq!(style.shape.shaping, TextShaping::Numeric);
    }

    #[test]
    fn test_text_style_disable_ligatures_helper() {
        let style = TextStyle::new().disable_ligatures();
        assert_eq!(style.shape.shaping, TextShaping::Basic);
    }

    #[test]
    fn test_text_style_font_family() {
        let style = TextStyle::new().font_family("JetBrainsMono Nerd Font");
        assert_eq!(
            style.shape.family.map(FontFamily::name),
            Some("JetBrainsMono Nerd Font")
        );
    }

    #[test]
    fn test_text_style_builder() {
        let style = TextStyle::new()
            .font_size(16.0)
            .color(Color::RED)
            .bold()
            .italic()
            .underline();

        assert_eq!(style.font_size, 16.0);
        assert_eq!(style.color, Color::RED);
        assert_eq!(style.shape.weight, FontWeight::Bold);
        assert_eq!(style.shape.style, FontStyle::Italic);
        assert!(style.decoration.underline);
    }

    #[test]
    fn test_text_style_all_setters() {
        let style = TextStyle::new()
            .font_size(20.0)
            .color(Color::BLUE)
            .weight(FontWeight::Medium)
            .style(FontStyle::Italic)
            .decoration(TextDecoration::STRIKETHROUGH)
            .line_height(1.5)
            .letter_spacing(0.5)
            .align(Align2::CENTER_CENTER)
            .overflow(TextOverflow::Visible)
            .max_lines(3);

        assert_eq!(style.font_size, 20.0);
        assert_eq!(style.color, Color::BLUE);
        assert_eq!(style.shape.weight, FontWeight::Medium);
        assert_eq!(style.shape.style, FontStyle::Italic);
        assert_eq!(style.decoration, TextDecoration::STRIKETHROUGH);
        assert_eq!(style.shape.line_height, 1.5);
        assert_eq!(style.shape.letter_spacing, 0.5);
        assert_eq!(style.align, Align2::CENTER_CENTER);
        assert_eq!(style.shape.overflow, TextOverflow::Visible);
        assert_eq!(style.shape.max_lines, 3);
    }

    #[test]
    fn test_text_style_strikethrough() {
        let style = TextStyle::new().strikethrough();
        assert!(style.decoration.strikethrough);
        assert!(!style.decoration.underline);
    }

    #[test]
    fn test_text_style_single_line() {
        let style = TextStyle::new().single_line();
        assert_eq!(style.shape.max_lines, 1);
        assert_eq!(style.shape.overflow, TextOverflow::Ellipsis);
    }
}
